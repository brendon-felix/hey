package dev.felixb.hey

import kotlinx.coroutines.runBlocking
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.Assert.*
import org.junit.Test

class ResponseActivityTest {
    private fun line(value: String) = parseLine(value).requiredObject()

    @Test
    fun actionSummaryKeepsCountsAndStatusInOneLabel() {
        fun call(name: String) = ReplySection.Call.read(name, null, null)
        val calls = listOf(call("shell").copy(result = "exit 1", failed = true),
            call("write").copy(result = "written"), call("edit"))
        assertEquals("1 command - 2 file changes - 1 failed", actionSummary(calls, complete = true))
        assertEquals("1 command - 2 file changes - 1 failed - in progress", actionSummary(calls, complete = false))
        assertEquals("1 other action", actionSummary(listOf(call("todo").copy(result = "done")), complete = false))
    }

    @Test
    fun editBatchNamesEveryFileAboveItsChanges() {
        val call = ReplySection.Call.read("edit_many", null, line("""{"files":[
            {"path":"a","edits":[{"old_text":"x","new_text":"y"}]},
            {"path":"b","edits":[{"old_text":"1","new_text":"2"}]}]}""".replace("\n", "")))
        assertTrue(call.isFileChange)
        assertEquals("a, b", call.label)
        assertEquals("a\n− x\n+ y\n\nb\n− 1\n+ 2", call.changes)
    }

    @Test
    fun savesOneResponseAcrossToolResultsAndKeepsActivityInFirstSeenOrder() {
        val transcript = Transcript.snapshot(line("""{
            "plan":true,
            "messages":[
                {"role":"user","content":[{"type":"text","text":"Check this"},
                    {"type":"text","text":"<plan_mode>\nHost reminder\n</plan_mode>"}]},
                {"role":"assistant","content":[{"type":"reasoning","text":"Summary"},
                    {"type":"toolcall","id":"read-first","function":{"name":"read"}}]},
                {"role":"user","content":[{"type":"toolresult","call":"read-first","name":"read","content":[]}]},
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
        val parts = transcript.history[1].parts
        assertEquals(listOf("Thought, read a file", "Read a file"),
            parts.filterIsInstance<ReplySection.Activity>().map { it.details.summary })
        assertEquals("shell", (parts[1] as ReplySection.Call).name)
        assertEquals("Here is the plan.", (parts.last() as ReplySection.Text).text)
        assertTrue(transcript.history.last().parts.isEmpty())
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
        val activity = changed.live?.parts?.displaySections()?.single() as ReplySection.Activity
        assertEquals("Thought, read a file", activity.details.summary)
        assertEquals(2.5, activity.details.thinkingSeconds, 0.0)
    }

    @Test
    fun theGoalFollowsTheServer() {
        val base = Transcript.snapshot(line("""{"messages":[],"running":{"prompt":"Go"},"goal":"all tests pass"}"""))
            .event(line("""{"event":"began","at":0,"run":99}"""))
        assertEquals("all tests pass", base.goal)
        val changed = base.event(line("""{"event":"client","at":1,"action":{"action":"set_goal","goal":"lint is clean"}}"""))
        assertEquals("lint is clean", changed.goal)
        assertEquals("lint is clean", changed.event(line("""{"event":"client","at":2,"action":{"action":"clear"}}""")).goal)
        assertEquals(null, changed.event(line("""{"event":"client","at":2,"action":{"action":"set_goal","goal":null}}""")).goal)
    }

    @Test
    fun keepsVisibleToolOutcomesAndTextBetweenIndependentSummaries() {
        val raw = listOf(
            ReplySection.Call.read("read", "read1", null),
            ReplySection.Text("First section", complete = true),
            ReplySection.Call.read("shell", "shell1", line("""{"command":"printf ok"}""")),
            ReplySection.Call.read("list", "list1", null),
            ReplySection.Call.read("edit", "edit1", line("""{"path":"notes.md","old_text":"title","new_text":"heading"}""")),
            ReplySection.Call.read("search", "failed1", null),
            ReplySection.Text("Final section", complete = true),
        ).finishCall(line("""{"call":"shell1","name":"shell","content":[{"type":"text","text":"ok\n[exit code 0]"}]}"""))
            .finishCall(line("""{"call":"failed1","name":"search","is_error":true,"content":[{"type":"text","text":"Refused"}]}"""))
        val shown = raw.displaySections()
        assertEquals("Read a file", (shown[0] as ReplySection.Activity).details.summary)
        assertEquals("First section", (shown[1] as ReplySection.Text).text)
        assertEquals("Exit 0", (shown[2] as ReplySection.Call).outcome)
        assertEquals("Listed a directory", (shown[3] as ReplySection.Activity).details.summary)
        assertEquals("− title\n+ heading", (shown[4] as ReplySection.Call).changes)
        assertTrue((shown[5] as ReplySection.Call).failed)
        assertEquals("Final section", (shown[6] as ReplySection.Text).text)
    }

    @Test
    fun steeringStaysVisibleInLiveAndSavedReplies() {
        val result = line("""{"name":"read","content":[{"type":"text","text":"Result"},
            {"type":"text","text":"<user_message>\nThe user sent this while you were working. Take it into account as you go on:\n\nUse the other file\n</user_message>"}]}""")
        val saved = Transcript.snapshot(line("""{"messages":[{"role":"user","content":[{"type":"text","text":"Go"}]},
            {"role":"user","content":[${result.toString().replaceFirst("{", "{\"type\":\"toolresult\",")}]},
            {"role":"assistant","content":[{"type":"text","text":"Done"}]}]}"""))
        assertEquals(listOf(ReplySection.User("Use the other file")),
            saved.history.last().parts.filterIsInstance<ReplySection.User>())
        val live = Transcript.snapshot(line("""{"messages":[],"running":{"prompt":"Go"}}"""))
            .event(line("""{"event":"began","at":0,"run":99}"""))
            .event(line("""{"event":"steered","at":1,"prompt":"Use the other file"}"""))
        assertEquals(listOf(ReplySection.User("Use the other file")), live.live?.parts)
    }

    @Test
    fun steeringCanBeSubmittedAndWithdrawn() = runBlocking {
        MockWebServer().use { server ->
            val client = HeyApi(server.url("/"), "test-token")
            repeat(2) { server.enqueue(MockResponse().setResponseCode(204)) }
            client.steer("existing", "Use the other file")
            client.withdrawSteering("existing", "Use the other file")
            val post = server.takeRequest()
            val delete = server.takeRequest()
            assertEquals("/v1/threads/existing/steer", post.path)
            assertEquals("POST", post.method)
            assertEquals("Use the other file", line(post.body.readUtf8()).text("prompt"))
            assertEquals(post.path, delete.path)
            assertEquals("DELETE", delete.method)
            assertEquals("Use the other file", parseLine(delete.body.readUtf8()).text())
        }
    }

    @Test
    fun stopUsesTheNativeRunEndpoint() = runBlocking {
        MockWebServer().use { server ->
            server.enqueue(MockResponse().setResponseCode(204))
            HeyApi(server.url("/"), "test-token").stop("existing")
            val request = server.takeRequest()
            assertEquals("DELETE", request.method)
            assertEquals("/v1/threads/existing/run", request.path)
        }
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
