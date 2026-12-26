package dev.felixb.hey

import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject

internal sealed interface ReplySection {
    data class Text(val text: String, val complete: Boolean = false) : ReplySection
    data class Activity(val details: ResponseActivity) : ReplySection
    data class Notice(val text: String) : ReplySection
    data class Compaction(val summary: String) : ReplySection
    data class User(val text: String) : ReplySection
    data class Call(
        val name: String,
        val id: String?,
        val label: String?,
        val machine: String?,
        val changes: String?,
        val result: String? = null,
        val streamed: String = "",
        val failed: Boolean = false,
        val workingDirectory: String? = null,
    ) : ReplySection {
        val standalone: Boolean get() = failed || name in visibleTools
        val isCommand: Boolean get() = name == "shell" || name == "bash"
        val isFileChange: Boolean get() = name in fileTools
        val output: String get() = result ?: streamed
        val terminalOutput: String get() = if (result == null) streamed else shellStatus.replace(result, "")
        val outcome: String? get() {
            val text = result ?: return null
            val status = if (isCommand) shellStatus.find(text) else null
            return when {
                status?.groups?.get(1) != null -> "Exit ${status.groupValues[1]}"
                status != null -> status.value.trim().removeSurrounding("[", "]").replaceFirstChar { it.uppercase() }
                failed -> text.lineSequence().firstOrNull(String::isNotBlank)?.take(100) ?: "Failed"
                name in fileTools -> text.lineSequence().firstOrNull(String::isNotBlank)?.take(100) ?: "Done"
                else -> "Done"
            }
        }

        fun finish(result: JsonObject): Call {
            // Later text blocks can be hook or steering context, not tool output.
            val text = result["content"].array().firstNotNullOfOrNull { v ->
                v.obj()?.takeIf { it.text("type") == "text" }?.text("text")
            }?.takeUnless { it.startsWith(steeringPrefix) && it.endsWith(steeringSuffix) }.orEmpty()
            val status = if (isCommand) shellStatus.find(text) else null
            val failedExit = status != null && status.groups[1]?.value != "0"
            return copy(result = preview(text.ifBlank { streamed }), streamed = "",
                failed = result.flag("is_error") || failedExit)
        }

        companion object {
            private val fileTools = setOf("edit", "edit_many", "write", "move", "delete")
            private val visibleTools = fileTools + setOf("shell", "bash", "todo", "table")
            private val shellStatus = Regex("(?:^|\\n)\\[(?:exit code (-?\\d+)|timed out[^\\r\\n]*|stopped[^\\r\\n]*)]\\s*$")

            fun read(name: String, id: String?, args: JsonObject?, machine: String? = null): Call {
                val label = when (name) {
                    "shell", "bash" -> args?.text("command")
                    "move" -> listOfNotNull(args?.text("from"), args?.text("to")).joinToString(" → ")
                    else -> args?.activityLabel(name)
                }?.takeIf(String::isNotBlank)?.let { shortPreview(it, if (name in visibleTools) 2400 else 600) }
                val changes = when (name) {
                    "write" -> args?.text("content")?.takeIf(String::isNotEmpty)
                        ?.removeSuffix("\n")?.removeSuffix("\r")?.lineSequence()?.take(41)?.toList()?.let { lines ->
                        lines.take(40).joinToString("\n") { "+ $it" } + if (lines.size > 40) "\n…" else ""
                    }
                    "edit" -> args?.let(::editPreview)
                    "edit_many" -> args?.get("files").array().mapNotNull { it.obj() }.mapNotNull { file ->
                        editPreview(file)?.takeIf(String::isNotBlank)?.let { "${file.text("path")}\n$it" }
                    }.joinToString("\n\n")
                    else -> null
                }?.takeIf(String::isNotBlank)?.let { shortPreview(it, 4800, "\n…") }
                return Call(name, id, label, machine, changes, workingDirectory =
                    args?.text("cwd")?.takeIf(String::isNotBlank)?.let { shortPreview(it, 600) })
            }
        }
    }
}

internal fun actionSummary(calls: List<ReplySection.Call>, complete: Boolean): String {
    val commands = calls.count { it.isCommand }
    val edits = calls.count { it.isFileChange }
    val failures = calls.count { it.failed }
    return buildList {
        fun count(n: Int, singular: String, plural: String) {
            if (n > 0) add("$n ${if (n == 1) singular else plural}")
        }
        count(commands, "command", "commands")
        count(edits, "file change", "file changes")
        count(calls.size - commands - edits, "other action", "other actions")
        if (failures > 0) add("$failures failed")
        if (!complete && calls.any { it.result == null }) add("in progress")
    }.joinToString(" - ")
}

private fun editPreview(args: JsonObject): String? {
    val replacements = args["edits"].array()
    if (replacements.isEmpty()) return diffPreview(args.text("old_text"), args.text("new_text"))
    return (replacements.take(6).mapNotNull { edit ->
        edit.obj()?.let { diffPreview(it.text("old_text"), it.text("new_text")) }
    } + listOfNotNull("…".takeIf { replacements.size > 6 })).joinToString("\n\n")
}

private fun diffPreview(old: String?, new: String?): String? {
    if (old == null || new == null || old == new) return null
    val before = old.lines()
    val after = new.lines()
    val prefix = before.zip(after).takeWhile { (a, b) -> a == b }.size
    var suffix = 0
    while (suffix < minOf(before.size, after.size) - prefix &&
        before[before.lastIndex - suffix] == after[after.lastIndex - suffix]) suffix++
    val removed = before.subList(prefix, before.size - suffix)
    val added = after.subList(prefix, after.size - suffix)
    return (removed.take(6).map { "− $it" } + added.take(6).map { "+ $it" } +
        listOfNotNull("…".takeIf { removed.size > 6 || added.size > 6 })).joinToString("\n")
}

private fun preview(text: String): String = if (text.length <= 2800) text else text.take(2200) + "\n…\n" + text.takeLast(597)

private fun shortPreview(text: String, limit: Int, marker: String = "…"): String =
    if (text.length <= limit) text else text.take(limit - marker.length) + marker

private fun JsonObject.activityLabel(name: String): String? = when (name) {
    "skill" -> text("name") ?: "List available skills"
    "web_search", "recall_memory", "tool_search" -> text("query")
    "fetch" -> text("url")
    "search" -> listOfNotNull(text("pattern"), text("path"), text("glob")).joinToString(" · ")
    "project" -> listOfNotNull(text("action"), text("project")).joinToString(" · ")
    "spawn_agents" -> get("agents").array().take(12).mapIndexed { index, agent ->
        val task = agent.obj()
        task?.text("label") ?: task?.text("agent") ?: "Agent ${index + 1}"
    }.joinToString("\n")
    "mcp_call" -> listOfNotNull(text("server"), text("tool")).joinToString(": ")
    "list" -> text("path") ?: "Current directory"
    "edit_many" -> get("files").array().mapNotNull { it.obj()?.text("path") }.joinToString(", ")
    else -> text("path")
}

internal fun List<ReplySection>.appendText(piece: String): List<ReplySection> {
    val previous = lastOrNull() as? ReplySection.Text
    return if (previous != null && !previous.complete) dropLast(1) + previous.copy(text = previous.text + piece)
    else this + ReplySection.Text(piece)
}

internal fun List<ReplySection>.closeText(): List<ReplySection> {
    val previous = lastOrNull() as? ReplySection.Text ?: return this
    return dropLast(1) + previous.copy(complete = true)
}

internal fun List<ReplySection>.finishCall(result: JsonObject): List<ReplySection> {
    val id = result["call"].callKey()
    val name = result.text("name") ?: "Tool"
    val at = indexOfLast { it is ReplySection.Call && it.result == null &&
        (if (id != null && it.id != null) id == it.id else it.name == name) }
    if (at == -1) return this + ReplySection.Call.read(name, id, null).finish(result)
    return toMutableList().apply { set(at, (get(at) as ReplySection.Call).finish(result)) }
}

internal fun List<ReplySection>.appendCommandOutput(text: String): List<ReplySection> {
    // Output events do not carry a call ID; do not guess if calls overlap.
    val target = indices.filter { (get(it) as? ReplySection.Call)?.let { call -> call.isCommand && call.result == null } == true }
        .singleOrNull() ?: return this
    val call = get(target) as ReplySection.Call
    return toMutableList().apply { set(target, call.copy(streamed = (call.streamed + text).takeLast(2800))) }
}

/** Only consecutive hidden steps fold together. Text, visible calls and notices break the group. */
internal fun List<ReplySection>.displaySections(): List<ReplySection> = buildList {
    var group = ResponseActivity()
    fun flush() {
        if (group.counts.isNotEmpty()) add(ReplySection.Activity(group))
        group = ResponseActivity()
    }
    for (part in this@displaySections) {
        when {
            part is ReplySection.Activity -> group = group.merge(part.details)
            part is ReplySection.Call && !part.standalone -> group = group.tool(part)
            part is ReplySection.Text && part.text.isBlank() -> Unit
            else -> {
                flush()
                add(part)
            }
        }
    }
    flush()
}

internal fun List<ReplySection>.replyText() = filterIsInstance<ReplySection.Text>()
    .map { it.text.trimEnd() }.filter(String::isNotBlank).joinToString("\n\n")

internal fun JsonElement?.callKey(): String? = if (this == JsonNull) null else text() ?: this?.toString()

private const val steeringPrefix = "<user_message>\nThe user sent this while you were working. Take it into account as you go on:\n\n"
private const val steeringSuffix = "\n</user_message>"

internal fun JsonObject.steeringMessages(): List<ReplySection.User> {
    return this["content"].array().mapNotNull { item ->
        val text = item.obj()?.text("text") ?: return@mapNotNull null
        if (text.startsWith(steeringPrefix) && text.endsWith(steeringSuffix)) {
            ReplySection.User(text.removePrefix(steeringPrefix).removeSuffix(steeringSuffix))
        } else null
    }
}

internal fun String?.argumentsObject(): JsonObject? = this?.let { runCatching { parseLine(it).obj() }.getOrNull() }
