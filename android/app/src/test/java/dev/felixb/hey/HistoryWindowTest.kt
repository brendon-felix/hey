package dev.felixb.hey

import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.Assert.*
import org.junit.Test

class HistoryWindowTest {
    private fun page(start: Int?, ids: IntRange): JsonObject {
        val raw = JsonArray(ids.map { id ->
            parseLine("""{"role":"user","content":[{"type":"text","text":"$id"}]}""")
        })
        return JsonObject(buildMap {
            put("messages", raw)
            if (start != null) put("history_start", JsonPrimitive(start))
        })
    }

    @Test
    fun opensTheTailAndPrependsOlderPagesWithoutChangingExistingRowKeys() = runBlocking {
        MockWebServer().use { server ->
            val client = HeyApi(server.url("/"), "test-token")
            fun enqueue(line: JsonObject) = server.enqueue(MockResponse()
                .setHeader("Content-Type", "application/x-ndjson").setBody("$line\n"))
            enqueue(page(40, 40..79))
            enqueue(page(0, 0..39))
            val window = HistoryWindow.read(client.openRecent("thread").first(), recent = true)
            val recent = Transcript.snapshot(window.transcriptFields())
            assertEquals("/v1/threads/thread?history_limit=40", server.takeRequest().path)
            assertEquals("40", recent.history.first().text)
            val all = Transcript.snapshot(window.prepend(client.olderHistory("thread", window.start)).transcriptFields())
            assertEquals("/v1/threads/thread?history_limit=40&history_before=40", server.takeRequest().path)
            assertEquals((0..79).map(Int::toString), all.history.map(Message::text))
            assertEquals(recent.historyKeys, all.historyKeys.takeLast(40))
        }
    }

    @Test
    fun olderHostsWindowLocallyAndAnOverlappingRefreshKeepsLoadedHistory() {
        val recent = HistoryWindow.read(page(null, 0..59), recent = true)
        assertEquals(20, recent.start)
        assertEquals(40, recent.messages.size)
        val expanded = requireNotNull(recent.localOlder())
        assertEquals(0, expanded.start)
        val newer = HistoryWindow.read(page(null, 0..60), recent = true).refreshed(expanded)
        assertEquals(0, newer.start)
        assertEquals(61, newer.messages.size)
        val differentTail = HistoryWindow.read(page(20, 200..239), recent = true)
        assertEquals(20, differentTail.refreshed(expanded).start)
        assertTrue(runCatching { recent.prepend(HistoryWindow.read(page(0, 0..10), false)) }.exceptionOrNull() is WireException)
    }
}
