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
import kotlinx.serialization.json.JsonPrimitive

internal fun newDraftId() = java.time.LocalDateTime.now().format(
    java.time.format.DateTimeFormatter.ofPattern("yyyyMMdd-HHmmssSSS", java.util.Locale.ROOT),
) + "_" + java.util.UUID.randomUUID()

internal data class LiveAttachments(val thread: String, val run: ULong, val items: List<SentAttachment>)

internal data class HeyState(
    val host: String? = null,
    val loadingConnection: Boolean = true,
    val threads: List<ThreadSummary>? = null,
    val activities: Map<String, ThreadActivity> = emptyMap(),
    val selected: ThreadSummary? = null,
    val newDraft: String = newDraftId(),
    val unconfirmedFirstSend: Boolean = false,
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
    val outboxes: Map<String, Outbox> = emptyMap(),
    val sharedOutbox: SharedOutbox? = null,
    /** Shared items the open conversation has shown at some point. */
    val drawnItems: Set<String> = emptySet(),
    val legacyQueue: Boolean = false,
    val queueProblem: String? = null,
    val steering: Map<String, List<PendingSteer>> = emptyMap(),
    val commandFeedback: String? = null,
    val latestRevision: Long = 0,
    val sentRevision: Long = 0,
    val historyWindow: HistoryWindow? = null,
    val loadingOlder: Boolean = false,
    val olderError: String? = null,
    val attachments: Map<String, List<ChatAttachment>> = emptyMap(),
    val attachmentErrors: Map<String, String> = emptyMap(),
    val attaching: Set<String> = emptySet(),
    val liveAttachments: LiveAttachments? = null,
    val notificationsEnabled: Boolean = false,
    val pushStatus: String? = null,
) {
    /** The shared outbox without what the conversation already shows. */
    val waitingOutbox: SharedOutbox? get() = sharedOutbox?.waiting(transcript?.queued.orEmpty(), drawnItems)
}

/** What the host is told of this app: whether it is in front, and the conversation it shows. */
private data class Presence(val api: HeyApi?, val focused: Boolean, val thread: String?)

private fun HeyState.outbox(thread: String) = outboxes[thread] ?: Outbox()

private fun HeyState.withOutbox(thread: String, next: Outbox): HeyState =
    copy(outboxes = if (next.items.isEmpty()) outboxes - thread else outboxes + (thread to next))

internal class HeyModel(application: Application) : AndroidViewModel(application) {
    private val store = ConnectionStore(application)
    private val preferences = application.getSharedPreferences("activity_alerts", Application.MODE_PRIVATE)
    private val notifications = ActivityNotifications(application)
    private val mutable = MutableStateFlow(HeyState(notificationsEnabled = preferences.getBoolean("enabled", false)))
    val state = mutable.asStateFlow()
    private var api: HeyApi? = null
    private var foreground = false
    private var requestedThread: String? = null
    private var pushJob: Job? = null
    /** The host alerts this phone itself, so the app must not do so too. */
    private var pushed = false
    private var activityJob: Job? = null
    private var backgroundActivityTimeout: Job? = null
    private var detailJob: Job? = null
    private var outboxJob: Job? = null
    private var outboxRequest = 0L
    private var outboxApplied = 0L
    private var historyJob: Job? = null
    private var approvalJob: Job? = null
    private var sendJob: Job? = null
    private var planJob: Job? = null
    private val activityRevision = MutableStateFlow(0L)
    private val presence = MutableStateFlow(Presence(null, false, null))

    init {
        viewModelScope.launch { reportPresence() }
        viewModelScope.launch {
            val result = withContext(Dispatchers.IO) { runCatching { store.read() } }
            result.getOrNull()?.let { attach(it) }
            mutable.update { it.copy(loadingConnection = false, setupError =
                if (result.isFailure) "Saved credentials could not be opened. Enter them again." else null) }
        }
    }

    private fun updatePresence() {
        presence.value = Presence(api, foreground, mutable.value.selected?.id.takeIf { foreground })
    }

    /** One request at a time, so an older state never lands after a newer one. */
    private suspend fun reportPresence() {
        val id = java.util.UUID.randomUUID().toString()
        while (true) {
            val now = presence.value
            try {
                now.api?.present(id, now.focused, now.thread)
            } catch (_: IOException) {
                // Said again soon; without it the host takes the app to be in the background.
            }
            if (now.api != null && now.focused) withTimeoutOrNull(10_000) { presence.first { it != now } }
            else presence.first { it != now }
        }
    }

    fun connect(host: String, token: String, clientId: String, clientSecret: String) {
        if (mutable.value.loadingConnection) return
        val connection = Connection.read(host, token, clientId, clientSecret)
        if (connection == null) {
            mutable.update { it.copy(setupError = "Enter an HTTPS server URL and a valid hey token. If using Cloudflare Access, enter both service credentials.") }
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
        mutable.value = HeyState(host = connection.url.toString(), loadingConnection = false,
            notificationsEnabled = mutable.value.notificationsEnabled)
        updatePresence()
        if (foreground) refreshThreads()
        requestedThread?.let(::openThread)
        if (mutable.value.notificationsEnabled) updatePush(true)
    }

    /** Opens the thread an alert names, once a saved connection has loaded. */
    fun openThread(id: String) {
        requestedThread = if (api == null) id else null
        if (api != null) select(mutable.value.threads?.firstOrNull { it.id == id } ?: ThreadSummary(id, id, "idle"))
    }

    private fun updatePush(enabled: Boolean) {
        val client = api ?: return
        val previous = pushJob
        previous?.cancel()
        pushed = false
        pushJob = viewModelScope.launch {
            previous?.join() // Keep a quick off-and-on in order.
            val id = pushId(getApplication(), enabled)
            val status = try {
                when {
                    id == null -> "Push isn’t available, so alerts stop about five minutes after you leave hey."
                    enabled -> { client.registerDevice(id); pushed = api === client; "hey can alert you even when the app is closed." }
                    else -> { client.unregisterDevice(id); null }
                }
            } catch (e: IOException) {
                if (e is HttpFailure && e.status == 404)
                    "This server doesn’t have push set up, so alerts stop about five minutes after you leave hey."
                else "Couldn’t update push on the server. Reopen hey to try again."
            }
            if (api === client) mutable.update { it.copy(pushStatus = status.takeIf { _ -> it.notificationsEnabled }) }
        }
    }

    fun disconnect() {
        richReplyCache.clear()
        backgroundActivityTimeout?.cancel()
        activityJob?.cancel()
        setNotificationsEnabled(false)
        detailJob?.cancel()
        outboxJob?.cancel()
        approvalJob?.cancel()
        sendJob?.cancel()
        planJob?.cancel()
        api = null
        historyJob?.cancel()
        mutable.value = HeyState()
        updatePresence()
        viewModelScope.launch {
            withContext(Dispatchers.IO) { store.clear() }
            mutable.update { it.copy(loadingConnection = false) }
        }
    }

    fun notificationsAllowedBySystem() = notifications.systemEnabled()

    fun setNotificationsEnabled(enabled: Boolean) {
        preferences.edit().putBoolean("enabled", enabled).apply()
        mutable.update { it.copy(notificationsEnabled = enabled) }
        if (!enabled) notifications.clear()
        updatePush(enabled)
    }

    fun setForeground(active: Boolean) {
        foreground = active
        updatePresence()
        backgroundActivityTimeout?.cancel()
        if (active) {
            mutable.update { it.copy(resumeEpoch = it.resumeEpoch + 1) }
            refreshThreads()
            followSelected()
            watchOutbox()
        } else {
            if (!pushed && mutable.value.notificationsEnabled && notifications.systemEnabled()) {
                // Best effort only: keep the existing status stream briefly, without
                // a foreground service or new transcript reads.
                backgroundActivityTimeout = viewModelScope.launch {
                    delay(5 * 60_000L)
                    activityJob?.cancel()
                }
            } else activityJob?.cancel()
            detailJob?.cancel()
            outboxJob?.cancel()
            mutable.update { it.copy(following = false) }
        }
    }

    fun select(thread: ThreadSummary?) {
        if (thread?.id == mutable.value.selected?.id) return
        approvalJob?.cancel()
        historyJob?.cancel()
        mutable.update { it.copy(selected = thread, transcript = null, following = false,
            submitted = emptySet(), approvalMessage = null, threadError = null, planError = null, commandFeedback = null,
            historyWindow = null, loadingOlder = false, olderError = null, sharedOutbox = null, drawnItems = emptySet(), legacyQueue = false,
            queueProblem = null) }
        updatePresence()
        followSelected()
        watchOutbox()
    }

    private suspend fun readOutbox(client: HeyApi, thread: String) {
        val request = ++outboxRequest
        val snapshot = client.outbox(thread)
        // A read that began earlier must not undo what a later one showed.
        if (request < outboxApplied || mutable.value.selected?.id != thread) return
        outboxApplied = request
        mutable.update { it.copy(sharedOutbox = snapshot.following(it.sharedOutbox), legacyQueue = false, queueProblem = null) }
    }

    // This state belongs to the selected thread, not to the app's local draft.
    // Poll only while viewing a thread; switching away cancels any in-flight read.
    private fun watchOutbox() {
        outboxJob?.cancel()
        val client = api ?: return
        val thread = mutable.value.selected?.id ?: return
        if (!foreground) return
        outboxJob = viewModelScope.launch {
            var delayMs = 2_000L
            while (isActive) {
                try {
                    readOutbox(client, thread)
                    delayMs = 2_000L
                } catch (e: IOException) {
                    if (e is HttpFailure && e.status == 404 && mutable.value.sharedOutbox == null) {
                        mutable.update { it.copy(legacyQueue = true, queueProblem = null) }
                        sendQueued(thread)
                        delayMs = 30_000L
                    } else {
                        mutable.update { it.copy(queueProblem = "Couldn’t refresh the shared queue.") }
                        delayMs = (delayMs * 2).coerceAtMost(30_000L)
                    }
                }
                delay(delayMs)
            }
        }
    }

    suspend fun conversationProjects(): List<String> = api?.projects() ?: throw IOException("Not connected")

    suspend fun changeConversation(thread: ThreadSummary, field: String, value: JsonElement) {
        val client = api ?: throw IOException("Not connected")
        if (field == "delete") client.deleteConversation(thread.id)
        else client.updateConversation(thread.id, field, value)
        if (api !== client) return
        if (mutable.value.selected?.id == thread.id && (field == "delete" ||
                field == "archived" && value == JsonPrimitive(true))) select(null)
        if (field == "delete") mutable.update { state ->
            state.copy(drafts = state.drafts - thread.id, attachments = state.attachments - thread.id,
                outboxes = state.outboxes - thread.id)
        }
        refreshThreads()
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
                        if (!foreground && !first && !pushed && mutable.value.notificationsEnabled) {
                            for ((id, activity) in next) activityAlert(old[id], activity)?.let { notifications.post(id, it) }
                        }
                        if (first || selected?.let { old[it]?.run != next[it]?.run || old[it]?.goal != next[it]?.goal } == true) {
                            activityRevision.update { it + 1 }
                        }
                        if (foreground && (first || old.keys != next.keys || next.any { (id, value) ->
                                old[id]?.archived != value.archived || old[id]?.run != value.run ||
                                    (old[id]?.status in setOf("running", "asking") && value.status in setOf("idle", "unseen"))
                            })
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

    fun loadOlder(thread: String) {
        val client = api ?: return
        val now = mutable.value
        val window = now.historyWindow ?: return
        if (!foreground || now.selected?.id != thread || window.start == 0 || now.loadingOlder) return
        mutable.update { it.copy(loadingOlder = true, olderError = null) }
        historyJob = viewModelScope.launch {
            try {
                val older = window.localOlder() ?: window.prepend(client.olderHistory(thread, window.start))
                val rendered = withContext(Dispatchers.Default) { Transcript.snapshot(older.transcriptFields()) }
                mutable.update { state ->
                    if (state.selected?.id == thread && state.historyWindow == window) state.copy(
                        historyWindow = older,
                        transcript = state.transcript?.copy(history = rendered.history, historyKeys = rendered.historyKeys),
                    ) else state
                }
            } catch (e: IOException) {
                mutable.update { if (it.selected?.id == thread) it.copy(olderError = e.userMessage()) else it }
            } finally {
                if (isActive) mutable.update { if (it.selected?.id == thread) it.copy(loadingOlder = false) else it }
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
                    // The snapshot holds what was delivered before it was requested,
                    // if only in its older pages.
                    val delivered = mutable.value.sharedOutbox?.delivered.orEmpty()
                    val lines = if (resume) {
                        client.follow(thread, prior.id, prior.after)
                    } else {
                        client.openRecent(thread)
                    }
                    // End and an idle snapshot close naturally. Never append a finished run
                    // to history: the next snapshot replaces the provisional tail.
                    lines.firstOrNull { line ->
                        val currentState = mutable.value
                        val before = currentState.transcript
                        val freshSnapshot = snapshot
                        val window = if (freshSnapshot) HistoryWindow.read(line, recent = true)
                            .refreshed(currentState.historyWindow) else currentState.historyWindow
                        val next = if (freshSnapshot) {
                            val loaded = Transcript.snapshot(requireNotNull(window).transcriptFields(line))
                            snapshot = false
                            reopen = false
                            loaded.copy(ending = before?.ending.takeIf { loaded.live == null })
                        } else {
                            (before ?: throw WireException()).event(line)
                        }
                        mutable.update { current ->
                            current.copy(transcript = next, historyWindow = window,
                                drawnItems = current.drawnItems + next.queued + (if (freshSnapshot) delivered else emptySet()),
                                olderError = current.olderError.takeIf { window?.start == current.historyWindow?.start },
                                following = next.live?.let { it.id != null && !it.ended } == true,
                                threadError = null,
                                planError = current.planError.takeUnless { freshSnapshot },
                                submitted = current.submitted.intersect(next.live?.approvals.orEmpty().keys),
                                steering = if (thread !in current.steering) current.steering else {
                                    val waiting = current.steering[thread].orEmpty().filter { it.stillPending(next.live) }
                                    if (waiting.isEmpty()) current.steering - thread else current.steering + (thread to waiting)
                                },
                                latestRevision = if (before?.live != null && next.live == null &&
                                    before.history != next.history) current.latestRevision + 1 else current.latestRevision)
                        }
                        if (next.live == null) sendQueued(thread)
                        backoff = 1_000L
                        next.live == null || next.live.ended
                    }
                    if (snapshot) throw EOFException()
                    when (mutable.value.transcript?.live?.ended) {
                        true -> {
                            // An undelivered message must be back in the queue before
                            // the finished run leaves the conversation.
                            if (mutable.value.sharedOutbox != null) try {
                                readOutbox(client, thread)
                            } catch (_: IOException) {
                                // The queue's own watch reports and retries this.
                            }
                            reopen = true
                        }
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
        mutable.update { it.copy(drafts = if (text.isEmpty()) it.drafts - thread else it.drafts + (thread to text),
            commandFeedback = null) }
    }

    fun executeSlash(thread: String) {
        val client = api ?: return
        val now = mutable.value
        val draft = now.drafts[thread] ?: return
        val input = slashInput(draft) ?: return
        val transcript = now.transcript ?: return
        if (!foreground || now.selected?.id != thread || now.sending != null || now.changingPlan != null) return
        fun feedback(text: String, clear: Boolean = false) {
            mutable.update { state -> state.copy(
                drafts = if (clear && state.drafts[thread] == draft) state.drafts - thread else state.drafts,
                commandFeedback = if (state.selected?.id == thread) text else state.commandFeedback,
            ) }
        }
        val live = transcript.live?.takeUnless { it.ended }
        when (input.command) {
            SlashCommand.Help -> feedback(SlashCommand.entries.joinToString("  ·  ") { "/${it.keyword}" }, clear = true)
            SlashCommand.Plan -> {
                val target = when (input.argument.lowercase()) {
                    "" -> !transcript.planning
                    "on" -> true
                    "off" -> false
                    else -> { feedback("Use /plan on or /plan off."); return }
                }
                if (live != null) feedback("Plan mode can be changed when the reply ends.")
                else if (now.threadError != null) feedback("Reconnect before changing plan mode.")
                else if (target == transcript.planning) feedback("Plan mode is already ${if (target) "on" else "off"}.", clear = true)
                else {
                    feedback("", clear = true)
                    setPlanning(thread, target)
                }
            }
            SlashCommand.Stop -> {
                if (input.argument.isNotEmpty()) feedback("Use /stop without arguments.")
                else if (!now.following || live == null) feedback("No connected reply to stop.")
                else { feedback("", clear = true); stop(thread) }
            }
            SlashCommand.Goal, SlashCommand.Compact -> {
                val isGoal = input.command == SlashCommand.Goal
                val condition = input.argument.takeUnless { it.isBlank() || it.equals("clear", ignoreCase = true) }
                if (live == null && !isGoal) { feedback("Use /compact during a reply."); return }
                if (live != null && !now.following) { feedback("Reconnect before changing the active reply."); return }
                mutable.update { it.copy(sending = thread) }
                sendJob = viewModelScope.launch {
                    try {
                        if (isGoal) {
                            client.goal(thread, condition)
                            mutable.update { state ->
                                if (state.selected?.id == thread) state.copy(transcript = state.transcript?.copy(goal = condition)) else state
                            }
                            feedback(if (condition == null) "Goal cleared." else "Goal: $condition", clear = true)
                        } else {
                            client.compact(thread, input.argument)
                            feedback("Compaction requested.", clear = true)
                        }
                    } catch (_: IOException) {
                        feedback("The command wasn’t confirmed. Your text is still here.")
                    } finally {
                        mutable.update { it.copy(sending = null) }
                        sendQueued(thread)
                    }
                }
            }
            null -> feedback("Unknown command. Type / for supported commands, or // to send a literal slash.")
        }
    }

    fun acknowledgeSendProblem(thread: String) {
        mutable.update { it.copy(sendProblems = it.sendProblems - thread) }
    }

    fun attach(thread: String, uris: List<android.net.Uri>, viaMention: Boolean, onFinished: () -> Unit = {}) {
        val client = api
        if (client == null || uris.isEmpty() || (mutable.value.selected?.id ?: mutable.value.newDraft) != thread ||
            thread in mutable.value.attaching || mutable.value.sending != null) {
            onFinished()
            return
        }
        mutable.update { it.copy(attaching = it.attaching + thread, attachmentErrors = it.attachmentErrors - thread) }
        viewModelScope.launch {
            try {
                val existing = mutable.value.attachments[thread].orEmpty()
                val room = MAX_ATTACHMENTS - existing.size
                if (uris.size > room) throw IOException("You can attach up to $MAX_ATTACHMENTS items.")
                val wireBudget = MAX_ATTACHMENTS_WIRE - existing.sumOf { it.wireBytes }
                val imageBudget = (wireBudget / uris.size - 1024) * 3 / 4
                if (imageBudget < 1024) throw IOException("The attachments are already at the size limit.")
                val added = withContext(Dispatchers.IO) {
                    val resolver = getApplication<Application>().contentResolver
                    uris.map { readChatAttachment(resolver, it, imageBudget) }
                }
                if (api !== client) return@launch
                mutable.update { state ->
                    val existing = state.attachments[thread].orEmpty()
                    val next = existing + added
                    val draft = state.drafts[thread].orEmpty()
                    if (next.size > MAX_ATTACHMENTS || next.sumOf { it.wireBytes } > MAX_ATTACHMENTS_WIRE) {
                        state.copy(attachmentErrors = state.attachmentErrors + (thread to "Too many attachments or the total is too large."))
                    } else state.copy(attachments = state.attachments + (thread to next),
                        drafts = if (viaMention && attachmentTrigger(draft)) state.drafts + (thread to draft.dropLast(1)) else state.drafts)
                }
            } catch (e: IOException) {
                if (api === client) mutable.update { it.copy(attachmentErrors = it.attachmentErrors +
                    (thread to (e.message ?: "Could not read the selected attachment."))) }
            } catch (_: SecurityException) {
                if (api === client) mutable.update { it.copy(attachmentErrors = it.attachmentErrors +
                    (thread to "Could not open the selected attachment.")) }
            } finally {
                onFinished()
                if (api === client) mutable.update { it.copy(attaching = it.attaching - thread) }
            }
        }
    }

    fun attachmentError(thread: String, message: String) {
        mutable.update { it.copy(attachmentErrors = it.attachmentErrors + (thread to message)) }
    }

    fun removeAttachment(thread: String, index: Int) {
        mutable.update { state ->
            if (state.sending == thread) state else state.copy(
                attachments = state.attachments + (thread to state.attachments[thread].orEmpty().filterIndexed { i, _ -> i != index }),
                attachmentErrors = state.attachmentErrors - thread)
        }
    }

    fun stop(thread: String, sendDraft: Boolean = false) {
        val client = api ?: return
        val now = mutable.value
        val draft = now.drafts[thread]?.trim().orEmpty()
        if (!foreground || now.selected?.id != thread || !now.following || now.sending != null ||
            (sendDraft && (draft.isBlank() || thread in now.sendProblems || thread in now.attaching))) return
        val shared = now.sharedOutbox
        if (shared != null) {
            // Pausing first keeps the host from dispatching a queued reply as we stop.
            // Never prepend ahead of other clients' messages.
            if (sendDraft && (now.waitingOutbox?.items.orEmpty().isNotEmpty() || shared.paused)) return
            val raw = now.drafts[thread].orEmpty()
            val attachments = now.attachments[thread].orEmpty()
            changeSharedQueue(thread, "Interrupt wasn’t confirmed. Check the queue before retrying.") {
                val defaults = if (sendDraft) defaults() else null
                pauseQueue(thread, true)
                this.stop(thread)
                if (defaults != null) {
                    enqueueReply(thread, QueuedReply(draft.toPrompt(), attachments), defaults)
                    listQueued(this, thread)
                    clearQueuedDraft(thread, raw, attachments)
                    pauseQueue(thread, false)
                }
            }
            return
        }
        if (!now.legacyQueue) return
        val reply = if (sendDraft) QueuedReply(draft, now.attachments[thread].orEmpty()) else null
        mutable.update { state ->
            state.copy(sending = thread).withOutbox(thread, state.outbox(thread).copy(paused = true))
        }
        sendJob = viewModelScope.launch {
            try {
                client.stop(thread)
                if (reply != null) mutable.update { state ->
                    state.copy(drafts = state.drafts - thread, attachments = state.attachments - thread)
                        .withOutbox(thread, state.outbox(thread).prioritize(reply))
                }
            } catch (_: IOException) {
                mutable.update { it.copy(sendProblems = it.sendProblems + (thread to "Stop wasn’t confirmed. Your draft is still here.")) }
            } finally {
                mutable.update { it.copy(sending = null) }
                sendQueued(thread)
                if (mutable.value.selected?.id == thread && mutable.value.sending == null) followSelected()
            }
        }
    }

    fun queue(thread: String) {
        val now = mutable.value
        val draft = now.drafts[thread]?.takeIf(String::isNotBlank) ?: return
        if (now.selected?.id != thread || now.transcript == null || thread in now.attaching) return
        if (now.sharedOutbox != null) {
            val attachments = now.attachments[thread].orEmpty()
            val reply = QueuedReply(draft.toPrompt(), attachments)
            changeSharedQueue(thread, "Queueing wasn’t confirmed. Check the queue before retrying.") {
                enqueueReply(thread, reply, defaults())
                listQueued(this, thread)
                clearQueuedDraft(thread, draft, attachments)
            }
            return
        }
        if (!now.legacyQueue) return
        mutable.update { state ->
            val draft = state.drafts[thread]?.trim().orEmpty()
            if (draft.isBlank() || state.selected?.id != thread || state.transcript == null ||
                state.sending != null || thread in state.attaching) state
            else state.copy(drafts = state.drafts - thread, attachments = state.attachments - thread)
                .withOutbox(thread, state.outbox(thread).enqueue(QueuedReply(draft, state.attachments[thread].orEmpty())))
        }
        sendQueued(thread)
    }

    fun editQueued(thread: String, id: String) {
        mutable.update { state ->
            val message = state.outbox(thread).items.firstOrNull { it.id == id } ?: return@update state
            if (state.drafts[thread].orEmpty().isNotBlank() || state.attachments[thread].orEmpty().isNotEmpty() || thread in state.attaching) state
            else state.copy(drafts = state.drafts + (thread to message.text),
                attachments = state.attachments + (thread to message.attachments))
                .withOutbox(thread, state.outbox(thread).remove(id))
        }
    }

    fun removeQueued(thread: String, id: String) {
        mutable.update { it.withOutbox(thread, it.outbox(thread).remove(id)) }
    }

    fun removeSharedQueueItem(thread: String, id: String) {
        changeSharedQueue(thread, "Couldn’t remove the queued message. It may already be sending.") {
            removeQueueItem(thread, id)
        }
    }

    private fun changeSharedQueue(thread: String, failure: String, change: suspend HeyApi.() -> Unit) {
        val client = api ?: return
        val now = mutable.value
        if (!foreground || now.selected?.id != thread || now.sending != null || now.sharedOutbox == null) return
        mutable.update { it.copy(sending = thread, queueProblem = null, commandFeedback = null) }
        sendJob = viewModelScope.launch {
            try {
                client.change()
                if (mutable.value.selected?.id == thread) watchOutbox()
            } catch (_: IOException) {
                if (mutable.value.selected?.id == thread) {
                    mutable.update { it.copy(commandFeedback = failure) }
                    watchOutbox()
                }
            } finally {
                mutable.update { it.copy(sending = null) }
            }
        }
    }

    /** Lists an accepted message before the composer lets go of it. */
    private suspend fun listQueued(client: HeyApi, thread: String) {
        try {
            readOutbox(client, thread)
        } catch (_: IOException) {
            // The message was accepted; the queue's watch lists it next.
        }
    }

    private fun clearQueuedDraft(thread: String, draft: String, attachments: List<ChatAttachment>) {
        mutable.update { state ->
            if (state.drafts[thread] != draft || state.attachments[thread].orEmpty() != attachments) state
            else state.copy(drafts = state.drafts - thread, attachments = state.attachments - thread)
        }
    }

    private fun String.toPrompt() = trim().let { if (it.startsWith("//")) it.drop(1) else it }

    fun resumeQueue(thread: String) {
        if (mutable.value.sharedOutbox?.paused == true) {
            changeSharedQueue(thread, "Couldn’t resume the shared queue.") { pauseQueue(thread, false) }
            return
        }
        mutable.update { it.withOutbox(thread, it.outbox(thread).copy(paused = false)) }
        sendQueued(thread)
    }

    private fun sendQueued(thread: String) {
        val now = mutable.value
        if (now.selected?.id != thread || !now.legacyQueue) return
        val message = now.outbox(thread).ready ?: return
        submit(thread, message.text, queued = message)
    }

    fun steer(thread: String) {
        val client = api ?: return
        val now = mutable.value
        val draft = now.drafts[thread]?.takeIf(String::isNotBlank) ?: return
        val run = now.transcript?.live ?: return
        val runId = run.id ?: return
        if (!foreground || now.selected?.id != thread || !now.following || now.sending != null ||
            thread in now.sendProblems || thread in now.attaching || now.attachments[thread].orEmpty().isNotEmpty()) return
        val text = draft.toPrompt()
        if (now.sharedOutbox != null) {
            val reply = QueuedReply(text)
            changeSharedQueue(thread, "Steering wasn’t confirmed. Check the queue before retrying.") {
                enqueueSteering(thread, runId, reply)
                listQueued(this, thread)
                clearQueuedDraft(thread, draft, emptyList())
            }
            return
        }
        if (!now.legacyQueue) return
        val pending = now.steering[thread].orEmpty().filter { it.run == runId && it.text == text }
        val message = PendingSteer(runId, text, maxOf(run.steersOf(text), pending.maxOfOrNull { it.occurrence } ?: 0) + 1)
        mutable.update { it.copy(sending = thread) }
        sendJob = viewModelScope.launch {
            try {
                client.steer(thread, text)
                mutable.update { state ->
                    val waiting = state.selected?.id != thread || message.stillPending(state.transcript?.live)
                    state.copy(
                        drafts = if (state.drafts[thread] == draft) state.drafts - thread else state.drafts,
                        steering = if (waiting) state.steering + (thread to (state.steering[thread].orEmpty() + message)) else state.steering,
                    )
                }
            } catch (e: IOException) {
                mutable.update { it.copy(sendProblems = it.sendProblems + (thread to
                    if (e is HttpFailure && e.status == 409) "This run is no longer accepting steering. Your draft is still here."
                    else "Steering wasn’t confirmed. Check the conversation before sending again.")) }
            } finally {
                mutable.update { it.copy(sending = null) }
                sendQueued(thread)
            }
        }
    }

    fun editSteering(thread: String, message: PendingSteer) {
        val client = api ?: return
        val now = mutable.value
        val prompt = message.text
        if (!foreground || now.selected?.id != thread || !now.following || now.sending != null ||
            now.drafts[thread].orEmpty().isNotBlank() || now.attachments[thread].orEmpty().isNotEmpty() ||
            thread in now.attaching || now.steering[thread]?.firstOrNull { it.text == prompt } != message) return
        mutable.update { it.copy(sending = thread) }
        sendJob = viewModelScope.launch {
            try {
                client.withdrawSteering(thread, prompt)
                mutable.update { state ->
                    val waiting = (state.steering[thread].orEmpty() - message).map {
                        if (it.run == message.run && it.text == prompt && it.occurrence > message.occurrence)
                            it.copy(occurrence = it.occurrence - 1) else it
                    }
                    val restored = if (slashInput(prompt) != null) "/$prompt" else prompt
                    state.copy(steering = if (waiting.isEmpty()) state.steering - thread else state.steering + (thread to waiting),
                        drafts = state.drafts + (thread to listOf(restored, state.drafts[thread].orEmpty())
                            .filter(String::isNotBlank).joinToString("\n\n")))
                }
            } catch (e: IOException) {
                mutable.update { it.copy(sendProblems = it.sendProblems + (thread to
                    if (e is HttpFailure && e.status == 409) "This message has already been taken by the run."
                    else "Couldn’t confirm that steering was withdrawn.")) }
            } finally {
                mutable.update { it.copy(sending = null) }
                sendQueued(thread)
            }
        }
    }

    fun send(thread: String) {
        val now = mutable.value
        val draft = now.drafts[thread]?.takeIf(String::isNotBlank) ?: return
        if (thread == now.newDraft) sendFirst(now, draft) else submit(thread, draft)
    }

    private fun sendFirst(now: HeyState, draft: String) {
        val client = api ?: return
        val thread = now.newDraft
        if (!foreground || now.selected != null || now.sending != null || now.unconfirmedFirstSend ||
            thread in now.attaching || thread in now.sendProblems) return
        mutable.update { it.copy(sending = thread) }
        sendJob = viewModelScope.launch {
            var posting = false
            try {
                val defaults = client.defaults()
                posting = true
                val prompt = draft.trim().let { if (it.startsWith("//")) it.drop(1) else it }
                val attachments = now.attachments[thread].orEmpty()
                val run = client.start(thread, prompt, defaults, attachments = attachments)
                rememberLiveAttachments(thread, run, attachments)
                finishFirstSend(thread, prompt)
            } catch (e: IOException) {
                val uncertain = posting && (e !is HttpFailure || e.status !in listOf(400, 401, 403, 413, 422))
                val problem = when {
                    uncertain -> "Delivery wasn’t confirmed. Check before sending again."
                    posting -> "The server refused the message. Your draft is still here."
                    else -> "Couldn’t load the server settings. Your draft is still here."
                }
                mutable.update { it.copy(unconfirmedFirstSend = uncertain, sendProblems = it.sendProblems + (thread to problem)) }
            } finally {
                mutable.update { it.copy(sending = null) }
            }
        }
    }

    fun checkFirstSend(thread: String) {
        val client = api ?: return
        val now = mutable.value
        if (!foreground || now.newDraft != thread || !now.unconfirmedFirstSend || now.sending != null) return
        mutable.update { it.copy(sending = thread) }
        sendJob = viewModelScope.launch {
            try {
                val line = client.openRecent(thread).first()
                if (line["running"].obj() != null || line["messages"].array().isNotEmpty()) {
                    finishFirstSend(thread, now.drafts[thread].orEmpty())
                } else mutable.update { it.copy(unconfirmedFirstSend = false, sendProblems = it.sendProblems - thread) }
            } catch (_: IOException) {
                mutable.update { it.copy(sendProblems = it.sendProblems + (thread to "Couldn’t check delivery. Your draft is still here.")) }
            } catch (_: NoSuchElementException) {
                mutable.update { it.copy(sendProblems = it.sendProblems + (thread to "Couldn’t check delivery. Your draft is still here.")) }
            } finally {
                mutable.update { it.copy(sending = null) }
            }
        }
    }

    private fun finishFirstSend(thread: String, prompt: String) {
        val now = mutable.value
        val row = now.threads?.firstOrNull { it.id == thread } ?: ThreadSummary(thread,
            prompt.lineSequence().firstOrNull().orEmpty().take(80).ifBlank { "New chat" }, "running")
        mutable.update { it.copy(newDraft = newDraftId(), unconfirmedFirstSend = false, drafts = it.drafts - thread,
            attachments = it.attachments - thread, attachmentErrors = it.attachmentErrors - thread,
            sendProblems = it.sendProblems - thread) }
        if (now.selected == null) select(row)
        refreshThreads()
    }

    private fun submit(thread: String, draft: String, queued: QueuedReply? = null) {
        val client = api ?: return
        val now = mutable.value
        if (!foreground || now.selected?.id != thread || now.transcript == null ||
            now.transcript.live != null || now.threadError != null || now.sending != null ||
            now.changingPlan == thread || now.planError != null || thread in now.sendProblems || (queued == null && thread in now.attaching)
        ) return
        mutable.update { state ->
            val sending = state.copy(sending = thread)
            if (queued == null) sending else sending.withOutbox(thread, state.outbox(thread).remove(queued.id))
        }
        sendJob = viewModelScope.launch {
            var posting = false
            try {
                val defaults = client.defaults()
                posting = true
                val prompt = draft.trim().let { if (it.startsWith("//")) it.drop(1) else it }
                val attachments = queued?.attachments ?: now.attachments[thread].orEmpty()
                val run = client.start(thread, prompt, defaults, attachments)
                rememberLiveAttachments(thread, run, attachments)
                if (queued == null && mutable.value.selected?.id == thread) {
                    mutable.update { it.copy(sentRevision = it.sentRevision + 1) }
                }
                mutable.update { current ->
                    val sentDraft = queued == null && current.drafts[thread] == draft
                    current.copy(drafts = if (sentDraft) current.drafts - thread else current.drafts,
                        attachments = if (sentDraft) current.attachments - thread else current.attachments)
                }
            } catch (e: IOException) {
                val problem = when {
                    !posting -> "Couldn’t load the server settings. Your message wasn’t sent."
                    e is HttpFailure && e.status == 409 -> "Another run started first. Your draft is still here."
                    e is HttpFailure && e.status == 400 -> "The server refused the message. Your draft is still here."
                    else -> "Delivery wasn’t confirmed. Check the conversation before sending again."
                }
                mutable.update { state ->
                    val failed = state.copy(sendProblems = state.sendProblems + (thread to problem))
                    if (queued == null) failed else failed.withOutbox(thread, state.outbox(thread).restoreUnconfirmed(queued))
                }
            } finally {
                mutable.update { it.copy(sending = null) }
            }
            if (mutable.value.selected?.id == thread) followSelected(fromSnapshot = true)
        }
    }

    private fun rememberLiveAttachments(thread: String, run: ULong, attachments: List<ChatAttachment>) {
        mutable.update { state -> state.copy(liveAttachments = attachments.takeIf { it.isNotEmpty() }?.let {
            LiveAttachments(thread, run, it.map(ChatAttachment::sentAttachment))
        }) }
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
    this is HttpFailure && status in setOf(301, 302, 303, 307, 308) -> "The server redirected the request. Check the HTTPS address and any Cloudflare Access credentials."
    this is HttpFailure && status in setOf(401, 403) -> "Access denied. Check the hey token and any Cloudflare Access credentials."
    this is HttpFailure -> message.orEmpty()
    else -> "Connection lost. Reconnecting…"
}
