package dev.felixb.hey

import java.io.IOException
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.longOrNull

internal fun JsonElement?.obj() = this as? JsonObject
internal fun JsonElement?.array() = (this as? JsonArray).orEmpty()
internal fun JsonElement?.text() = (this as? JsonPrimitive)?.contentOrNull
internal fun JsonObject.text(key: String) = get(key).text()
internal fun JsonObject.number(key: String) = (get(key) as? JsonPrimitive)?.longOrNull
internal fun JsonObject.runId(key: String) = text(key)?.toULongOrNull()
internal fun JsonObject.flag(key: String) = text(key) == "true"
internal fun JsonElement?.requiredObject(): JsonObject = obj() ?: throw WireException()

internal class WireException : IOException("Unexpected response from hey.")

internal data class ThreadSummary(val id: String, val title: String, val status: String,
    val archived: Boolean = false, val pinned: Boolean = false, val project: String? = null) {
    companion object {
        fun read(value: JsonElement): ThreadSummary? {
            val row = value.obj() ?: return null
            val id = row.text("id") ?: return null
            return ThreadSummary(id, row.text("title").orEmpty().ifBlank { id }, row.text("status") ?: "idle",
                row.flag("archived"), row.flag("pinned"), row.text("project"))
        }
    }
}

internal data class ThreadActivity(val run: ULong?, val status: String, val archived: Boolean, val goal: String? = null,
    /** Some hey client had the focus when the run ended or began to ask. */
    val attended: Boolean = false)

internal fun JsonObject.activities() = mapNotNull { (id, value) ->
    value.obj()?.let { id to ThreadActivity(it.runId("run"), it.text("status") ?: "idle", it.flag("archived"), it.text("goal"), it.flag("attended")) }
}.toMap()

internal data class Message(val role: String, val text: String, val parts: List<ReplySection> = emptyList(),
    val attachments: List<SentAttachment> = emptyList())
internal data class Approval(val id: Long, val ask: JsonObject)

private fun isAttachmentContext(text: String): Boolean = text.startsWith(
    "<context>\nThe following items were attached by the user. They are up-to-date and don't need to be re-read.\n",
) && text.endsWith("\n</context>")

// These are host-generated model inputs, stored as user-role text by Rig.
// Recognize the envelopes, not arbitrary XML a user may have typed.
private const val summaryPrefix = "The conversation before this point was compacted into this summary:\n\n<summary>\n"
private const val summarySuffix = "\n</summary>"
private fun String.compactionSummary(): String? =
    takeIf { it.startsWith(summaryPrefix) && it.endsWith(summarySuffix) }
        ?.removePrefix(summaryPrefix)?.removeSuffix(summarySuffix)

private fun String.isPlanReminder(afterPrompt: Boolean = false): Boolean =
    startsWith("<plan_mode>\n") && endsWith("\n</plan_mode>") &&
        (afterPrompt || startsWith("<plan_mode>\nThis conversation is in plan mode: only tools "))

private fun String.isWakePrompt(): Boolean =
    this == "The hey host restarted while you were answering, which stopped your reply. " +
        "Carry on from where you left off, unless it was already done." ||
        (startsWith('`') && substring(1).substringBefore('`').let { machine ->
            machine.isNotEmpty() && '\n' !in machine && startsWith("`$machine` reconnected. You asked to be continued when it did: ")
        })

internal data class Transcript(
    val history: List<Message>,
    val live: Run? = null,
    val ending: String? = null,
    val planning: Boolean = false,
    /** The goal the host keeps for this conversation. */
    val goal: String? = null,
    val historyKeys: List<String> = emptyList(),
    /** The outbox items this conversation shows. */
    val queued: Set<String> = emptySet(),
) {
    companion object {
        fun snapshot(line: JsonObject): Transcript {
            val saved = line["messages"] as? JsonArray ?: throw WireException()
            val history = mutableListOf<Message>()
            val keys = mutableListOf<String>()
            val start = line.number("history_start") ?: 0L
            var reply = emptyList<ReplySection>()
            fun flushReply(index: Int) {
                val sections = reply.displaySections()
                if (sections.isNotEmpty()) {
                    val body = reply.replyText()
                    keys += "assistant:${start + index - 1}"
                    // A plain reply needs no duplicate timeline representation.
                    history += Message("assistant", body, sections.takeUnless {
                        it.all { part -> part is ReplySection.Text }
                    }.orEmpty())
                }
                reply = emptyList()
            }
            for ((index, value) in saved.withIndex()) {
                val message = value.obj() ?: continue
                val blocks = message["content"].array().mapNotNull { it.obj() }
                when (message.text("role")) {
                    "user" -> {
                        val raw = blocks.filter { it.text("type") == "text" }.mapNotNull { it.text("text") }
                        val attachments = blocks.filter { it.text("type") == "image" }.map { it.sentPhoto() } +
                            raw.filter(::isAttachmentContext).flatMap(::attachedFiles)
                        val text = raw.filterIndexed { part, body -> body.isNotBlank() && !isAttachmentContext(body) &&
                            !body.isPlanReminder(afterPrompt = part > 0) && !body.isWakePrompt()
                        }.ifEmpty { if (attachments.isEmpty()) emptyList() else listOf("") }
                        // Rig records tool results as user messages too. They do not end a reply.
                        for (block in blocks) {
                            if (block.text("type") == "toolresult") {
                                reply = reply.finishCall(block) + block.steeringMessages()
                            }
                        }
                        if (text.isNotEmpty() || raw.any { it.isWakePrompt() }) flushReply(index)
                        text.forEachIndexed { part, body ->
                            val summary = body.compactionSummary()
                            val role = if (summary == null) "user" else "summary"
                            keys += "$role:${start + index}:$part"
                            history += Message(role, summary ?: body,
                                attachments = if (part == 0 && summary == null) attachments else emptyList())
                        }
                    }
                    "assistant" -> {
                        for (block in blocks) {
                            when (block.text("type")) {
                                "text" -> block.text("text")?.let { reply = reply + ReplySection.Text(it, complete = true) }
                                "reasoning" -> reply = reply + ReplySection.Activity(ResponseActivity().thought())
                                "toolcall" -> block["function"].obj()?.let { function ->
                                    function.text("name")?.let { name ->
                                        val args = function["arguments"].obj() ?: function.text("arguments").argumentsObject()
                                        reply = reply + ReplySection.Call.read(name, block["id"].callKey(), args)
                                    }
                                }
                            }
                        }
                    }
                }
            }
            flushReply(saved.size)
            return Transcript(
                history, line["running"].obj()?.let { Run(prompt = it.text("prompt")?.takeUnless { text ->
                    text.isWakePrompt() || text.isPlanReminder() || isAttachmentContext(text)
                }.orEmpty()) },
                planning = line.flag("plan"), goal = line.text("goal"), historyKeys = keys,
                queued = saved.queuedItems() + setOfNotNull(line["running"].obj()?.text("queued")),
            )
        }
    }

    fun event(line: JsonObject): Transcript {
        val run = live ?: throw WireException()
        val at = line.number("at")
        val type = line.text("event") ?: throw WireException()
        if (type == "began") {
            val id = line.runId("run") ?: throw WireException()
            if (run.id != null && (run.id != id || at != run.after)) throw WireException()
            return copy(live = run.copy(id = id, after = at))
        }
        if (run.id == null) throw WireException()
        // Approvals (and client calls) already resolved can be suppressed by the host,
        // so cursors are monotonic, not necessarily consecutive.
        if (at != null && run.after != null && at <= run.after) return this
        val next = run.copy(after = at)
        return when (type) {
            "text" -> copy(live = next.copy(parts = run.parts.appendText(line.text("text").orEmpty()), status = null))
            "part_end" -> copy(live = next.copy(parts = run.parts.closeText(), status = run.afterPartStatus()))
            "reasoning" -> copy(live = next.copy(status = "Thinking"))
            "tool_call_start" -> copy(live = next.copy(status = "Preparing ${line.text("name") ?: "tool"}"))
            "tool_call" -> {
                val call = ReplySection.Call.read(line.text("name") ?: "Tool", line["call"].callKey(),
                    line.text("args").argumentsObject(), line.text("machine"))
                copy(live = next.copy(parts = run.parts + call, status = "Running ${call.name}"))
            }
            "output" -> copy(live = next.copy(parts = run.parts.appendCommandOutput(line.text("text").orEmpty())))
            "tool_result" -> {
                val parts = run.parts.finishCall(line["result"].requiredObject())
                val pending = parts.filterIsInstance<ReplySection.Call>().lastOrNull { it.result == null }
                copy(live = next.copy(parts = parts, status = pending?.let { "Running ${it.name}" } ?: "Waiting for model"))
            }
            "steered" -> copy(live = next.copy(parts = run.parts + ReplySection.User(line.text("prompt").orEmpty())),
                queued = queued + setOfNotNull(line.text("queued")))
            "notice" -> copy(live = next.copy(parts = run.parts + ReplySection.Notice(line.text("text").orEmpty())))
            "compacted" -> copy(live = next.copy(parts = run.parts.closeText() +
                ReplySection.Compaction(line.text("summary").orEmpty())))
            "thought" -> {
                val duration = line["duration"].obj()
                val seconds = (duration?.number("secs") ?: 0L) + (duration?.number("nanos") ?: 0L) / 1e9
                copy(live = next.copy(parts = run.parts + ReplySection.Activity(ResponseActivity().thought(seconds)),
                    status = run.afterPartStatus()))
            }
            "plan" -> copy(live = next, planning = line.flag("on"))
            "client" -> {
                val action = line["action"].obj()
                if (action?.text("action") == "set_goal") copy(live = next, goal = action.text("goal")) else copy(live = next)
            }
            "approval" -> {
                val id = line.number("id") ?: throw WireException()
                val ask = line["ask"].requiredObject()
                copy(live = next.copy(approvals = run.approvals + (id to Approval(id, ask))))
            }
            "decided" -> copy(live = next.copy(approvals = run.approvals - (line.number("id") ?: throw WireException())))
            "end" -> copy(
                live = next.copy(ended = true, approvals = emptyMap(), parts = run.parts.closeText()),
                ending = when (line["ending"].obj()?.text("outcome")) {
                    "failed" -> line["ending"].obj()?.text("error") ?: "The run failed."
                    "interrupted" -> "Run interrupted."
                    else -> null
                },
            )
            else -> copy(live = next) // Unknown events still advance the cursor.
        }
    }
}

private fun JsonArray.queuedItems(): Set<String> = mapNotNull { it.obj() }.filter { it.text("role") == "user" }
    .flatMap { it["content"].array() }.mapNotNull { it.obj() }
    .flatMap { block -> if (block.text("type") == "toolresult") block["content"].array().mapNotNull { it.obj() } else listOf(block) }
    .mapNotNull { it["native"].obj()?.get("item").obj()?.text("hey_outbox_id") }.toSet()

internal data class Run(
    val prompt: String,
    val id: ULong? = null,
    val after: Long? = null,
    val parts: List<ReplySection> = emptyList(),
    val approvals: Map<Long, Approval> = emptyMap(),
    val ended: Boolean = false,
    val status: String? = "Waiting for model",
) {
    fun afterPartStatus(): String = status?.takeIf { it.startsWith("Preparing ") } ?: "Waiting for model"
    val text: String get() = parts.replyText()
}

internal fun parseLine(line: String): JsonElement = try {
    Json.parseToJsonElement(line)
} catch (_: IllegalArgumentException) {
    throw WireException()
}
