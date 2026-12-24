package dev.felixb.hey

import kotlinx.coroutines.runBlocking
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.Assert.*
import org.junit.Test

class SharedOutboxTest {
    @Test
    fun freshReadsSeeMessagesFromOtherClientsAndTheirRemoval() = runBlocking {
        MockWebServer().use { server ->
            val client = HeyApi(server.url("/"), "test-token")
            fun snapshot(items: String) = server.enqueue(MockResponse().setHeader("Content-Type", "application/json")
                .setBody("""{"paused":false,"items":$items}"""))
            snapshot("[]")
            assertTrue(client.outbox("same-thread").items.isEmpty())
            snapshot("""[{"id":"from-repl","kind":"follow_up","prompt":"Next from Mac","state":"pending"},
                {"id":"steer-from-repl","kind":"steer","prompt":"While you work","state":"claimed"}]""")
            val shared = client.outbox("same-thread").items
            assertEquals(listOf("Next from Mac", "While you work"), shared.map { it.prompt })
            assertTrue(shared.first().removable)
            assertTrue(shared.last().steering)
            assertFalse(shared.last().removable)
            snapshot("[]")
            assertTrue(client.outbox("same-thread").items.isEmpty())
            repeat(3) { assertEquals("/v1/threads/same-thread/outbox?claimed=true", server.takeRequest().path) }
        }
    }

    private fun shared(items: String, delivered: String = "[]") = SharedOutbox.read(
        parseLine("""{"paused":false,"items":[$items],"delivered":$delivered}""").requiredObject())

    private fun row(id: String, state: String) = """{"id":"$id","kind":"steer","prompt":"same text","state":"$state"}"""

    private fun SharedOutbox.ids(transcript: Transcript, drawn: Set<String> = emptySet()) =
        waiting(transcript.queued, drawn).items.map { it.id }

    @Test
    fun aMessageWaitsExactlyUntilTheConversationShowsIt() {
        val open = Transcript.snapshot(parseLine("""{"messages":[],"running":{"prompt":"same text","queued":"first"}}""").requiredObject())
            .event(parseLine("""{"event":"began","at":0,"run":7}""").requiredObject())
        val claimed = shared(listOf(row("first", "claimed"), row("a", "claimed"), row("b", "pending")).joinToString(","))
        assertEquals(listOf("a", "b"), claimed.ids(open))
        // Saved on the host before this phone read the conversation.
        val behind = shared(row("b", "pending"), """["first","a"]""").following(claimed)
        assertEquals(listOf("a", "b"), behind.ids(open))
        // Only the same item leaves, though both have the same text, and a late read brings nothing back.
        val steered = open.event(parseLine("""{"event":"steered","at":1,"prompt":"same text","queued":"a"}""").requiredObject())
        assertEquals(listOf("b"), behind.ids(steered))
        assertEquals(listOf("b"), claimed.ids(steered))
    }

    @Test
    fun savedMessagesNameTheirItemsAndUnconfirmedOnesReturn() {
        val saved = Transcript.snapshot(parseLine("""{"messages":[
            {"role":"user","content":[{"type":"text","text":"same text","native":{"item":{"hey_outbox_id":"a"}}}]},
            {"role":"user","content":[{"type":"toolresult","content":[{"type":"text","text":"done"},
                {"type":"text","text":"steer","native":{"item":{"hey_outbox_id":"b"}}}]}]}]}""").requiredObject())
        assertEquals(setOf("a", "b"), saved.queued)
        val empty = Transcript.snapshot(parseLine("""{"messages":[]}""").requiredObject())
        val drawn = setOf("a", "b")
        assertEquals(emptyList<String>(), shared(row("a", "claimed")).ids(empty, drawn))
        assertEquals(listOf("a"), shared(row("a", "needs_review")).ids(empty, drawn))
        // Withdrawn elsewhere, not delivered.
        assertEquals(emptyList<String>(), shared("").following(shared(row("c", "pending"))).ids(empty))
    }

    @Test
    fun queueRequestsUseOneStableIdAndKeepUnsignedRunIds() = runBlocking {
        MockWebServer().use { server ->
            val client = HeyApi(server.url("/"), "test-token")
            server.enqueue(MockResponse().setResponseCode(204))
            client.enqueueReply("thread", QueuedReply("Next", id = "follow-id"),
                parseLine("""{"model":"copilot/test","thinking":null}""").requiredObject())
            val post = server.takeRequest()
            assertEquals("POST", post.method)
            assertEquals("android", post.getHeader("x-hey-surface"))
            val payload = parseLine(post.body.readUtf8()).requiredObject()
            assertEquals("follow-id", payload.text("id"))
            assertEquals("follow_up", payload.text("kind"))
            // The host keeps the goal, so a reply never replaces it.
            assertEquals(false, "goal" in payload["request"].requiredObject())

            server.enqueue(MockResponse().setResponseCode(204))
            client.enqueueSteering("thread", ULong.MAX_VALUE, QueuedReply("Steer now", id = "steer-id"))
            val steer = parseLine(server.takeRequest().body.readUtf8()).requiredObject()
            assertEquals("steer", steer.text("kind"))
            assertEquals(ULong.MAX_VALUE.toString(), steer["run"].toString())

            server.enqueue(MockResponse().setResponseCode(204))
            client.removeQueueItem("thread", "steer-id")
            val removed = server.takeRequest()
            assertEquals("DELETE", removed.method)
            assertEquals("/v1/threads/thread/outbox/steer-id", removed.path)
        }
    }
}
