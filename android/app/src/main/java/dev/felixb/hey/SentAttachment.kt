package dev.felixb.hey

import kotlinx.serialization.json.JsonObject

internal sealed interface SentAttachment {
    data class Photo(val base64: String?) : SentAttachment
    data class File(val name: String) : SentAttachment
}

internal fun JsonObject.sentPhoto(): SentAttachment.Photo {
    val source = this["data"].obj()
    return SentAttachment.Photo(source?.takeIf { it.text("type") in setOf("base64", "string") }?.text("value"))
}

internal fun ChatAttachment.sentAttachment(): SentAttachment = if (payload.text("kind") == "image") {
    SentAttachment.Photo(payload.text("data"))
} else SentAttachment.File(name)

// Decode the generated <files> section, skipping each complete fenced body so
// file contents (including nested fences) never appear as extra cards.
internal fun attachedFiles(context: String): List<SentAttachment.File> {
    val lines = context.lineSequence().iterator()
    while (lines.hasNext() && lines.next() != "<files>") Unit
    val files = mutableListOf<SentAttachment.File>()
    while (lines.hasNext()) {
        val header = lines.next()
        if (header == "</files>") break
        if (header.isEmpty()) continue
        val fenceLength = header.takeWhile { it == '`' }.length
        if (fenceLength < 3) break
        val tag = header.drop(fenceLength)
        val fence = header.take(fenceLength)
        var closed = false
        while (lines.hasNext()) {
            if (lines.next() == fence) {
                closed = true
                break
            }
        }
        if (!closed) break
        val rest = tag.substringAfter(' ', "")
        val path = if (rest.substringAfterLast('/').substringAfterLast('.', "") == tag.substringBefore(' ') &&
            rest.isNotEmpty()) rest else tag
        path.substringAfterLast('/').filterNot(Char::isISOControl).take(160).takeIf(String::isNotBlank)?.let {
            files += SentAttachment.File(it)
        }
    }
    return files
}
