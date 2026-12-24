package dev.felixb.hey

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.ColorScheme
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp

@Composable
internal fun ActionOutput(call: ReplySection.Call) {
    SelectionContainer {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            when {
                call.isCommand -> TerminalOutput(call)
                call.isFileChange -> {
                    call.label?.let { CodeText(AnnotatedString(it, SpanStyle(color = MaterialTheme.colorScheme.onSurfaceVariant))) }
                    call.changes?.let { FileDiff(it, call.label, call.name == "write") }
                    val output = call.output.let { text ->
                        // The file tool's one-line status already appears above the preview.
                        if (!call.failed && text.substringBefore('\n') == call.outcome) text.substringAfter('\n', "")
                        else text
                    }
                    if (output.isNotBlank()) SourceOutput(call, output)
                }
                else -> {
                    call.label?.let { Text(it, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant) }
                    if (call.output.isNotBlank()) SourceOutput(call, call.output)
                }
            }
        }
    }
}

@Composable
private fun TerminalOutput(call: ReplySection.Call) {
    val colors = MaterialTheme.colorScheme
    val dark = colors.surface.luminance() < 0.3f
    val background = if (dark) colors.surfaceContainerLowest else colors.inverseSurface
    val foreground = if (dark) colors.onSurface else colors.inverseOnSurface
    val accent = if (dark) colors.primary else colors.inversePrimary
    val output = remember(call.result, call.streamed) { stripTerminalEscapes(call.terminalOutput) }
    Surface(shape = MaterialTheme.shapes.medium, color = background, contentColor = foreground) {
        Column(Modifier.fillMaxWidth()) {
            Text(call.workingDirectory ?: "Shell", Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
                style = MaterialTheme.typography.labelMedium)
            HorizontalDivider(color = foreground.copy(alpha = 0.2f))
            call.label?.let { command ->
                val prompt = buildAnnotatedString {
                    pushStyle(SpanStyle(color = accent, fontWeight = FontWeight.Bold))
                    append("$ ")
                    pop()
                    append(command)
                }
                CodeText(prompt, Modifier.padding(12.dp))
            }
            if (output.isNotBlank()) {
                if (call.label != null) HorizontalDivider(color = foreground.copy(alpha = 0.2f))
                CodeText(AnnotatedString(output), Modifier.padding(12.dp))
            } else if (call.result != null) {
                Text("No terminal output", Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
                    style = MaterialTheme.typography.bodySmall)
            }
        }
    }
}

@Composable
private fun SourceOutput(call: ReplySection.Call, output: String) {
    val colors = MaterialTheme.colorScheme
    val lines = remember(call.name, call.label, call.failed, output) { sourceOutputLines(call, output) }
    if (lines == null) {
        CodeText(AnnotatedString(output))
        return
    }
    val code = remember(lines, colors) {
        buildAnnotatedString {
            lines.forEachIndexed { index, line ->
                if (index > 0) append('\n')
                if (line.prefix.isNotEmpty()) {
                    pushStyle(SpanStyle(color = colors.onSurfaceVariant))
                    append(line.prefix)
                    pop()
                }
                appendHighlightedCode(line.code, line.lexer, colors)
            }
        }
    }
    Surface(Modifier.fillMaxWidth(), shape = MaterialTheme.shapes.medium,
        color = colors.surfaceContainerHigh, contentColor = colors.onSurface) {
        CodeText(code, Modifier.padding(12.dp))
    }
}

@Composable
private fun FileDiff(diff: String, path: String?, write: Boolean) {
    val colors = MaterialTheme.colorScheme
    val base = colors.surfaceContainerHigh
    // Material has no semantic success color; choose a green with contrast on either surface.
    val added = if (base.luminance() < 0.3f) Color(0xFFA1E4AB) else Color(0xFF176B36)
    val lines = remember(diff) { diff.lines().map(::parseReviewDiffLine) }
    val lexer = remember(path) { reviewLexer(path) }
    Surface(shape = MaterialTheme.shapes.medium, color = base, contentColor = colors.onSurface) {
        Column(Modifier.fillMaxWidth()) {
            Text(if (write) "Written content preview" else "Diff preview",
                Modifier.padding(horizontal = 12.dp, vertical = 8.dp), style = MaterialTheme.typography.labelMedium)
            HorizontalDivider(color = colors.outlineVariant)
            lines.forEach { line ->
                val changeColor = when (line.mark) {
                    "+" -> added
                    "−" -> colors.error
                    else -> colors.onSurfaceVariant
                }
                val background = if (line.mark.isEmpty()) base else changeColor.copy(alpha = 0.12f).compositeOver(base)
                val code = remember(line, lexer, colors) {
                    buildAnnotatedString { appendHighlightedCode(line.text, lexer, colors) }
                }
                Row(Modifier.fillMaxWidth().background(background).padding(horizontal = 12.dp),
                    horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    CodeText(AnnotatedString(line.mark.ifEmpty { " " }), color = changeColor)
                    CodeText(code, Modifier.weight(1f))
                }
            }
        }
    }
}

@Composable
private fun CodeText(text: AnnotatedString, modifier: Modifier = Modifier, color: Color = Color.Unspecified) {
    Text(text, modifier, style = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace), color = color)
}

private fun AnnotatedString.Builder.appendHighlightedCode(code: String, lexer: Regex?, colors: ColorScheme) {
    val start = length
    append(code)
    lexer?.findAll(code)?.forEach { token ->
        val color = when {
            token.groups[1] != null -> colors.onSurfaceVariant
            token.groups[2] != null -> colors.tertiary
            token.groups[3] != null -> colors.primary
            else -> colors.secondary
        }
        addStyle(SpanStyle(color = color, fontWeight = if (token.groups[3] != null) FontWeight.Bold else null),
            start + token.range.first, start + token.range.last + 1)
    }
}

internal data class ReviewSourceLine(val prefix: String, val code: String, val lexer: Regex? = null)

private val searchHit = Regex("^(.+?):[1-9]\\d*: ")
private val readNote = Regex(
    """^\[(?:empty file|\d+ more lines; read on .*|\d+ (?:line was|lines were) cut at .*|offset \d+ is past the end.*)]$"""
)
private val editNote = Regex("^\\[(?:lines \\d+-\\d+|… \\d+ (?:more )?lines)]$")

internal fun sourceOutputLines(call: ReplySection.Call, output: String): List<ReviewSourceLine>? {
    if (call.failed) return null
    val lines = output.lines()
    return when (call.name) {
        "read", "edit" -> {
            val lexer = reviewLexer(call.label) ?: return null
            // Read footers only occur at the end; a source line that looks like one may occur earlier.
            val footerStart = if (call.name == "read")
                lines.indexOfLast { it.isNotBlank() && !readNote.matches(it) } + 1
            else lines.size
            lines.mapIndexed { index, line ->
                when {
                    line == "…" || (index >= footerStart && readNote.matches(line)) ||
                        (call.name == "edit" && editNote.matches(line)) -> ReviewSourceLine(line, "")
                    else -> ReviewSourceLine("", line, lexer)
                }
            }
        }
        "search" -> {
            val hits = lines.map { line ->
                val hit = searchHit.find(line)
                if (hit == null) ReviewSourceLine("", line)
                else ReviewSourceLine(hit.value, line.substring(hit.value.length), reviewLexer(hit.groupValues[1]))
            }
            hits.takeIf { rows -> rows.any { it.prefix.isNotEmpty() } }
        }
        else -> null
    }
}

internal data class ReviewDiffLine(val mark: String, val text: String)

internal fun parseReviewDiffLine(line: String): ReviewDiffLine = when {
    line.startsWith("+ ") -> ReviewDiffLine("+", line.drop(2))
    line.startsWith("− ") || line.startsWith("- ") -> ReviewDiffLine("−", line.drop(2))
    else -> ReviewDiffLine("", line)
}

private val terminalEscapes = Regex("\\u001B(?:\\[[0-?]*[ -/]*[@-~]|\\][^\\u0007\\u001B]*(?:\\u0007|\\u001B\\\\)|[@-_])")
internal fun stripTerminalEscapes(output: String): String = terminalEscapes.replace(output, "").replace("\r\n", "\n")

// A small line lexer for review previews, not a parser. Unknown file types stay plain text.
private fun codeLexer(comment: String, keywords: String) = Regex(
    """($comment)|("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`[^`]*`)|(\b(?:$keywords)\b)|(\b(?:0x[\da-fA-F]+|\d+(?:\.\d+)?)\b)"""
)

private val cLikeLexer = codeLexer("//.*|/\\*.*?\\*/",
    "as|async|await|break|case|catch|class|const|continue|data|default|do|else|enum|export|extends|false|final|fn|for|fun|if|impl|import|in|interface|let|match|mod|mut|new|null|object|override|package|private|pub|public|return|sealed|self|static|struct|super|suspend|throw|trait|true|try|type|use|val|var|void|when|where|while")
private val scriptLexer = codeLexer("#.*",
    "and|as|assert|async|await|break|case|class|continue|def|del|do|done|elif|else|esac|except|export|False|fi|finally|for|from|function|if|import|in|is|lambda|local|None|not|or|pass|raise|return|then|True|try|while|with|yield")
private val configLexer = codeLexer("#.*", "true|false|null")
private val jsonLexer = codeLexer("(?!)", "true|false|null")

internal fun reviewLexer(path: String?): Regex? {
    val name = path?.substringAfterLast('/')?.substringAfterLast('\\')?.lowercase() ?: return null
    return when (name.substringAfterLast('.')) {
        "rs", "kt", "kts", "java", "js", "jsx", "mjs", "ts", "tsx", "c", "h", "cpp", "hpp", "cs", "go", "swift", "dart" -> cLikeLexer
        "py", "sh", "bash", "zsh", "rb", "nu", "dockerfile" -> scriptLexer
        "yaml", "yml", "toml", "ini" -> configLexer
        "json", "jsonl" -> jsonLexer
        else -> null
    }
}
