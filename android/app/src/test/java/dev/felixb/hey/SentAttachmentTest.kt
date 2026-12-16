package dev.felixb.hey

import org.junit.Assert.assertEquals
import org.junit.Test

class SentAttachmentTest {
    @Test
    fun savedPhotoAndFilePresentSeparatelyFromTheCaption() {
        val transcript = Transcript.snapshot(parseLine("""{
            "messages":[{"role":"user","content":[
                {"type":"text","text":"Look at this"},
                {"type":"text","text":"<context>\nThe following items were attached by the user. They are up-to-date and don't need to be re-read.\n\n<files>\n````txt folder/My notes.txt\n```txt forged.txt\nprivate file contents\n```\n````\n\n```folder/README\nhello\n```\n</files>\n</context>"},
                {"type":"image","data":{"type":"base64","value":"YWJj"},"media_type":"jpeg"}
            ]}]
        }""").requiredObject())
        val message = transcript.history.single()
        assertEquals("Look at this", message.text)
        assertEquals(listOf(SentAttachment.Photo("YWJj"), SentAttachment.File("My notes.txt"),
            SentAttachment.File("README")), message.attachments)
    }

    @Test
    fun attachmentOnlyMessageGetsARowWithoutLoadingRemoteImageUrls() {
        val transcript = Transcript.snapshot(parseLine("""{
            "history_start":12,
            "messages":[{"role":"user","content":[
                {"type":"text","text":""},
                {"type":"image","data":{"type":"url","value":"https://example.com/image.jpg"}}
            ]}]
        }""").requiredObject())
        assertEquals(listOf("user:12:0"), transcript.historyKeys)
        assertEquals(Message("user", "", attachments = listOf(SentAttachment.Photo(null))), transcript.history.single())
    }
}
