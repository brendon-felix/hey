package dev.felixb.hey

import java.util.UUID
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject

internal data class QueuedReply(
    val text: String,
    val attachments: List<ChatAttachment> = emptyList(),
    val id: String = UUID.randomUUID().toString(),
)

internal data class Outbox(val items: List<QueuedReply> = emptyList(), val paused: Boolean = false) {
    val ready: QueuedReply? get() = items.firstOrNull().takeUnless { paused }

    fun enqueue(reply: QueuedReply) = copy(items = items + reply)
    fun prioritize(reply: QueuedReply) = copy(items = listOf(reply) + items, paused = false)
    fun restoreUnconfirmed(reply: QueuedReply) = prioritize(reply).copy(paused = true)
    fun remove(id: String): Outbox = copy(items = items.filterNot { it.id == id }).let {
        if (it.items.isEmpty()) Outbox() else it
    }
}

internal data class SharedQueueItem(val id: String, val kind: String, val prompt: String, val state: String) {
    val steering: Boolean get() = kind == "steer"
    val removable: Boolean get() = state == "pending" || state == "needs_review"
}

internal data class SharedOutbox(val paused: Boolean, val items: List<SharedQueueItem>,
    val delivered: Set<String> = emptySet()) {
    /** Keeps a delivered item until the conversation that holds it has been read. */
    fun following(before: SharedOutbox?): SharedOutbox {
        val listed = items.mapTo(mutableSetOf()) { it.id }
        val unread = before?.items.orEmpty().filter { it.id in delivered && it.id !in listed }.map { it.copy(state = "claimed") }
        return if (unread.isEmpty()) this else copy(items = unread + items)
    }

    /**
     * What still waits: nothing the conversation shows now, nor what it showed
     * before, unless the host then could not confirm its delivery.
     */
    fun waiting(rendered: Set<String>, drawn: Set<String>): SharedOutbox =
        copy(items = items.filter { it.id !in rendered && (it.state == "needs_review" || it.id !in drawn) })

    companion object {
        fun read(line: JsonObject): SharedOutbox {
            val items = line["items"] as? JsonArray ?: throw WireException()
            return SharedOutbox(line.flag("paused"), items.map { value ->
                val row = value.requiredObject()
                SharedQueueItem(row.text("id") ?: throw WireException(), row.text("kind") ?: throw WireException(),
                    row.text("prompt") ?: throw WireException(), row.text("state") ?: throw WireException())
            }, line["delivered"].array().mapNotNull { it.text() }.toSet())
        }
    }
}

internal data class PendingSteer(val run: ULong, val text: String, val occurrence: Int) {
    fun stillPending(live: Run?): Boolean {
        if (live == null || live.ended) return false
        if (live.id == null) return true // A fresh snapshot is followed by the run id and replay.
        return live.id == run && live.steersOf(text) < occurrence
    }
}

internal fun Run.steersOf(text: String): Int = parts.count { it is ReplySection.User && it.text == text }
