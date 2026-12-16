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
            repeat(3) { assertEquals("/v1/threads/same-thread/outbox", server.takeRequest().path) }
        }
    }

    @Test
    fun queueRequestsUseOneStableIdAndKeepUnsignedRunIds() = runBlocking {
        MockWebServer().use { server ->
            val client = HeyApi(server.url("/"), "test-token")
            server.enqueue(MockResponse().setResponseCode(204))
            client.enqueueReply("thread", QueuedReply("Next", id = "follow-id"),
                parseLine("""{"model":"copilot/test","thinking":null}""").requiredObject(), "Goal")
            val post = server.takeRequest()
            assertEquals("POST", post.method)
            assertEquals("android", post.getHeader("x-hey-surface"))
            val payload = parseLine(post.body.readUtf8()).requiredObject()
            assertEquals("follow-id", payload.text("id"))
            assertEquals("follow_up", payload.text("kind"))
            assertEquals("Goal", payload["request"].requiredObject().text("goal"))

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
