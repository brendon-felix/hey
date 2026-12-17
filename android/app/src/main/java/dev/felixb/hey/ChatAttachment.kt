package dev.felixb.hey

import android.content.ContentResolver
import android.net.Uri
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.provider.OpenableColumns
import android.util.Base64
import java.io.ByteArrayOutputStream
import java.io.IOException
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

// Leave room for base64/JSON and the prompt below the private proxy's body limit.
private const val MAX_FILE_SIZE = 512 * 1024
internal const val MAX_ATTACHMENTS_WIRE = 700 * 1024
internal const val MAX_ATTACHMENTS = 5

internal data class ChatAttachment(val name: String, val payload: JsonObject) {
    val wireBytes: Int = payload.toString().encodeToByteArray().size
}

internal fun attachmentTrigger(draft: String): Boolean =
    slashInput(draft) == null && draft.endsWith('@') && (draft.length == 1 || draft[draft.lastIndex - 1].isWhitespace())

internal fun readChatAttachment(resolver: ContentResolver, uri: Uri, maxImageBytes: Int = MAX_FILE_SIZE): ChatAttachment {
    val name = resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
        if (cursor.moveToFirst()) cursor.getString(0) else null
    }?.substringAfterLast('/')?.filterNot(Char::isISOControl)?.take(120)?.ifBlank { null } ?: "Attachment"
    val mime = resolver.getType(uri)
    val pdf = mime == "application/pdf" || name.endsWith(".pdf", ignoreCase = true)
    val imageFile = !pdf && mime?.startsWith("image/") == true
    val byteLimit = if (imageFile) 16 * 1024 * 1024 else MAX_FILE_SIZE
    var bytes = resolver.openInputStream(uri)?.use { stream ->
        val out = ByteArrayOutputStream()
        val buffer = ByteArray(8192)
        while (true) {
            val size = stream.read(buffer)
            if (size < 0) break
            if (out.size() + size > byteLimit) throw IOException(if (imageFile) "Choose an image smaller than 16 MB."
                else "Choose a file smaller than 512 KB.")
            out.write(buffer, 0, size)
        }
        out.toByteArray()
    } ?: throw IOException("Could not read the selected attachment.")
    var image = when (mime) {
        "image/jpeg" -> "jpeg"
        "image/png" -> "png"
        "image/webp" -> "webp"
        "image/gif" -> "gif"
        else -> null
    }
    val imageBudget = minOf(MAX_FILE_SIZE, maxImageBytes)
    if (imageFile && (image == null || bytes.size > imageBudget)) {
        bytes = compactImage(bytes, imageBudget)
        image = "jpeg"
    }
    val fields = if (pdf) {
        if (!bytes.decodeToString(endIndex = minOf(bytes.size, 1024)).contains("%PDF-")) {
            throw IOException("This file does not have a PDF header.")
        }
        mapOf("kind" to JsonPrimitive("pdf"), "data" to JsonPrimitive(Base64.encodeToString(bytes, Base64.NO_WRAP)))
    } else if (image != null) mapOf(
        "kind" to JsonPrimitive("image"), "media_type" to JsonPrimitive(image),
        "data" to JsonPrimitive(Base64.encodeToString(bytes, Base64.NO_WRAP)),
    ) else {
        val text = runCatching { bytes.decodeToString(throwOnInvalidSequence = true) }.getOrNull()
        if (text == null || text.any { it.isISOControl() && it !in "\t\n\r" }) {
            throw IOException("Choose a text file, PDF, or JPEG, PNG, GIF or WebP image.")
        }
        mapOf("kind" to JsonPrimitive("file"), "text" to JsonPrimitive(text))
    }
    return ChatAttachment(name, JsonObject(fields + ("path" to JsonPrimitive(name))))
}

private fun compactImage(bytes: ByteArray, budget: Int): ByteArray {
    val size = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeByteArray(bytes, 0, bytes.size, size)
    if (size.outWidth <= 0 || size.outHeight <= 0) throw IOException("Could not read the selected image.")
    var sample = 1
    val maxEdge = if (budget < 180 * 1024) 960 else 1600
    while (maxOf(size.outWidth, size.outHeight) / sample > maxEdge) sample *= 2
    val bitmap = BitmapFactory.decodeByteArray(bytes, 0, bytes.size,
        BitmapFactory.Options().apply { inSampleSize = sample }) ?: throw IOException("Could not read the selected image.")
    try {
        for (quality in listOf(88, 72, 54, 36)) {
            val out = ByteArrayOutputStream()
            if (bitmap.compress(Bitmap.CompressFormat.JPEG, quality, out) && out.size() <= budget) return out.toByteArray()
        }
        throw IOException("Choose a smaller image.")
    } finally { bitmap.recycle() }
}
