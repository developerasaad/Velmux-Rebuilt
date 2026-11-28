package com.velmux.ui.screens

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.width
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import java.util.Locale
import uniffi.velmux_core.MetadataChange
import uniffi.velmux_core.MetadataEdit
import uniffi.velmux_core.MetadataField
import uniffi.velmux_core.MetadataFieldOption

/** The navigation owner retains inactive text drafts only for this source workspace. */
class MetadataEditorState(initial: List<MetadataEdit>) {
    var expanded by mutableStateOf(false)
    private val text = mutableStateMapOf<MetadataField, String>().apply {
        initial.forEach { edit -> (edit.change as? MetadataChange.Set)?.let { put(edit.field, it.value) } }
    }

    fun value(option: MetadataFieldOption, change: MetadataChange): String =
        text[option.field] ?: (change as? MetadataChange.Set)?.value ?: option.sourceValue.orEmpty()

    fun retain(field: MetadataField, value: String) { text[field] = value }
}

/** Edits stay in the workspace configuration; Rust owns applicability and validation. */
@Composable
internal fun MetadataControls(
    editor: MetadataEditorState,
    options: List<MetadataFieldOption>,
    edits: List<MetadataEdit>,
    enabled: Boolean,
    onChange: (List<MetadataEdit>) -> Unit,
) {
    val visible = options.filter { option ->
        option.available || edits.any { it.field == option.field && it.change != MetadataChange.Unchanged }
    }
    if (visible.isEmpty()) return
    TextButton(enabled = enabled, onClick = { editor.expanded = !editor.expanded }, modifier = Modifier.testTag("metadata-section")) {
        Text(if (editor.expanded) "Hide metadata" else "Metadata")
    }
    if (!editor.expanded) return
    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        visible.forEach { option ->
            val change = edits.firstOrNull { it.field == option.field }?.change ?: MetadataChange.Unchanged
            val identity = option.field.name.lowercase(Locale.ROOT).replace('_', '-')
            val actionLabel = when (change) {
                MetadataChange.Unchanged -> "Keep original"
                is MetadataChange.Set -> "Set"
                MetadataChange.Clear -> "Remove"
            }
            fun update(value: MetadataChange) {
                val remaining = edits.filterNot { it.field == option.field }
                onChange(if (value == MetadataChange.Unchanged) remaining else remaining + MetadataEdit(option.field, value))
            }
            Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                var selecting by remember(editor, option.field) { mutableStateOf(false) }
                Box(Modifier.fillMaxWidth()) {
                    OutlinedButton(
                        onClick = { selecting = true }, enabled = enabled,
                        modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp)
                            .testTag("metadata-$identity-action")
                            .semantics { contentDescription = "${option.label} metadata action"; stateDescription = actionLabel },
                        contentPadding = PaddingValues(horizontal = 16.dp, vertical = 10.dp),
                    ) {
                        Text(option.label, Modifier.weight(1f), textAlign = TextAlign.Start)
                        Spacer(Modifier.width(12.dp))
                        Text(actionLabel)
                    }
                    DropdownMenu(expanded = selecting && enabled, onDismissRequest = { selecting = false },
                        modifier = Modifier.semantics { contentDescription = "${option.label} metadata choices" }) {
                        DropdownMenuItem(text = { Text("Keep original") }, onClick = {
                            selecting = false; update(MetadataChange.Unchanged)
                        })
                        DropdownMenuItem(text = { Text("Set") }, enabled = option.available, onClick = {
                            selecting = false
                            val value = editor.value(option, change)
                            editor.retain(option.field, value)
                            update(MetadataChange.Set(value))
                        })
                        DropdownMenuItem(text = { Text("Remove") }, enabled = option.available, onClick = {
                            selecting = false; update(MetadataChange.Clear)
                        })
                    }
                }
                if (change is MetadataChange.Set) {
                    OutlinedTextField(
                        value = change.value, onValueChange = { editor.retain(option.field, it); update(MetadataChange.Set(it)) },
                        label = { Text(option.label) }, enabled = enabled && option.available,
                        singleLine = option.field != MetadataField.DESCRIPTION,
                        minLines = 1, maxLines = if (option.field == MetadataField.DESCRIPTION) 4 else 1,
                        supportingText = { if (option.hint.isNotBlank()) Text(option.hint) },
                        modifier = Modifier.fillMaxWidth().testTag("metadata-$identity-value")
                            .semantics { contentDescription = "${option.label} metadata value" },
                    )
                } else if (change == MetadataChange.Unchanged) {
                    option.sourceValue?.let { original ->
                        Text(
                            "Original: $original",
                            style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
                            maxLines = 2, overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
                if (change !is MetadataChange.Set && option.hint.isNotBlank()) {
                    Text(option.hint, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
                if (!option.available) {
                    option.unavailableReason?.let {
                        Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
                    }
                }
            }
        }
    }
}
