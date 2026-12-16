package dev.felixb.hey

import org.junit.Assert.*
import org.junit.Test

class ActionReviewTest {
    private fun line(value: String) = parseLine(value).requiredObject()

    @Test
    fun liveActivityKeepsEachInvocationAndUpdatesItsOwnResult() {
        val transcript = Transcript.snapshot(line("""{"messages":[],"running":{"prompt":"Research"}}"""))
            .event(line("""{"event":"began","at":0,"run":1}"""))
            .event(line("""{"event":"tool_call","at":1,"call":"one","name":"web_search","args":"{\"query\":\"Compose\"}"}"""))
            .event(line("""{"event":"tool_call","at":2,"call":"two","name":"web_search","args":"{\"query\":\"Material\"}"}"""))
            .event(line("""{"event":"tool_result","at":3,"result":{"call":"two","name":"web_search","content":[{"type":"text","text":"Material docs"}]}}"""))
        val activity = (transcript.live!!.parts.displaySections().single() as ReplySection.Activity).details
        assertEquals("Searched the web twice", activity.summary)
        assertEquals(listOf("Compose", "Material"), activity.calls.map { it.label })
        assertEquals(listOf(null, "Material docs"), activity.calls.map { it.result })
    }

    @Test
    fun savedActivityPreservesSkillAgentAndFetchDetailsWithoutReasoning() {
        val saved = Transcript.snapshot(line("""{
            "messages":[
                {"role":"user","content":[{"type":"text","text":"Check this"}]},
                {"role":"assistant","content":[
                    {"type":"reasoning","text":"Only the reasoning count should be retained"},
                    {"type":"toolcall","id":"skill1","function":{"name":"skill","arguments":{"name":"research"}}},
                    {"type":"toolcall","id":"agent1","function":{"name":"spawn_agents","arguments":{"agents":[{"label":"Check docs","message":"Do the work"}]}}},
                    {"type":"toolcall","id":"fetch1","function":{"name":"fetch","arguments":{"url":"https://example.com"}}}
                ]},
                {"role":"user","content":[
                    {"type":"toolresult","call":"fetch1","name":"fetch","content":[{"type":"text","text":"Example page"},
                        {"type":"text","text":"Hook context, not part of the tool output"}]}
                ]},
                {"role":"assistant","content":[{"type":"text","text":"Done"}]}
            ]
        }"""))
        val activity = (saved.history.last().parts.first() as ReplySection.Activity).details
        assertEquals("Thought, loaded a skill, ran a subagent batch, fetched a page", activity.summary)
        assertEquals(listOf("research", "Check docs", "https://example.com"), activity.calls.map { it.label })
        assertEquals("Example page", activity.calls.last().output)
    }

    @Test
    fun terminalSeparatesExitStatusAndStripsControlSequences() {
        val call = ReplySection.Call.read("shell", "exec", line("""{"command":"make","cwd":"/project"}"""))
        val finished = call.finish(line("""{"content":[{"type":"text","text":"line 1\r\n\u001b[31merror\u001b[0m\n[exit code 2]"}]}"""))
        assertEquals("/project", finished.workingDirectory)
        assertEquals("Exit 2", finished.outcome)
        assertTrue(finished.failed)
        assertEquals("line 1\nerror", stripTerminalEscapes(finished.terminalOutput))
        assertEquals("link", stripTerminalEscapes("\u001b]8;;https://example.com\u001b\\link\u001b]8;;\u001b\\"))
        val timedOut = call.finish(line("""{"content":[{"type":"text","text":"working\n[timed out after 10s]"}]}"""))
        assertEquals("Timed out after 10s", timedOut.outcome)
        assertTrue(timedOut.failed)
        assertEquals("working", timedOut.terminalOutput)
    }

    @Test
    fun writePreviewKeepsBlankLinesWithoutAddingOneForTheFinalNewline() {
        val call = ReplySection.Call.read("write", null, line("""{"path":"main.kt","content":"val one = 1\r\n\r\nval two = 2\r\n"}"""))
        assertEquals("+ val one = 1\n+ \n+ val two = 2", call.changes)
    }

    @Test
    fun diffMarkersPreserveSourceIndentationAndSyntaxTokens() {
        assertEquals(ReviewDiffLine("−", "  val old = true"), parseReviewDiffLine("−   val old = true"))
        assertEquals(ReviewDiffLine("+", "  val new = 123"), parseReviewDiffLine("+   val new = 123"))
        assertEquals(ReviewDiffLine("", "…"), parseReviewDiffLine("…"))
        val tokens = reviewLexer("/project/Test.kt")!!.findAll("val greeting = \"// string\" // 123").toList()
        assertEquals("val", tokens[0].groups[3]?.value)
        assertEquals("\"// string\"", tokens[1].groups[2]?.value)
        assertEquals("// 123", tokens[2].groups[1]?.value)
        assertNull(reviewLexer("notes.txt"))
    }
}
