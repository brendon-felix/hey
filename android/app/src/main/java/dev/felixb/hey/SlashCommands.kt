package dev.felixb.hey

internal enum class SlashCommand(val keyword: String, val hint: String, val description: String) {
    Goal("goal", "condition or clear", "Set or clear a goal, including during a reply"),
    Plan("plan", "on or off", "Toggle plan mode"),
    Stop("stop", "", "Stop the active reply"),
    Compact("compact", "optional focus", "Compact context during a reply"),
    Help("help", "", "List Android commands");
}

internal data class SlashInput(val name: String, val argument: String) {
    val command get() = SlashCommand.entries.firstOrNull { it.keyword == name }
}

internal fun slashInput(text: String): SlashInput? {
    val input = text.trimStart()
    if (!input.startsWith('/') || input.startsWith("//")) return null
    val body = input.drop(1)
    val end = body.indexOfFirst(Char::isWhitespace).let { if (it < 0) body.length else it }
    val name = body.substring(0, end)
    if (name.any { !it.isLetterOrDigit() && it != '-' && it != '_' }) return null
    return SlashInput(name.lowercase(), body.substring(end).trim())
}

internal fun commandSuggestions(text: String): List<SlashCommand> {
    val input = slashInput(text) ?: return emptyList()
    if (text.trimStart().any(Char::isWhitespace)) return emptyList()
    return SlashCommand.entries.filter { it.keyword.startsWith(input.name) }
}
