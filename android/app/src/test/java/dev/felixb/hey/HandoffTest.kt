package dev.felixb.hey

import java.io.EOFException
import kotlinx.coroutines.flow.collect
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.Assert.*
import org.junit.Test

class HandoffTest {
    private val wire = checkNotNull(javaClass.getResourceAsStream("/handoff.ndjson"))
        .bufferedReader().use { it.readLines() }

    @Test
    fun composerKeepsSendStopAndCommandsInTheSameSlot() {
        assertEquals(ComposerAction.Send, composerAction("", running = false))
        assertEquals(ComposerAction.Stop, composerAction("  ", running = true))
        assertEquals(ComposerAction.Send, composerAction("follow up", running = true))
        assertEquals(ComposerAction.Run, composerAction("/goal done", running = true))
        assertEquals(ComposerAction.Send, composerAction("//goal", running = true))
    }

    @Test
    fun slashCommandsAreFilteredAndKeepTheirArguments() {
        assertEquals(listOf(SlashCommand.Goal), commandSuggestions("/go"))
        assertEquals(SlashInput("goal", "all tests pass"), slashInput(" /goal all tests pass "))
        assertTrue(commandSuggestions("/goal ").isEmpty())
        assertNull(slashInput("//goal"))
        assertNull(slashInput("/home/user"))
        assertNull(slashInput("Text with /goal"))
    }

    @Test
    fun liveGoalUsesTheThreadControlInsteadOfPostingAReply() = runBlocking {
        MockWebServer().use { server ->
            val client = HeyApi(server.url("/hey/"), "test-token")
            repeat(2) { server.enqueue(MockResponse().setResponseCode(204)) }
            client.goal("thread", "all tests pass")
            client.goal("thread", null)
            for (expected in listOf("\"all tests pass\"", "null")) {
                val request = server.takeRequest()
                assertEquals("PUT", request.method)
                assertEquals("/hey/v1/threads/thread/goal", request.path)
                assertEquals(expected, request.body.readUtf8())
            }
        }
    }

    @Test
    fun spinnerFollowsModelAndToolPhases() {
        var state = Transcript.snapshot(parseLine(wire.first()).requiredObject())
            .event(parseLine(wire[1]).requiredObject())
        assertEquals("Waiting for model", state.live?.status)
        fun event(json: String, status: String?) {
            state = state.event(parseLine(json).requiredObject())
            assertEquals(status, state.live?.status)
        }
        event("""{"event":"reasoning","text":"thinking"}""", "Thinking")
        event("""{"event":"tool_call_start","name":"shell"}""", "Preparing shell")
        event("""{"event":"part_end"}""", "Preparing shell")
        event("""{"event":"tool_call","name":"shell","args":"{}"}""", "Running shell")
        event("""{"event":"text","text":"Done"}""", null)
        event("""{"event":"part_end"}""", "Waiting for model")
    }

    @Test
    fun followsFromTheLastCompleteLineAndReplacesTheLiveTailWithSavedHistory() = runBlocking {
        MockWebServer().use { server ->
            val client = HeyApi(server.url("/hey/"), "test-token")
            // Deliberately break a line after a visible pending approval.
            server.enqueue(stream(wire.take(4).joinToString("\n", postfix = "\n") + "{\"event\":"))
            var state: Transcript? = null
            val error = runCatching {
                client.open("thread").collect { line ->
                    state = state?.event(line) ?: Transcript.snapshot(line)
                }
            }.exceptionOrNull()
            assertTrue(error is EOFException)
            val active = requireNotNull(state?.live)
            assertEquals(ULong.MAX_VALUE, active.id)
            assertEquals(2L, active.after)
            assertEquals("Terminal prompt", active.prompt)
            assertEquals("Continue?", active.approvals[0]?.ask?.text("question"))
            assertEquals("Working", active.text)
            val open = server.takeRequest()
            assertEquals("/hey/v1/threads/thread", open.path)
            assertEquals("Bearer test-token", open.getHeader("Authorization"))
            assertEquals("2", open.getHeader("x-hey-protocol"))
            assertNull(open.getHeader("x-hey-machine"))

            server.enqueue(MockResponse().setResponseCode(204).setHeader("x-hey-protocol", "2"))
            client.answer("thread", ULong.MAX_VALUE, 0, JsonObject(mapOf("answer" to JsonPrimitive("Yes"))))
            val decision = server.takeRequest()
            assertEquals("POST", decision.method)
            assertEquals("/hey/v1/threads/thread/runs/18446744073709551615/approvals/0", decision.path)
            assertEquals("{\"answer\":\"Yes\"}", decision.body.readUtf8())

            val resumeBegan = wire[1].replace("\"at\":0", "\"at\":2")
            // Heartbeats are blank; a duplicate cursor and an unrecognized event cannot
            // alter existing text. Gaps are legal (the host suppresses resolved asks).
            val replay = listOf(resumeBegan, "", wire[2], wire[4], wire[5],
                """{"at":7,"event":"from_a_newer_host"}""", wire[6].replace("\"at\":5", "\"at\":8"))
            server.enqueue(stream(replay.joinToString("\n", postfix = "\n")))
            client.follow("thread", ULong.MAX_VALUE, 2).collect { line -> state = requireNotNull(state).event(line) }
            assertEquals("/hey/v1/threads/thread/runs/18446744073709551615?after=2", server.takeRequest().path)
            val ended = requireNotNull(state.live)
            assertTrue(ended.ended)
            assertTrue(ended.approvals.isEmpty())
            assertEquals("Working…done.", ended.text)
            assertEquals(8L, ended.after)

            server.enqueue(stream(wire.last() + "\n"))
            val saved = Transcript.snapshot(client.open("thread").toList().single())
            assertNull(saved.live)
            assertEquals(listOf("Earlier prompt", "Earlier answer", "Terminal prompt", "Working…done."),
                saved.history.map(Message::text))
        }
    }

    @Test
    fun rejectsADifferentVersionAndNeverRetriesAConflictingDecision() = runBlocking {
        MockWebServer().use { server ->
            val client = HeyApi(server.url("/"), "test-token")
            server.enqueue(stream(wire[0] + "\n").setHeader("x-hey-protocol", "3"))
            assertTrue(runCatching { client.open("thread").toList() }.exceptionOrNull() is ProtocolMismatch)
            server.enqueue(MockResponse().setResponseCode(409))
            val error = runCatching { client.answer("thread", 5u, 0, JsonPrimitive("once")) }.exceptionOrNull()
            assertEquals(409, (error as HttpFailure).status)
            assertEquals(2, server.requestCount)
        }
    }

    @Test
    fun neverAutomaticallyRetriesADecisionEvenWhenTheServerAsks() = runBlocking {
        MockWebServer().use { server ->
            val client = HeyApi(server.url("/"), "test-token")
            server.enqueue(MockResponse().setResponseCode(503).setHeader("Retry-After", "0"))
            server.enqueue(MockResponse().setResponseCode(204))
            val error = runCatching { client.answer("thread", 5u, 0, JsonPrimitive("once")) }.exceptionOrNull()
            assertEquals(503, (error as HttpFailure).status)
            assertEquals(1, server.requestCount)
        }
    }

    @Test
    fun continuesTheExistingThreadUsingTheHostsModelAndReopensTheSavedReply() = runBlocking {
        MockWebServer().use { server ->
            val client = HeyApi(server.url("/"), "test-token")
            server.enqueue(MockResponse().setHeader("Content-Type", "application/json")
                .setBody("""{"model":"example/model","thinking":"high"}"""))
            server.enqueue(stream("\n" + wire[1] + "\n"))
            assertEquals(ULong.MAX_VALUE, client.start("existing", "Terminal prompt", client.defaults()))
            assertEquals("/v1/defaults", server.takeRequest().path)
            val request = server.takeRequest()
            assertEquals("POST", request.method)
            assertEquals("/v1/threads/existing/run", request.path)
            val payload = parseLine(request.body.readUtf8()).requiredObject()
            assertEquals("example/model", payload.text("model"))
            assertEquals("high", payload.text("thinking"))
            assertEquals("android", request.getHeader("x-hey-surface"))
            assertFalse("Older v1 hosts cannot decode an Android body variant", "surface" in payload)
            assertEquals("Terminal prompt", payload.text("prompt"))

            server.enqueue(stream(wire.last() + "\n"))
            val history = Transcript.snapshot(client.open("existing").toList().single()).history
            assertEquals(listOf(Message("user", "Terminal prompt"), Message("assistant", "Working…done.")),
                history.takeLast(2))
        }
    }

    @Test
    fun composerOffersAttachmentsForStandaloneAtAndSendsBytesOnTheSameThread() = runBlocking {
        assertTrue(attachmentTrigger("Compare with @"))
        assertTrue(attachmentTrigger("@"))
        assertFalse(attachmentTrigger("name@"))
        assertFalse(attachmentTrigger("/goal @"))
        MockWebServer().use { server ->
            val client = HeyApi(server.url("/"), "test-token")
            val model = JsonObject(mapOf("model" to JsonPrimitive("example/model")))
            val attachment = parseLine("""{"kind":"file","path":"test.txt","text":"test content"}""").requiredObject()
            server.enqueue(stream(wire[1] + "\n"))
            client.start("existing", "Read this", model, attachments = listOf(ChatAttachment("test.txt", attachment)))
            val request = server.takeRequest()
            assertEquals("/v1/threads/existing/run", request.path)
            val payload = parseLine(request.body.readUtf8()).requiredObject()
            assertEquals(attachment, payload["attachments"].array().single())
        }
    }

    @Test
    fun pdfBytesSurviveBothImmediateAndQueuedSends() = runBlocking {
        MockWebServer().use { server ->
            val client = HeyApi(server.url("/"), "test-token")
            val model = JsonObject(mapOf("model" to JsonPrimitive("example/model")))
            val pdf = parseLine("""{"kind":"pdf","path":"fixture.pdf","data":"JVBERi0xLjQ="}""").requiredObject()
            val files = listOf(ChatAttachment("fixture.pdf", pdf))
            server.enqueue(stream(wire[1] + "\n"))
            client.start("existing", "Read this PDF", model, attachments = files)
            val start = server.takeRequest()
            assertEquals("2", start.getHeader("x-hey-protocol"))
            assertEquals(pdf, parseLine(start.body.readUtf8()).requiredObject()["attachments"].array().single())

            server.enqueue(MockResponse().setResponseCode(204).setHeader("x-hey-protocol", "2"))
            client.enqueueReply("existing", QueuedReply("Read this PDF", files, id = "item"), model, null)
            val queued = server.takeRequest()
            assertEquals("/v1/threads/existing/outbox", queued.path)
            val request = parseLine(queued.body.readUtf8()).requiredObject()["request"] as JsonObject
            assertEquals(pdf, request["attachments"].array().single())
        }
    }

    @Test
    fun doesNotRepeatStartingAPromptWithAnUnconfirmedResponse() = runBlocking {
        MockWebServer().use { server ->
            val client = HeyApi(server.url("/"), "test-token")
            val model = JsonObject(mapOf("model" to JsonPrimitive("example/model")))
            server.enqueue(MockResponse().setResponseCode(503).setHeader("Retry-After", "0"))
            server.enqueue(stream(wire[1] + "\n"))
            val error = runCatching { client.start("existing", "A single message", model) }.exceptionOrNull()
            assertEquals(503, (error as HttpFailure).status)
            assertEquals(1, server.requestCount)
        }
    }

    @Test
    fun connectionRejectsCleartextAndUserInfo() {
        assertNull(Connection.read("http://example.test", "test-token"))
        assertNull(Connection.read("https://user@example.test", "test-token"))
        assertNotNull(Connection.read("https://example.test:8443", "test-token"))
    }

    private fun stream(text: String) = MockResponse().setHeader("Content-Type", "application/x-ndjson")
        .setHeader("x-hey-protocol", "2").setBody(text)
}
