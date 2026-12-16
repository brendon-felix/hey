package dev.felixb.hey

import kotlinx.coroutines.runBlocking
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.Assert.*
import org.junit.Test

class ResponseActivityTest {
    private fun line(value: String) = parseLine(value).requiredObject()

    @Test
    fun savesOneResponseAcrossToolResultsAndKeepsActivityInFirstSeenOrder() {
        val transcript = Transcript.snapshot(line("""{
            "plan":true,
            "messages":[
                {"role":"user","content":[{"type":"text","text":"Check this"},
                    {"type":"text","text":"<plan_mode>\nHost reminder\n</plan_mode>"}]},
                {"role":"assistant","content":[{"type":"reasoning","text":"Summary"},
                    {"type":"toolcall","function":{"name":"read"}}]},
                {"role":"user","content":[{"type":"toolresult","content":[]}]},
                {"role":"assistant","content":[{"type":"toolcall","function":{"name":"shell"}},
                    {"type":"toolcall","function":{"name":"read"}},
                    {"type":"toolcall","function":{"name":"exit_plan"}},
                    {"type":"text","text":"Here is the plan."}]},
                {"role":"user","content":[{"type":"text","text":"Next"}]},
                {"role":"assistant","content":[{"type":"text","text":"Done."}]}
            ]
        }"""))
        assertTrue(transcript.planning)
        assertEquals(listOf("Check this", "Here is the plan.", "Next", "Done."), transcript.history.map(Message::text))
        assertEquals("Thought, read 2 files, ran a command", transcript.history[1].activity.summary)
        assertEquals(mapOf("read" to 2, "shell" to 1), transcript.history[1].activity.tools)
        assertTrue(transcript.history.last().activity.summary.isEmpty())
    }

    @Test
    fun replayDoesNotCountActivityTwiceAndPlanChangesFollowTheServer() {
        val events = listOf(
            """{"event":"began","at":0,"run":99}""",
            """{"event":"reasoning","at":1,"text":"Thinking text"}""",
            """{"event":"thought","at":2,"duration":{"secs":2,"nanos":500000000}}""",
            """{"event":"tool_call","at":3,"name":"read"}""",
            """{"event":"began","at":3,"run":99}""",
            """{"event":"tool_call","at":3,"name":"read"}""",
            """{"event":"plan","at":4,"on":false}""",
        )
        val base = Transcript.snapshot(line("""{"messages":[],"running":{"prompt":"Plan"},"plan":true}"""))
        val changed = events.fold(base) { transcript, event -> transcript.event(line(event)) }
        assertFalse(changed.planning)
        assertEquals("Thought, read a file", changed.live?.activity?.summary)
        assertEquals(2.5, changed.live?.activity?.thinkingSeconds ?: 0.0, 0.0)
    }

    @Test
    fun planModeUsesTheThreadsNativeBooleanEndpoint() = runBlocking {
        MockWebServer().use { server ->
            server.enqueue(MockResponse().setResponseCode(204))
            HeyApi(server.url("/"), "test-token").setPlanning("existing", true)
            val request = server.takeRequest()
            assertEquals("PUT", request.method)
            assertEquals("/v1/threads/existing/plan", request.path)
            assertEquals("true", request.body.readUtf8())
        }
    }
}
