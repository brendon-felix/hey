package dev.felixb.hey

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import java.io.IOException
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonPrimitive

internal enum class ConversationAction(val field: String, val icon: ChatGlyph) {
    Rename("title", ChatGlyph.Rename), Pin("pinned", ChatGlyph.Pin), Project("project", ChatGlyph.Files),
    Archive("archived", ChatGlyph.Archive), Delete("delete", ChatGlyph.Delete);

    fun label(thread: ThreadSummary): String = when (this) {
        Rename -> "Rename"
        Pin -> if (thread.pinned) "Unpin" else "Pin"
        Project -> if (thread.project == null) "Add to project" else "Change project"
        Archive -> if (thread.archived) "Unarchive" else "Archive"
        Delete -> "Delete"
    }
}

@Composable
internal fun ConversationMenu(thread: ThreadSummary, expanded: Boolean, dismiss: () -> Unit,
    newChat: (() -> Unit)? = null, select: (ConversationAction) -> Unit) {
    DropdownMenu(expanded, dismiss, shape = MaterialTheme.shapes.extraLarge) {
        if (newChat != null) {
            DropdownMenuItem(text = { Text("New chat") }, leadingIcon = { ChatIcon(ChatGlyph.NewChat) }, onClick = newChat)
            HorizontalDivider(Modifier.padding(horizontal = 12.dp))
        }
        Text(thread.title, Modifier.padding(horizontal = 12.dp, vertical = 8.dp), maxLines = 2,
            overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant)
        for (action in listOf(ConversationAction.Pin, ConversationAction.Rename, ConversationAction.Project,
            ConversationAction.Archive, ConversationAction.Delete)) {
            val tint = if (action == ConversationAction.Delete) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurface
            DropdownMenuItem(text = { Text(action.label(thread), color = tint) },
                leadingIcon = { ChatIcon(action.icon, tint = tint) }, onClick = { dismiss(); select(action) })
        }
    }
}

@Composable
internal fun ConversationActionDialog(thread: ThreadSummary, action: ConversationAction, model: HeyModel, dismiss: () -> Unit) {
    val scope = rememberCoroutineScope()
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    var title by remember { mutableStateOf(thread.title) }
    var projects by remember { mutableStateOf<List<String>?>(null) }
    fun apply(value: JsonElement) {
        if (busy) return
        busy = true
        error = null
        scope.launch {
            try {
                model.changeConversation(thread, action.field, value)
                dismiss()
            } catch (e: IOException) {
                error = if (e is HttpFailure && e.status == 409) "This conversation is busy. Try again when the reply ends."
                    else "The server did not confirm the change."
            } finally { busy = false }
        }
    }
    LaunchedEffect(action) {
        if (action == ConversationAction.Project) {
            try { projects = model.conversationProjects() }
            catch (_: IOException) { error = "Couldn’t load projects from the server." }
        } else if (action == ConversationAction.Pin) apply(JsonPrimitive(!thread.pinned))
    }
    AlertDialog(onDismissRequest = { if (!busy) dismiss() }, title = { Text(action.label(thread)) }, text = {
        Column {
            when (action) {
                ConversationAction.Rename -> OutlinedTextField(title, { title = it }, singleLine = true,
                    label = { Text("Conversation name") }, enabled = !busy)
                ConversationAction.Project -> Column(Modifier.heightIn(max = 300.dp).verticalScroll(rememberScrollState())) {
                    Text("Organizes this chat without changing its working directory.")
                    if (projects?.isEmpty() == true) Text("No projects found on this server.")
                    if (projects == null && error == null) Text("Loading projects…")
                    projects.orEmpty().forEach { name -> TextButton(onClick = { apply(JsonPrimitive(name)) }, enabled = !busy) {
                        Text(if (name == thread.project) "$name (current)" else name)
                    } }
                    if (thread.project != null) TextButton(onClick = { apply(JsonNull) }, enabled = !busy) { Text("Remove from project") }
                }
                ConversationAction.Archive -> Text(if (thread.archived) "Return this conversation to the main list?"
                    else "Hide this conversation from the main list? You can find it under Archived conversations.")
                ConversationAction.Delete -> Text("Permanently delete “${thread.title}” from the server?")
                ConversationAction.Pin -> if (busy) Text("Updating…")
            }
            error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
        }
    }, confirmButton = {
        if (action in listOf(ConversationAction.Rename, ConversationAction.Archive, ConversationAction.Delete)) {
            Button(enabled = !busy && (action != ConversationAction.Rename || title.isNotBlank() && title.trim().length <= 160),
                onClick = { apply(when (action) {
                    ConversationAction.Rename -> JsonPrimitive(title.trim())
                    ConversationAction.Archive -> JsonPrimitive(!thread.archived)
                    else -> JsonNull
                }) }) { Text(action.label(thread)) }
        }
    }, dismissButton = { TextButton(enabled = !busy, onClick = dismiss) { Text("Cancel") } })
}
