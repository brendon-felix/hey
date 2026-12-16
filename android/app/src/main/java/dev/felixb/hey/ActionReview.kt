@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package dev.felixb.hey

import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.SheetValue
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp

@Composable
private fun ActivitySummary(activity: ResponseActivity, viewDetails: () -> Unit) {
    if (activity.counts.isEmpty()) return
    val colors = MaterialTheme.colorScheme
    val style = MaterialTheme.typography.bodySmall
    if (activity.calls.isEmpty()) {
        Text(activity.summary, Modifier.padding(vertical = 2.dp), style = style, color = colors.onSurfaceVariant)
        return
    }
    var menu by remember { mutableStateOf(false) }
    Box {
        Row(Modifier.heightIn(min = 48.dp).combinedClickable(
            role = Role.Button, onClickLabel = "View details", onLongClickLabel = "Show activity menu",
            onClick = viewDetails, onLongClick = { menu = true },
        ), horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(activity.summary, Modifier.weight(1f, fill = false), style = style, color = colors.onSurfaceVariant)
            ActionSheetIcon()
        }
        DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
            DropdownMenuItem(text = { Text("View details") }, onClick = {
                menu = false
                viewDetails()
            })
        }
    }
}

@Composable
internal fun ToolGroup(group: List<ReplySection>, complete: Boolean) {
    val calls = group.filterIsInstance<ReplySection.Call>()
    val activity = group.filterIsInstance<ReplySection.Activity>()
        .fold(ResponseActivity()) { acc, item -> acc.merge(item.details) }
    var reviewTitle by rememberSaveable { mutableStateOf<String?>(null) }
    val colors = MaterialTheme.colorScheme
    if (calls.isEmpty()) {
        ActivitySummary(activity) { reviewTitle = "Activity details" }
    } else Surface(onClick = { reviewTitle = "Review actions" }, color = colors.surfaceContainerLow,
        shape = MaterialTheme.shapes.medium, modifier = Modifier.fillMaxWidth().semantics {
            role = Role.Button
            onClick(label = "Review actions", action = null)
        }) {
        Row(Modifier.heightIn(min = 48.dp).padding(horizontal = 12.dp, vertical = 8.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(actionSummary(calls, complete), Modifier.weight(1f), style = MaterialTheme.typography.labelLarge)
            ActionSheetIcon()
        }
    }
    reviewTitle?.let { title ->
        val ordered = group.flatMap { part ->
            when (part) {
                is ReplySection.Call -> listOf(part)
                is ReplySection.Activity -> part.details.calls
                else -> emptyList()
            }
        }
        ActionReview(title, ordered, complete, activity) { reviewTitle = null }
    }
}

@Composable
private fun ActionSheetIcon() {
    Icon(painterResource(R.drawable.ic_action_sheet), contentDescription = null,
        tint = MaterialTheme.colorScheme.onSurfaceVariant)
}

@Composable
private fun ActionReview(
    title: String,
    calls: List<ReplySection.Call>,
    complete: Boolean,
    activity: ResponseActivity,
    dismiss: () -> Unit,
) {
    val colors = MaterialTheme.colorScheme
    val sheet = rememberBottomSheetState(initialValue = SheetValue.Hidden,
        enabledValues = setOf(SheetValue.Hidden, SheetValue.Expanded))
    ModalBottomSheet(onDismissRequest = dismiss, sheetState = sheet) {
        Column(Modifier.fillMaxWidth().fillMaxHeight(.85f)) {
            Row(Modifier.fillMaxWidth().padding(horizontal = 20.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(title, Modifier.weight(1f).semantics { heading() }, style = MaterialTheme.typography.headlineSmall)
                TextButton(onClick = dismiss) { Text("Done") }
            }
            HorizontalDivider()
            LazyColumn(Modifier.weight(1f).fillMaxWidth(),
                contentPadding = PaddingValues(start = 20.dp, end = 20.dp, top = 12.dp, bottom = 24.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp)) {
                if (activity.counts.isNotEmpty()) item {
                    Text(activity.summary, style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
                }
                itemsIndexed(calls) { index, call ->
                    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        if (index > 0) HorizontalDivider(Modifier.padding(bottom = 6.dp))
                        Text(actionTitle(call), Modifier.semantics { heading() }, style = MaterialTheme.typography.titleSmall)
                        val status = call.outcome ?: if (complete) "No result" else "In progress"
                        Text(listOfNotNull(status, call.machine).joinToString(" · "),
                            style = MaterialTheme.typography.labelMedium,
                            color = if (call.failed) colors.error else colors.onSurfaceVariant)
                        ActionOutput(call)
                    }
                }
            }
        }
    }
}

private fun actionTitle(call: ReplySection.Call): String = when (call.name) {
    "shell", "bash" -> "Command"
    "write" -> "File write"
    "move" -> "Move file"
    "delete" -> "Delete file"
    "edit" -> "File edit"
    "skill" -> "Load skill"
    "web_search" -> "Web search"
    "fetch" -> "Fetch page"
    "spawn_agents" -> "Subagent batch"
    "read" -> "Read file"
    "list" -> "List directory"
    "search" -> "Search files"
    else -> call.name.replace('_', ' ').replaceFirstChar { it.uppercase() }
}
