package dev.felixb.hey

import org.junit.Assert.*
import org.junit.Test

class TranscriptPresentationTest {
    private fun snapshot(messages: String) = Transcript.snapshot(parseLine("""{"messages":$messages}""").requiredObject())

    @Test
    fun compactionIsNotAnOutgoingMessageAndKeepsItsPlaceInHistory() {
        val transcript = snapshot("""[
            {"role":"assistant","content":[{"type":"text","text":"Earlier answer"}]},
            {"role":"user","content":[{"type":"text","text":"The conversation before this point was compacted into this summary:\n\n<summary>\n## Goal\nShip it\n</summary>"}]},
            {"role":"user","content":[{"type":"text","text":"Carry on"}]}
        ]""")
        assertEquals(listOf("assistant", "summary", "user"), transcript.history.map { it.role })
        assertEquals("## Goal\nShip it", transcript.history[1].text)
        assertEquals(listOf("assistant:0", "summary:1:0", "user:2:0"), transcript.historyKeys)
    }

    @Test
    fun liveCompactionIsASeparateTimelineEntry() {
        val transcript = Transcript(emptyList(), live = Run(prompt = "Continue", id = 1uL))
        val event = parseLine("""{"event":"compacted","at":2,"summary":"## Goal\nKeep working","before":200,"after":30}""")
        assertEquals(listOf(ReplySection.Compaction("## Goal\nKeep working")),
            transcript.event(event.requiredObject()).live?.parts)
    }

    @Test
    fun hidesGeneratedRemindersAndAutomaticPromptsButKeepsLiteralMarkup() {
        val transcript = Transcript.snapshot(parseLine("""{
            "running":{"prompt":"`turing` reconnected. You asked to be continued when it did: private continuation"},
            "messages":[
                {"role":"user","content":[{"type":"text","text":"The hey host restarted while you were answering, which stopped your reply. Carry on from where you left off, unless it was already done."}]},
                {"role":"user","content":[{"type":"text","text":"<plan_mode>\nThis conversation is in plan mode: only tools that change nothing run. Investigate, then present your plan with `exit_plan`; the user approves it before you change anything.\n</plan_mode>"}]},
                {"role":"user","content":[{"type":"text","text":"<context>\nThe following items were attached by the user. They are up-to-date and don't need to be re-read.\n\n<skills>\nInternal skill instructions\n</skills>\n</context>"}]},
                {"role":"user","content":[{"type":"text","text":"<summary>Literal example</summary>"},{"type":"text","text":"<plan_mode>Literal example</plan_mode>"}]}
            ]
        }""").requiredObject())
        assertEquals(listOf("<summary>Literal example</summary>", "<plan_mode>Literal example</plan_mode>"),
            transcript.history.map { it.text })
        assertEquals("", transcript.live?.prompt)
    }
}
