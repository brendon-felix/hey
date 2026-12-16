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
            enqueue(page(120, 120..219))
            enqueue(page(20, 20..119))
            enqueue(page(0, 0..19))
            val window = HistoryWindow.read(client.openRecent("thread").first(), recent = true)
            val recent = Transcript.snapshot(window.transcriptFields())
            assertEquals("/v1/threads/thread?history_limit=100", server.takeRequest().path)
            assertEquals("120", recent.history.first().text)
            val expanded = window.prepend(client.olderHistory("thread", window.start))
            assertEquals("/v1/threads/thread?history_limit=100&history_before=120", server.takeRequest().path)
            val all = Transcript.snapshot(expanded.prepend(client.olderHistory("thread", expanded.start)).transcriptFields())
            assertEquals("/v1/threads/thread?history_limit=100&history_before=20", server.takeRequest().path)
            assertEquals((0..219).map(Int::toString), all.history.map(Message::text))
            assertEquals(recent.historyKeys, all.historyKeys.takeLast(100))
        }
    }

    @Test
    fun prefetchesBeforeTheOlderBoundaryAndStopsAfterAPageExtendsIt() {
        assertFalse(nearOlderHistory(null, 100))
        assertFalse(nearOlderHistory(75, 100))
        assertTrue(nearOlderHistory(76, 100))
        assertTrue(nearOlderHistory(99, 100))
        assertTrue(nearOlderHistory(100, 100))
        assertFalse(nearOlderHistory(100, 200))
    }

    @Test
    fun olderHostsWindowLocallyAndAnOverlappingRefreshKeepsLoadedHistory() {
        val recent = HistoryWindow.read(page(null, 0..119), recent = true)
        assertEquals(20, recent.start)
        assertEquals(100, recent.messages.size)
        val expanded = requireNotNull(recent.localOlder())
        assertEquals(0, expanded.start)
        val newer = HistoryWindow.read(page(null, 0..120), recent = true).refreshed(expanded)
        assertEquals(0, newer.start)
        assertEquals(121, newer.messages.size)
        val differentTail = HistoryWindow.read(page(20, 200..299), recent = true)
        assertEquals(20, differentTail.refreshed(expanded).start)
        assertTrue(runCatching { recent.prepend(HistoryWindow.read(page(0, 0..10), false)) }.exceptionOrNull() is WireException)
    }
}
