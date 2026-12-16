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

internal data class ThreadSummary(val id: String, val title: String, val status: String) {
    companion object {
        fun read(value: JsonElement): ThreadSummary? {
            val row = value.obj() ?: return null
            if (row.flag("archived")) return null
            val id = row.text("id") ?: return null
            return ThreadSummary(id, row.text("title").orEmpty().ifBlank { id }, row.text("status") ?: "idle")
        }
    }
}

internal data class ThreadActivity(val run: ULong?, val status: String, val archived: Boolean)

internal fun JsonObject.activities() = mapNotNull { (id, value) ->
    value.obj()?.let { id to ThreadActivity(it.runId("run"), it.text("status") ?: "idle", it.flag("archived")) }
}.toMap()

internal data class Message(val role: String, val text: String)
internal data class Approval(val id: Long, val ask: JsonObject)

internal data class Transcript(
    val history: List<Message>,
    val live: Run? = null,
    val ending: String? = null,
) {
    companion object {
        fun snapshot(line: JsonObject): Transcript {
            val history = (line["messages"] as? JsonArray ?: throw WireException()).mapNotNull { value ->
                val message = value.obj() ?: return@mapNotNull null
                val role = message.text("role") ?: return@mapNotNull null
                if (role != "user" && role != "assistant") return@mapNotNull null
                val text = message["content"].array().mapNotNull { block ->
                    block.obj()?.takeIf { it.text("type") == "text" }?.text("text")
                }.joinToString("\n\n")
                text.takeIf(String::isNotBlank)?.let { Message(role, it) }
            }
            return Transcript(history, line["running"].obj()?.let { Run(prompt = it.text("prompt").orEmpty()) })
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
            "text" -> copy(live = next.copy(text = run.text + line.text("text").orEmpty()))
            "part_end" -> copy(live = next.copy(text = run.text.trimEnd() + "\n\n"))
            "tool_call" -> copy(live = next.copy(tools = run.tools + (line.text("name") ?: "Tool")))
            "approval" -> {
                val id = line.number("id") ?: throw WireException()
                val ask = line["ask"].requiredObject()
                copy(live = next.copy(approvals = run.approvals + (id to Approval(id, ask))))
            }
            "decided" -> copy(live = next.copy(approvals = run.approvals - (line.number("id") ?: throw WireException())))
            "end" -> copy(
                live = next.copy(ended = true, approvals = emptyMap()),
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

internal data class Run(
    val prompt: String,
    val id: ULong? = null,
    val after: Long? = null,
    val text: String = "",
    val tools: List<String> = emptyList(),
    val approvals: Map<Long, Approval> = emptyMap(),
    val ended: Boolean = false,
)

internal fun parseLine(line: String): JsonElement = try {
    Json.parseToJsonElement(line)
} catch (_: IllegalArgumentException) {
    throw WireException()
}
