@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package dev.felixb.hey

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.ProvideTextStyle
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.SheetValue
import androidx.compose.material3.rememberBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.unit.dp
import com.mikepenz.markdown.m3.Markdown
import com.mikepenz.markdown.m3.markdownTypography
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

@Composable
internal fun ThreadStatusBadge(status: String) {
    val colors = MaterialTheme.colorScheme
    val (label, background, foreground) = when (status) {
        "running" -> Triple("Running", colors.primary, colors.onPrimary)
        "asking" -> Triple("Waiting for you", colors.tertiaryContainer, colors.onTertiaryContainer)
        "unseen" -> Triple("Unread", colors.secondaryContainer, colors.onSecondaryContainer)
        else -> return
    }
    Surface(color = background, contentColor = foreground, shape = MaterialTheme.shapes.small) {
        Row(Modifier.padding(horizontal = 8.dp, vertical = 4.dp), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            if (status == "running") CircularProgressIndicator(Modifier.size(12.dp), color = foreground, strokeWidth = 2.dp)
            Text(label, style = MaterialTheme.typography.labelMedium,
                fontWeight = if (status == "running") FontWeight.Bold else FontWeight.Medium)
        }
    }
}

@Composable
internal fun ResponseMarkdown(body: String) {
    val type = MaterialTheme.typography
    SelectionContainer {
        Markdown(body, typography = markdownTypography(
            h1 = type.headlineSmall,
            h2 = type.titleLarge,
            h3 = type.titleMedium,
        ), loading = { Text(body, style = type.bodyLarge) })
    }
}

@Composable
internal fun ActivitySummary(activity: ResponseActivity, modifier: Modifier = Modifier) {
    if (activity.counts.isEmpty()) return
    var expanded by rememberSaveable { mutableStateOf(false) }
    Surface(
        onClick = { expanded = !expanded },
        modifier = modifier.fillMaxWidth().semantics {
            role = Role.Button
            stateDescription = if (expanded) "Expanded" else "Collapsed"
        },
        shape = MaterialTheme.shapes.medium,
        color = MaterialTheme.colorScheme.surfaceContainerLow,
    ) {
        Column(Modifier.padding(horizontal = 12.dp, vertical = 8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Text("Response activity", style = MaterialTheme.typography.labelMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant)
                    Text(activity.summary, style = MaterialTheme.typography.bodyMedium)
                }
                Text(if (expanded) "Hide" else "Details", style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.primary)
            }
            if (expanded) {
                val seconds = activity.thinkingSeconds
                if (ActivityKind.Thought in activity.counts) {
                    Text(when {
                        seconds >= 1 -> "Thinking · ${seconds.toLong()}s"
                        seconds > 0 -> "Thinking · <1s"
                        else -> "Thinking"
                    }, style = MaterialTheme.typography.bodySmall)
                }
                activity.tools.forEach { (name, count) ->
                    Text(if (count > 1) "$name ×$count" else name, style = MaterialTheme.typography.bodySmall)
                }
            }
        }
    }
}

@Composable
internal fun PendingMessage(title: String, text: String, editEnabled: Boolean, edit: () -> Unit, remove: (() -> Unit)? = null) {
    var expanded by rememberSaveable(text) { mutableStateOf(false) }
    Surface(color = MaterialTheme.colorScheme.surfaceContainer, shape = MaterialTheme.shapes.medium) {
        Column(Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 6.dp)) {
            Text(title, style = MaterialTheme.typography.labelLarge)
            Text(text, style = MaterialTheme.typography.bodySmall, maxLines = if (expanded) Int.MAX_VALUE else 2,
                overflow = TextOverflow.Ellipsis)
            FlowRow(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                TextButton(onClick = edit, enabled = editEnabled) { Text("Edit") }
                TextButton(onClick = { expanded = !expanded }) { Text(if (expanded) "Collapse" else "Read") }
                if (remove != null) TextButton(onClick = remove) { Text("Remove") }
            }
        }
    }
}

@Composable
internal fun ReplyTimeline(parts: List<ReplySection>, complete: Boolean) {
    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        var index = 0
        while (index < parts.size) {
            val part = parts[index]
            if (part is ReplySection.Call) {
                var end = index + 1
                while (end < parts.size && parts[end] is ReplySection.Call) end++
                ToolGroup(parts.subList(index, end).filterIsInstance<ReplySection.Call>(), complete)
                index = end
                continue
            }
            when (part) {
                is ReplySection.Activity -> ActivitySummary(part.details)
                is ReplySection.Text -> {
                    if (complete || part.complete) ResponseMarkdown(part.text)
                    else SelectionContainer { Text(part.text, style = MaterialTheme.typography.bodyLarge) }
                }
                is ReplySection.User -> MessageRow(Message("user", part.text))
                is ReplySection.Notice -> Text(part.text, style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant)
                is ReplySection.Call -> Unit // Consecutive calls are drawn above as one group.
            }
            index++
        }
    }
}

@Composable
private fun ToolGroup(calls: List<ReplySection.Call>, complete: Boolean) {
    var reviewing by rememberSaveable { mutableStateOf(false) }
    val colors = MaterialTheme.colorScheme
    val commands = calls.count { it.isCommand }
    val edits = calls.count { it.isFileChange }
    val failures = calls.count { it.failed }
    val pending = !complete && calls.any { it.result == null }
    fun count(n: Int, singular: String, plural: String) = "$n ${if (n == 1) singular else plural}"
    val title = listOfNotNull(
        commands.takeIf { it > 0 }?.let { count(it, "command", "commands") },
        edits.takeIf { it > 0 }?.let { count(it, "file change", "file changes") },
        (calls.size - commands - edits).takeIf { it > 0 }?.let { count(it, "other action", "other actions") },
    ).joinToString(" · ")
    Surface(onClick = { reviewing = true }, color = if (failures > 0) colors.errorContainer else colors.surfaceContainerLow,
        shape = MaterialTheme.shapes.medium, modifier = Modifier.fillMaxWidth().semantics { role = Role.Button }) {
        Row(Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f)) {
                Text(title, style = MaterialTheme.typography.labelLarge)
                if (failures > 0) Text(count(failures, "action failed", "actions failed"), style = MaterialTheme.typography.bodySmall)
                else if (pending) Text("In progress", style = MaterialTheme.typography.bodySmall)
            }
            Text("Review", style = MaterialTheme.typography.labelMedium,
                color = if (failures > 0) colors.onErrorContainer else colors.primary)
        }
    }
    if (reviewing) {
        val sheet = rememberBottomSheetState(initialValue = SheetValue.Hidden,
            enabledValues = setOf(SheetValue.Hidden, SheetValue.Expanded))
        ModalBottomSheet(onDismissRequest = { reviewing = false }, sheetState = sheet) {
            Column(Modifier.fillMaxWidth().fillMaxHeight(.85f).verticalScroll(rememberScrollState()).padding(20.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Text("Review actions", Modifier.semantics { heading() }, style = MaterialTheme.typography.headlineSmall)
                calls.forEachIndexed { index, call ->
                    if (index > 0) HorizontalDivider()
                    Text(when {
                        call.isCommand -> "Command"
                        call.isFileChange -> when (call.name) {
                            "write" -> "File written"
                            "move" -> "Move file"
                            "delete" -> "Delete file"
                            else -> "File edit"
                        }
                        else -> call.name
                    }, style = MaterialTheme.typography.titleSmall)
                    val status = call.outcome ?: if (complete) "No result" else "In progress"
                    Text(listOfNotNull(status, call.machine).joinToString(" · "),
                        style = MaterialTheme.typography.labelMedium,
                        color = if (call.failed) colors.error else colors.onSurfaceVariant)
                    SelectionContainer {
                        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                            listOfNotNull(call.label, call.changes, call.output.takeIf(String::isNotBlank)).forEach { text ->
                                Text(text, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall)
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
internal fun ServerDetails(address: String, model: HeyModel, dismiss: () -> Unit, forget: () -> Unit) {
    val default by produceState("Checking…", address, model) {
        val configured = model.defaultModel()
        value = when {
            configured == null -> "Unavailable right now"
            configured.startsWith("copilot/") -> "GitHub Copilot · ${configured.substringAfter('/')}"
            else -> configured
        }
    }
    AlertDialog(
        onDismissRequest = dismiss,
        title = { Text("Server connection") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Column {
                    Text("Default model", style = MaterialTheme.typography.labelLarge)
                    Text(default, style = MaterialTheme.typography.bodyLarge)
                }
                Column {
                    Text("Network address", style = MaterialTheme.typography.labelLarge)
                    SelectionContainer { Text(address, style = MaterialTheme.typography.bodyMedium) }
                }
            }
        },
        confirmButton = { TextButton(onClick = dismiss) { Text("Done") } },
        dismissButton = { TextButton(onClick = forget) { Text("Forget server") } },
    )
}

@Composable
internal fun ModeDialog(planning: Boolean, dismiss: () -> Unit, change: () -> Unit) {
    AlertDialog(
        onDismissRequest = dismiss,
        title = { Text(if (planning) "Leave plan mode?" else "Enter plan mode?") },
        text = { Text(if (planning) "Turn off plan mode without approving a plan. The next reply is no longer restricted to planning."
            else "hey can investigate and propose a plan. Approve the plan before hey starts carrying it out.") },
        confirmButton = { Button(onClick = change) { Text(if (planning) "Turn off plan mode" else "Enter plan mode") } },
        dismissButton = { TextButton(onClick = dismiss) { Text("Cancel") } },
    )
}

@Composable
internal fun PlanReview(approval: Approval, dismiss: () -> Unit, submit: (JsonElement) -> Unit) {
    val plan = approval.ask.text("plan").orEmpty()
    var editing by rememberSaveable(approval.id) { mutableStateOf(false) }
    var feedback by rememberSaveable(approval.id) { mutableStateOf("") }
    val sheet = rememberBottomSheetState(initialValue = SheetValue.Hidden,
        enabledValues = setOf(SheetValue.Hidden, SheetValue.Expanded))
    ModalBottomSheet(onDismissRequest = dismiss, sheetState = sheet) {
        Column(Modifier.fillMaxWidth().fillMaxHeight(.91f).padding(start = 24.dp, end = 24.dp, bottom = 16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Text("PLAN MODE", color = MaterialTheme.colorScheme.primary, style = MaterialTheme.typography.labelLarge)
            Text("Review the plan", Modifier.semantics { heading() }, style = MaterialTheme.typography.headlineSmall)
            Text("Approving lets hey leave plan mode and carry out this proposal.",
                color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodyMedium)
            Surface(Modifier.weight(1f).fillMaxWidth(), shape = MaterialTheme.shapes.large,
                color = MaterialTheme.colorScheme.surfaceContainerLowest) {
                Column(Modifier.verticalScroll(rememberScrollState()).padding(16.dp)) {
                    if (plan.isBlank()) Text("The server didn’t include a plan to review.") else ResponseMarkdown(plan)
                }
            }
            if (editing) {
                OutlinedTextField(feedback, { feedback = it }, Modifier.fillMaxWidth(),
                    label = { Text("What should change?") }, maxLines = 3)
            }
            ProvideTextStyle(MaterialTheme.typography.labelLarge) {
                FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), modifier = Modifier.fillMaxWidth()) {
                    if (editing) {
                        Button(enabled = feedback.isNotBlank(), onClick = {
                            submit(JsonObject(mapOf("answer" to JsonPrimitive(feedback.trim()))))
                        }) { Text("Send feedback") }
                        TextButton(onClick = { editing = false }) { Text("Back to plan") }
                    } else {
                        Button(enabled = plan.isNotBlank(), onClick = { submit(JsonPrimitive("once")) }) { Text("Approve plan") }
                        FilledTonalButton(onClick = { editing = true }) { Text("Request changes") }
                    }
                }
            }
        }
    }
}
