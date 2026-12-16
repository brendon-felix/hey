package dev.felixb.hey

import android.graphics.BitmapFactory
import android.util.Base64
import androidx.compose.foundation.Image
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.horizontalScroll
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.FilledTonalIconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntRect
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.Popup
import androidx.compose.ui.window.PopupPositionProvider
import androidx.compose.ui.window.PopupProperties
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

@Composable
internal fun AttachmentSourceMenu(expanded: Boolean, dismiss: () -> Unit, camera: () -> Unit, photos: () -> Unit, files: () -> Unit) {
    if (!expanded) return
    val gap = with(LocalDensity.current) { 4.dp.roundToPx() }
    val position = remember(gap) { ComposerMenuPosition(gap) }
    // Keep focus in the editor so opening the menu doesn't move the keyboard or composer.
    Popup(position, onDismissRequest = dismiss, properties = PopupProperties(focusable = false)) {
        Surface(Modifier.width(224.dp), shape = MaterialTheme.shapes.large,
            color = MaterialTheme.colorScheme.surfaceContainerHigh, shadowElevation = 6.dp) {
            Column(Modifier.padding(vertical = 4.dp)) {
                DropdownMenuItem(text = { Text("Camera") }, leadingIcon = { ChatIcon(ChatGlyph.Camera) }, onClick = camera)
                DropdownMenuItem(text = { Text("Photos") }, leadingIcon = { ChatIcon(ChatGlyph.Photos) }, onClick = photos)
                DropdownMenuItem(text = { Text("Files") }, leadingIcon = { ChatIcon(ChatGlyph.Files) }, onClick = files)
            }
        }
    }
}

internal class ComposerMenuPosition(private val gap: Int) : PopupPositionProvider {
    override fun calculatePosition(anchorBounds: IntRect, windowSize: IntSize, layoutDirection: LayoutDirection,
        popupContentSize: IntSize): IntOffset {
        val start = if (layoutDirection == LayoutDirection.Ltr) anchorBounds.left
            else anchorBounds.right - popupContentSize.width
        return IntOffset(start.coerceIn(0, (windowSize.width - popupContentSize.width).coerceAtLeast(0)),
            (anchorBounds.top - popupContentSize.height - gap).coerceAtLeast(0))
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
    val thumbnail by attachmentBitmap(item.payload.text("data"), 512)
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

@Composable
private fun attachmentBitmap(data: String?, maxEdge: Int) = produceState<ImageBitmap?>(null, data, maxEdge) {
    value = null
    value = withContext(Dispatchers.Default) {
        if (data.isNullOrEmpty() || data.length > 16 * 1024 * 1024) return@withContext null
        val bytes = try { Base64.decode(data, Base64.DEFAULT) } catch (_: IllegalArgumentException) { return@withContext null }
        val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
        if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return@withContext null
        var sample = 1
        while (maxOf(bounds.outWidth, bounds.outHeight) / sample > maxEdge) sample *= 2
        BitmapFactory.decodeByteArray(bytes, 0, bytes.size,
            BitmapFactory.Options().apply { inSampleSize = sample })?.asImageBitmap()
    }
}

@Composable
internal fun SentAttachments(attachments: List<SentAttachment>, modifier: Modifier) {
    val colors = MaterialTheme.colorScheme
    val photos = attachments.filterIsInstance<SentAttachment.Photo>()
    Column(modifier, horizontalAlignment = Alignment.End, verticalArrangement = Arrangement.spacedBy(4.dp)) {
        photos.chunked(2).forEach { group ->
            if (group.size == 1) SentPhoto(group.single(), Modifier.fillMaxWidth(if (photos.size == 1) 1f else .49f))
            else Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                group.forEach { photo -> SentPhoto(photo, Modifier.weight(1f)) }
            }
        }
        attachments.filterIsInstance<SentAttachment.File>().forEach { file ->
            Surface(Modifier.widthIn(max = 280.dp), shape = MaterialTheme.shapes.large,
                color = colors.surfaceContainerHigh) {
                Row(Modifier.heightIn(min = 60.dp).padding(horizontal = 12.dp, vertical = 8.dp),
                    verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                    ChatIcon(ChatGlyph.Files)
                    Column {
                        Text(file.name, maxLines = 2, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.titleSmall)
                        Text("File", style = MaterialTheme.typography.labelSmall, color = colors.onSurfaceVariant)
                    }
                }
            }
        }
    }
}

@Composable
private fun SentPhoto(photo: SentAttachment.Photo, modifier: Modifier) {
    val preview by attachmentBitmap(photo.base64, 900)
    var expanded by remember(photo) { mutableStateOf(false) }
    val bitmap = preview
    Surface(modifier.aspectRatio(1f), shape = MaterialTheme.shapes.large,
        color = MaterialTheme.colorScheme.surfaceContainerHigh) {
        if (bitmap != null) Image(bitmap, "Attached photo", Modifier.clickable(onClickLabel = "View photo") { expanded = true },
            contentScale = ContentScale.Crop)
        else Box(contentAlignment = Alignment.Center) { ChatIcon(ChatGlyph.Photos, "Attached photo") }
    }
    if (expanded) Dialog(onDismissRequest = { expanded = false }, properties = DialogProperties(usePlatformDefaultWidth = false)) {
        val full by attachmentBitmap(photo.base64, 2000)
        Surface(Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.scrim) {
            Box(Modifier.padding(12.dp)) {
                (full ?: bitmap)?.let {
                    Image(it, "Attached photo", Modifier.fillMaxSize(), contentScale = ContentScale.Fit)
                }
                FilledTonalIconButton(onClick = { expanded = false }, modifier = Modifier.align(Alignment.TopEnd)) {
                    ChatIcon(ChatGlyph.Close, "Close photo")
                }
            }
        }
    }
}
