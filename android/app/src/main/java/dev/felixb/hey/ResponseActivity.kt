package dev.felixb.hey

// Keep the wording and tool families aligned with src/render/group.rs.
internal enum class ActivityKind {
    Thought, Command, Read, Search, WebSearch, List, Edit, Fetch,
    Memory, Skill, Project, SubagentBatch, ToolLookup, Mcp, Other;

    fun phrase(count: Int): String {
        fun times(verb: String) = when (count) {
            1 -> verb
            2 -> "$verb twice"
            else -> "$verb $count times"
        }
        fun count(verb: String, singular: String, plural: String) =
            if (count == 1) "$verb a $singular" else "$verb $count $plural"
        return when (this) {
            Thought -> times("thought")
            Command -> count("ran", "command", "commands")
            Read -> count("read", "file", "files")
            Search -> count("ran", "search", "searches")
            WebSearch -> times("searched the web")
            List -> count("listed", "directory", "directories")
            Edit -> count("edited", "file", "files")
            Fetch -> count("fetched", "page", "pages")
            Memory -> times("checked memory")
            Skill -> count("loaded", "skill", "skills")
            Project -> times("checked the project")
            SubagentBatch -> count("ran", "subagent batch", "subagent batches")
            ToolLookup -> times("looked up tools")
            Mcp -> if (count == 1) "invoked an MCP call" else "invoked $count MCP calls"
            Other -> count("used", "tool", "tools")
        }
    }

    companion object {
        fun forTool(name: String): ActivityKind? = when (name) {
            "shell", "bash", "spawn_process", "process_output", "process_list", "process_kill" -> Command
            "read" -> Read
            "search" -> Search
            "web_search" -> WebSearch
            "list" -> List
            "edit", "edit_many", "write", "move", "delete" -> Edit
            "fetch" -> Fetch
            "recall_memory" -> Memory
            "skill" -> Skill
            "project" -> Project
            "tool_search" -> ToolLookup
            "mcp_call", "mcp_resources", "mcp_read_resource" -> Mcp
            "spawn_agents" -> SubagentBatch
            "table", "ask_user", "compact", "todo", "exit_plan" -> null
            else -> if (name.startsWith("mcp__")) Mcp else Other
        }
    }
}

internal data class ResponseActivity(
    val counts: Map<ActivityKind, Int> = emptyMap(),
    val tools: Map<String, Int> = emptyMap(),
    val thinkingSeconds: Double = 0.0,
    val calls: List<ReplySection.Call> = emptyList(),
) {
    val summary: String get() = counts.entries.joinToString(", ") { (kind, count) -> kind.phrase(count) }
        .replaceFirstChar { it.uppercase() }

    fun thought(seconds: Double = 0.0) = increment(ActivityKind.Thought).copy(thinkingSeconds = thinkingSeconds + seconds)

    fun tool(call: ReplySection.Call): ResponseActivity {
        val name = call.name
        val kind = ActivityKind.forTool(name) ?: return this
        return increment(kind).copy(tools = tools + (name to (tools.getOrDefault(name, 0) + 1)), calls = calls + call)
    }

    fun merge(other: ResponseActivity) = copy(
        counts = counts + other.counts.mapValues { (kind, count) -> counts.getOrDefault(kind, 0) + count },
        tools = tools + other.tools.mapValues { (name, count) -> tools.getOrDefault(name, 0) + count },
        thinkingSeconds = thinkingSeconds + other.thinkingSeconds,
        calls = calls + other.calls,
    )

    private fun increment(kind: ActivityKind) = copy(counts = counts + (kind to (counts.getOrDefault(kind, 0) + 1)))
}
