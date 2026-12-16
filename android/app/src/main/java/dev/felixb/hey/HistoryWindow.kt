package dev.felixb.hey

import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

// Matches the v1 server's maximum raw entries per page.
internal const val HISTORY_PAGE_SIZE = 100
private const val HISTORY_PREFETCH_ROWS = 24

/** Indices grow toward older history in the reversed transcript list. */
internal fun nearOlderHistory(oldestVisible: Int?, boundary: Int): Boolean =
    oldestVisible != null && oldestVisible in 0..boundary && boundary - oldestVisible <= HISTORY_PREFETCH_ROWS

/** Raw history stays indexed by the host, independent of how rows are grouped. */
internal data class HistoryWindow(
    val start: Int,
    val messages: List<JsonElement>,
    private val legacy: JsonArray? = null,
) {
    private val end get() = start + messages.size

    fun localOlder(): HistoryWindow? = legacy?.let {
        val first = (start - HISTORY_PAGE_SIZE).coerceAtLeast(0)
        HistoryWindow(first, it.subList(first, end), it)
    }

    fun prepend(page: HistoryWindow): HistoryWindow {
        if (page.end != start || page.start >= start) throw WireException()
        return copy(start = page.start, messages = page.messages + messages)
    }

    /** Keep previously loaded pages only when they overlap the refreshed tail. */
    fun refreshed(previous: HistoryWindow?): HistoryWindow {
        if (previous == null || previous.start >= start || previous.end <= start) return this
        val overlap = minOf(previous.end, end) - start
        if (overlap <= 0 || previous.messages.subList(start - previous.start, start - previous.start + overlap) !=
            messages.take(overlap)) return this
        val full = legacy
        if (full != null) return copy(start = previous.start, messages = full.subList(previous.start, end))
        return copy(start = previous.start, messages = previous.messages.take(start - previous.start) + messages)
    }

    fun transcriptFields(line: JsonObject = JsonObject(emptyMap())) =
        JsonObject(line + mapOf("messages" to JsonArray(messages), "history_start" to JsonPrimitive(start)))

    companion object {
        fun read(line: JsonObject, recent: Boolean): HistoryWindow {
            val messages = line["messages"] as? JsonArray ?: throw WireException()
            val start = line.number("history_start")
            if (start != null) {
                if (start < 0 || start > Int.MAX_VALUE - messages.size) throw WireException()
                return HistoryWindow(start.toInt(), messages)
            }
            if (!recent) throw WireException()
            val first = (messages.size - HISTORY_PAGE_SIZE).coerceAtLeast(0)
            return HistoryWindow(first, messages.subList(first, messages.size), messages)
        }
    }
}
