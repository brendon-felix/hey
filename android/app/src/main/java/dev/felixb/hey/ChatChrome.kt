package dev.felixb.hey

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.size
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.scale
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp

internal enum class ChatGlyph { Conversations, NewChat, Close, Settings, Search, Add, Camera, Photos, Files, Send, Stop, Run, Latest, Attention, Unread, More, Rename, Pin, Archive, Delete }

@Composable
internal fun ChatIcon(glyph: ChatGlyph, label: String? = null, tint: Color = LocalContentColor.current) {
    Canvas(Modifier.size(24.dp).semantics { if (label != null) contentDescription = label }) {
        val factor = size.width / 24f
        scale(factor, factor, pivot = Offset.Zero) {
            fun line(x: Int, y: Int, x2: Int, y2: Int) = drawLine(tint, Offset(x.toFloat(), y.toFloat()),
                Offset(x2.toFloat(), y2.toFloat()), strokeWidth = 2f, cap = StrokeCap.Round)
            when (glyph) {
                ChatGlyph.Conversations -> { line(4, 8, 20, 8); line(4, 15, 15, 15) }
                ChatGlyph.NewChat -> {
                    line(18, 12, 18, 19); line(18, 19, 5, 19); line(5, 19, 5, 6); line(5, 6, 12, 6)
                    line(10, 14, 20, 4); line(10, 14, 13, 14); line(10, 14, 10, 11)
                }
                ChatGlyph.Close -> { line(6, 6, 18, 18); line(6, 18, 18, 6) }
                ChatGlyph.Search -> {
                    drawCircle(tint, 5.5f, Offset(10f, 10f), style = androidx.compose.ui.graphics.drawscope.Stroke(2f))
                    line(14, 14, 20, 20)
                }
                ChatGlyph.Settings -> {
                    line(5, 6, 19, 6); line(5, 12, 19, 12); line(5, 18, 19, 18)
                    line(9, 4, 9, 8); line(15, 10, 15, 14); line(10, 16, 10, 20)
                }
                ChatGlyph.Add -> { line(5, 12, 19, 12); line(12, 5, 12, 19) }
                ChatGlyph.Camera -> {
                    drawRoundRect(tint, Offset(3f, 7f), Size(18f, 13f), CornerRadius(2f),
                        style = androidx.compose.ui.graphics.drawscope.Stroke(2f))
                    line(8, 7, 10, 4); line(10, 4, 14, 4); line(14, 4, 16, 7)
                    drawCircle(tint, 3f, Offset(12f, 13.5f), style = androidx.compose.ui.graphics.drawscope.Stroke(2f))
                }
                ChatGlyph.Photos -> {
                    drawRoundRect(tint, Offset(3f, 4f), Size(18f, 16f), CornerRadius(2f),
                        style = androidx.compose.ui.graphics.drawscope.Stroke(2f))
                    drawCircle(tint, 1.4f, Offset(9f, 9f))
                    line(4, 17, 9, 13); line(9, 13, 12, 16); line(12, 16, 16, 11); line(16, 11, 20, 15)
                }
                ChatGlyph.Files -> {
                    line(3, 5, 9, 5); line(9, 5, 12, 8); line(12, 8, 21, 8)
                    line(21, 8, 21, 19); line(21, 19, 3, 19); line(3, 19, 3, 5)
                }
                ChatGlyph.Send -> { line(12, 19, 12, 5); line(6, 11, 12, 5); line(18, 11, 12, 5) }
                ChatGlyph.Stop -> drawRoundRect(tint, Offset(6f, 6f), Size(12f, 12f), CornerRadius(2f))
                ChatGlyph.Run -> { line(6, 7, 11, 12); line(11, 12, 6, 17); line(13, 17, 19, 17) }
                ChatGlyph.Latest -> { line(12, 5, 12, 19); line(6, 13, 12, 19); line(18, 13, 12, 19) }
                ChatGlyph.Attention -> {
                    drawCircle(tint, 8f, Offset(12f, 12f), style = androidx.compose.ui.graphics.drawscope.Stroke(2f))
                    line(12, 8, 12, 12)
                    drawCircle(tint, 1f, Offset(12f, 15.5f))
                }
                ChatGlyph.More -> for (y in listOf(5f, 12f, 19f)) drawCircle(tint, 1.8f, Offset(12f, y))
                ChatGlyph.Rename -> { line(5, 19, 6, 14); line(6, 14, 16, 4); line(16, 4, 20, 8); line(20, 8, 10, 18); line(10, 18, 5, 19) }
                ChatGlyph.Pin -> { line(5, 19, 11, 13); line(7, 9, 15, 17); line(7, 9, 12, 8); line(12, 8, 16, 4); line(16, 4, 20, 8); line(20, 8, 16, 12); line(16, 12, 15, 17) }
                ChatGlyph.Archive -> {
                    drawRoundRect(tint, Offset(4f, 5f), Size(16f, 15f), CornerRadius(2f),
                        style = androidx.compose.ui.graphics.drawscope.Stroke(2f))
                    line(4, 9, 20, 9); line(10, 13, 14, 13)
                }
                ChatGlyph.Delete -> { line(4, 7, 20, 7); line(9, 4, 15, 4); line(6, 7, 7, 20); line(7, 20, 17, 20); line(17, 20, 18, 7); line(10, 10, 10, 16); line(14, 10, 14, 16) }
                ChatGlyph.Unread -> drawCircle(tint, 3.5f, Offset(12f, 12f))
            }
        }
    }
}

@Composable
internal fun ThreadStatusIcon(status: String) {
    val colors = MaterialTheme.colorScheme
    Box(Modifier.size(24.dp), contentAlignment = Alignment.Center) {
        when (status) {
            "running" -> CircularProgressIndicator(Modifier.size(14.dp).semantics { contentDescription = "Running" },
                color = colors.primary, strokeWidth = 2.dp)
            "asking" -> ChatIcon(ChatGlyph.Attention, "Waiting for you", colors.tertiary)
            "unseen" -> ChatIcon(ChatGlyph.Unread, "Unread", colors.secondary)
        }
    }
}

internal enum class ComposerAction { Send, Stop, Run }

internal fun composerAction(draft: String, running: Boolean): ComposerAction = when {
    running && draft.isBlank() -> ComposerAction.Stop
    slashInput(draft) != null -> ComposerAction.Run
    else -> ComposerAction.Send
}
