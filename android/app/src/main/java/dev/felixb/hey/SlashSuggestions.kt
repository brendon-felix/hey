package dev.felixb.hey

import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.foundation.clickable
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp

@Composable
internal fun SlashSuggestions(commands: List<SlashCommand>, select: (SlashCommand) -> Unit) {
    LazyColumn(Modifier.heightIn(max = 160.dp)) {
        items(commands, key = { it.keyword }) { command ->
            ListItem(
                modifier = Modifier.clickable { select(command) },

                supportingContent = { Text(command.description, style = MaterialTheme.typography.bodySmall) },
                trailingContent = { if (command.hint.isNotEmpty()) Text(command.hint, style = MaterialTheme.typography.labelSmall) },
            ) { Text("/${command.keyword}") }
        }
    }
}
