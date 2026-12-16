package dev.felixb.hey

import android.graphics.BitmapFactory
import android.util.Base64
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.horizontalScroll
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.FilledTonalIconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.PopupProperties
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

@Composable
internal fun AttachmentSourceMenu(expanded: Boolean, dismiss: () -> Unit, camera: () -> Unit, photos: () -> Unit, files: () -> Unit) {
    // A focusable popup takes focus from the composer and dismisses its IME.
    DropdownMenu(expanded, dismiss, modifier = Modifier.width(224.dp), shape = MaterialTheme.shapes.extraLarge,
        properties = PopupProperties(focusable = false, dismissOnClickOutside = true)) {
        DropdownMenuItem(text = { Text("Camera") }, leadingIcon = { ChatIcon(ChatGlyph.Camera) }, onClick = camera)
        DropdownMenuItem(text = { Text("Photos") }, leadingIcon = { ChatIcon(ChatGlyph.Photos) }, onClick = photos)
        DropdownMenuItem(text = { Text("Files") }, leadingIcon = { ChatIcon(ChatGlyph.Files) }, onClick = files)
    }
}

@Composable
internal fun AttachmentPreviews(attachments: List<ChatAttachment>, enabled: Boolean, remove: (Int) -> Unit) {
    Row(Modifier.horizontalScroll(rememberScrollState()).padding(start = 4.dp, end = 4.dp, top = 4.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
        attachments.forEachIndexed { index, item ->
            if (item.payload.text("kind") == "image") PhotoPreview(item, enabled) { remove(index) }
            else Surface(shape = MaterialTheme.shapes.large, color = MaterialTheme.colorScheme.surfaceContainerHighest) {
                Box(Modifier.size(104.dp)) {
                    Column(Modifier.matchParentSize().padding(10.dp), verticalArrangement = Arrangement.SpaceBetween) {
                        ChatIcon(ChatGlyph.Files)
                        Text(item.name, maxLines = 2, overflow = TextOverflow.Ellipsis,
                            style = MaterialTheme.typography.bodySmall)
                    }
                    FilledTonalIconButton(enabled = enabled, onClick = { remove(index) }, modifier = Modifier.align(Alignment.TopEnd)) {
                        ChatIcon(ChatGlyph.Close, "Remove ${item.name}")
                    }
                }
            }
        }
    }
}

@Composable
private fun PhotoPreview(item: ChatAttachment, enabled: Boolean, remove: () -> Unit) {
    val thumbnail by produceState<ImageBitmap?>(null, item) {
        value = null
        value = withContext(Dispatchers.Default) {
            val data = item.payload.text("data") ?: return@withContext null
            val bytes = Base64.decode(data, Base64.NO_WRAP)
            val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
            var sample = 1
            while (maxOf(bounds.outWidth, bounds.outHeight) / sample > 512) sample *= 2
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size,
                BitmapFactory.Options().apply { inSampleSize = sample })?.asImageBitmap()
        }
    }
    Box(Modifier.size(104.dp), contentAlignment = Alignment.Center) {
        val image = thumbnail
        if (image != null) Image(image, item.name, Modifier.matchParentSize().clip(MaterialTheme.shapes.large),
            contentScale = ContentScale.Crop)
        else Surface(Modifier.matchParentSize(), shape = MaterialTheme.shapes.large,
            color = MaterialTheme.colorScheme.surfaceContainerHighest) {
            Box(contentAlignment = Alignment.Center) { ChatIcon(ChatGlyph.Photos, item.name) }
        }
        FilledTonalIconButton(onClick = remove, enabled = enabled, modifier = Modifier.align(Alignment.TopEnd)) {
            ChatIcon(ChatGlyph.Close, "Remove ${item.name}")
        }
    }
}
