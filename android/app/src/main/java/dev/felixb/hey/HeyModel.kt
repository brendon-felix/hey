package dev.felixb.hey

import android.app.Application
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import java.io.EOFException
import java.io.IOException
import javax.net.ssl.SSLException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.firstOrNull
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.json.JsonElement

internal data class HeyState(
    val host: String? = null,
    val loadingConnection: Boolean = true,
    val threads: List<ThreadSummary>? = null,
    val activities: Map<String, ThreadActivity> = emptyMap(),
    val selected: ThreadSummary? = null,
    val transcript: Transcript? = null,
    val listError: String? = null,
    val threadError: String? = null,
    val following: Boolean = false,
    val submitted: Set<Long> = emptySet(),
    val approvalMessage: String? = null,
    val setupError: String? = null,
    val drafts: Map<String, String> = emptyMap(),
    val sending: String? = null,
    val sendProblems: Map<String, String> = emptyMap(),
    val changingPlan: String? = null,
    val planError: String? = null,
    val resumeEpoch: Long = 0,
)

internal class HeyModel(application: Application) : AndroidViewModel(application) {
    private val store = ConnectionStore(application)
    private val mutable = MutableStateFlow(HeyState())
    val state = mutable.asStateFlow()
    private var api: HeyApi? = null
    private var foreground = false
    private var activityJob: Job? = null
    private var detailJob: Job? = null
    private var approvalJob: Job? = null
    private var sendJob: Job? = null
    private var planJob: Job? = null
    private val activityRevision = MutableStateFlow(0L)

    init {
        viewModelScope.launch {
            val result = withContext(Dispatchers.IO) { runCatching { store.read() } }
            result.getOrNull()?.let { attach(it) }
            mutable.update { it.copy(loadingConnection = false, setupError =
                if (result.isFailure) "Saved credentials could not be opened. Enter them again." else null) }
        }
    }

    fun connect(host: String, token: String) {
        if (mutable.value.loadingConnection) return
        val connection = Connection.read(host, token)
        if (connection == null) {
            mutable.update { it.copy(setupError = "Enter an HTTPS server URL and a valid hey token.") }
            return
        }
        mutable.update { it.copy(loadingConnection = true, setupError = null) }
        viewModelScope.launch {
            val saved = withContext(Dispatchers.IO) { runCatching { store.save(connection) }.isSuccess }
            if (saved) attach(connection)
            else mutable.update { it.copy(loadingConnection = false, setupError = "Could not save credentials securely.") }
        }
    }

    private fun attach(connection: Connection) {
        api = HeyApi(connection)
        mutable.value = HeyState(host = connection.url.toString(), loadingConnection = false)
        if (foreground) refreshThreads()
    }

    fun disconnect() {
        activityJob?.cancel()
        detailJob?.cancel()
        approvalJob?.cancel()
        sendJob?.cancel()
        planJob?.cancel()
        api = null
        mutable.value = HeyState()
        viewModelScope.launch {
            withContext(Dispatchers.IO) { store.clear() }
            mutable.update { it.copy(loadingConnection = false) }
        }
    }

    fun setForeground(active: Boolean) {
        foreground = active
        if (active) {
            mutable.update { it.copy(resumeEpoch = it.resumeEpoch + 1) }
            refreshThreads()
            followSelected()
        } else {
            activityJob?.cancel()
            detailJob?.cancel()
            mutable.update { it.copy(following = false) }
        }
    }

    fun select(thread: ThreadSummary?) {
        if (thread?.id == mutable.value.selected?.id) return
        approvalJob?.cancel()
        mutable.update { it.copy(selected = thread, transcript = null, following = false,
            submitted = emptySet(), approvalMessage = null, threadError = null, planError = null) }
        followSelected()
    }

    fun refreshThreads() {
        activityJob?.cancel()
        val client = api ?: return
        if (!foreground) return
        activityJob = viewModelScope.launch {
            var backoff = 1_000L
            while (isActive) {
                try {
                    var first = true
                    client.activity().collect { line ->
                        val next = line.activities()
                        val old = mutable.value.activities
                        val selected = mutable.value.selected?.id
                        mutable.update { it.copy(activities = next, listError = null) }
                        if (first || selected?.let { old[it]?.run != next[it]?.run } == true) {
                            activityRevision.update { it + 1 }
                        }
                        if (first || old.keys != next.keys || next.any { (id, value) ->
                                old[id]?.archived != value.archived || old[id]?.run != value.run ||
                                    (old[id]?.status in setOf("running", "asking") && value.status in setOf("idle", "unseen"))
                            }
                        ) {
                            val rows = client.threads()
                            mutable.update { it.copy(threads = rows) }
                        }
                        backoff = 1_000L
                        first = false
                    }
                    throw EOFException()
                } catch (e: IOException) {
                    mutable.update { it.copy(listError = e.userMessage()) }
                    if (e.permanent()) return@launch
                    delay(backoff)
                    backoff = (backoff * 2).coerceAtMost(15_000L)
                }
            }
        }
    }

    fun followSelected(fromSnapshot: Boolean = false) {
        detailJob?.cancel()
        val client = api ?: return
        val thread = mutable.value.selected?.id ?: return
        if (!foreground) return
        detailJob = viewModelScope.launch {
            var reopen = fromSnapshot
            var backoff = 1_000L
            while (isActive) {
                val revision = activityRevision.value
                val prior = mutable.value.transcript?.live
                val resume = !reopen && prior != null && !prior.ended && prior.id != null && prior.after != null
                try {
                    var snapshot = !resume
                    val lines = if (resume) {
                        client.follow(thread, prior.id, prior.after)
                    } else {
                        client.open(thread)
                    }
                    // End and an idle snapshot close naturally. Never append a finished run
                    // to history: the next snapshot replaces the provisional tail.
                    lines.firstOrNull { line ->
                        val before = mutable.value.transcript
                        val freshSnapshot = snapshot
                        val next = if (freshSnapshot) {
                            val loaded = Transcript.snapshot(line)
                            snapshot = false
                            reopen = false
                            loaded.copy(ending = before?.ending.takeIf { loaded.live == null })
                        } else {
                            (before ?: throw WireException()).event(line)
                        }
                        mutable.update { current ->
                            current.copy(transcript = next,
                                following = next.live?.let { it.id != null && !it.ended } == true,
                                threadError = null,
                                planError = current.planError.takeUnless { freshSnapshot },
                                submitted = current.submitted.intersect(next.live?.approvals.orEmpty().keys))
                        }
                        backoff = 1_000L
                        next.live == null || next.live.ended
                    }
                    if (snapshot) throw EOFException()
                    when (mutable.value.transcript?.live?.ended) {
                        true -> reopen = true
                        null -> {
                            reopen = true
                            // Activity carries the latest run id even if that run ended before
                            // we could attach. Periodic refresh covers edits without a new run.
                            withTimeoutOrNull(30_000) { activityRevision.first { it != revision } }
                        }
                        false -> throw EOFException()
                    }
                } catch (e: IOException) {
                    if (resume && ((e is HttpFailure && e.status == 404) || e is WireException)) {
                        reopen = true
                        continue
                    }
                    mutable.update { it.copy(following = false, threadError = e.userMessage()) }
                    if (e.permanent()) return@launch
                    delay(backoff)
                    backoff = (backoff * 2).coerceAtMost(15_000L)
                }
            }
        }
    }

    suspend fun defaultModel(): String? = try {
        api?.defaults()?.text("model")
    } catch (_: IOException) {
        null
    }

    fun setPlanning(thread: String, on: Boolean) {
        val client = api ?: return
        val now = mutable.value
        val transcript = now.transcript ?: return
        if (!foreground || now.selected?.id != thread || transcript.live != null ||
            now.threadError != null || now.sending != null || now.changingPlan != null || transcript.planning == on
        ) return
        mutable.update { it.copy(changingPlan = thread, planError = null) }
        planJob = viewModelScope.launch {
            try {
                client.setPlanning(thread, on)
                mutable.update { state ->
                    if (state.selected?.id == thread) state.copy(transcript = state.transcript?.copy(planning = on)) else state
                }
            } catch (_: IOException) {
                mutable.update { state ->
                    if (state.selected?.id == thread) state.copy(planError = "Mode change wasn’t confirmed. Checking the server.") else state
                }
            } finally {
                mutable.update { it.copy(changingPlan = null) }
            }
            if (mutable.value.selected?.id == thread) followSelected(fromSnapshot = true)
        }
    }

    fun editDraft(thread: String, text: String) {
        mutable.update { it.copy(drafts = if (text.isEmpty()) it.drafts - thread else it.drafts + (thread to text)) }
    }

    fun acknowledgeSendProblem(thread: String) {
        mutable.update { it.copy(sendProblems = it.sendProblems - thread) }
    }

    fun send(thread: String) {
        val client = api ?: return
        val now = mutable.value
        val draft = now.drafts[thread]?.takeIf(String::isNotBlank) ?: return
        if (!foreground || now.selected?.id != thread || now.transcript == null ||
            now.transcript.live != null || now.threadError != null || now.sending != null ||
            now.changingPlan == thread || now.planError != null || thread in now.sendProblems
        ) return
        mutable.update { it.copy(sending = thread) }
        sendJob = viewModelScope.launch {
            var posting = false
            try {
                val defaults = client.defaults()
                posting = true
                client.start(thread, draft.trim(), defaults)
                mutable.update { current ->
                    current.copy(drafts = if (current.drafts[thread] == draft) current.drafts - thread else current.drafts)
                }
            } catch (e: IOException) {
                val problem = when {
                    !posting -> "Couldn’t load the server settings. Your message wasn’t sent."
                    e is HttpFailure && e.status == 409 -> "Another run started first. Your draft is still here."
                    e is HttpFailure && e.status == 400 -> "The server refused the message. Your draft is still here."
                    else -> "Delivery wasn’t confirmed. Check the conversation before sending again."
                }
                mutable.update { it.copy(sendProblems = it.sendProblems + (thread to problem)) }
            } finally {
                mutable.update { it.copy(sending = null) }
            }
            if (mutable.value.selected?.id == thread) followSelected(fromSnapshot = true)
        }
    }

    fun answer(expectedRun: ULong, approval: Long, decision: JsonElement) {
        val client = api ?: return
        val now = mutable.value
        val thread = now.selected?.id ?: return
        val run = now.transcript?.live ?: return
        val runId = run.id ?: return
        if (runId != expectedRun || !foreground || !now.following || approval in now.submitted ||
            approvalJob?.isActive == true || approval !in run.approvals
        ) return
        mutable.update { it.copy(submitted = it.submitted + approval, approvalMessage = null) }
        approvalJob = viewModelScope.launch {
            try {
                client.answer(thread, runId, approval, decision)
            } catch (e: IOException) {
                mutable.update { it.copy(submitted = it.submitted - approval, approvalMessage =
                    if (e is HttpFailure && e.status == 409) "This request is no longer waiting."
                    else if (e is HttpFailure && e.status == 404) "This server needs an update to accept phone approvals."
                    else "Decision not confirmed. Checking with the server; nothing was retried.") }
                followSelected(fromSnapshot = true)
            }
        }
    }
}

private fun IOException.permanent() = this is ProtocolMismatch || this is WireException ||
    this is SSLException || this is HttpFailure && status in 400..499 && status !in setOf(408, 429)

private fun IOException.userMessage() = when {
    this is ProtocolMismatch -> message.orEmpty()
    this is SSLException -> "Could not verify the server’s HTTPS connection."
    this is WireException -> message.orEmpty()
    this is HttpFailure && status in setOf(401, 403) -> "The server refused the token. Check your connection settings."
    this is HttpFailure -> message.orEmpty()
    else -> "Connection lost. Reconnecting…"
}
