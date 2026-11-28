package com.velmux.ui.screens

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import com.velmux.ui.app.SourceSnapshot
import uniffi.velmux_core.*

/** Editing output intent leaves the underlying workspace and its drafts alive. */
@Composable
internal fun VideoAudioTrackEditor(
    source: SourceSnapshot, available: List<VideoAudioTrack>, selected: List<VideoAudioTrack>,
    enabled: Boolean, onChange: (List<VideoAudioTrack>) -> Unit, onDismiss: () -> Unit,
) {
    fun embeddedId(track: VideoAudioTrack) = (track.source as AudioTrackSource.Embedded).streamId
    val unselected = available.filter { candidate -> selected.none { embeddedId(it) == embeddedId(candidate) } }
    fun move(track: VideoAudioTrack, offset: Int) {
        val index = selected.indexOfFirst { it.trackId == track.trackId }
        val destination = index + offset
        if (index >= 0 && destination in selected.indices) {
            val reordered = selected.toMutableList()
            reordered.removeAt(index)
            reordered.add(destination, track)
            onChange(reordered)
        }
    }
    Dialog(onDismissRequest = onDismiss, properties = DialogProperties(usePlatformDefaultWidth = false)) {
        Surface(Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
            Column(Modifier.safeDrawingPadding()) {
                Row(Modifier.fillMaxWidth().padding(horizontal = 16.dp), verticalAlignment = Alignment.CenterVertically) {
                    TextButton(onClick = onDismiss) { Text("Back") }
                    Text("Audio tracks", style = MaterialTheme.typography.titleLarge, modifier = Modifier.padding(start = 12.dp))
                }
                Column(Modifier.weight(1f).verticalScroll(rememberScrollState()).padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    Text("Selected tracks remain independent. Their order below is their output order.", style = MaterialTheme.typography.bodyMedium)
                    Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                        TextButton(enabled = enabled, onClick = { onChange(selected + unselected) }) { Text("Select all") }
                        TextButton(enabled = enabled && selected.isNotEmpty(), onClick = { onChange(emptyList()) }) { Text("Remove all") }
                    }
                    if (selected.isEmpty()) Text("The output will have no audio tracks.")
                    // Unselected rows retain original identity and can be added back.
                    val rows = selected + unselected
                    for (track in rows) {
                        val streamId = embeddedId(track)
                        val stream = source.info.streams.firstOrNull { it.id == streamId } ?: continue
                        val index = selected.indexOfFirst { it.trackId == track.trackId }
                        val checked = index >= 0
                        val label = "Source audio track ${available.indexOfFirst { embeddedId(it) == streamId } + 1}"
                        val title = stream.metadata.firstOrNull { it.key.equals("title", ignoreCase = true) }?.value?.take(128)
                        val language = stream.metadata.firstOrNull { it.key.equals("language", ignoreCase = true) }?.value?.take(64)
                        Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                            Row(Modifier.fillMaxWidth().heightIn(min = 48.dp)
                                .toggleable(checked, enabled = enabled, role = Role.Checkbox) { include ->
                                    onChange(if (include) selected + track else selected.filter { it.trackId != track.trackId })
                                }.semantics { contentDescription = label }, verticalAlignment = Alignment.CenterVertically) {
                                Checkbox(checked, onCheckedChange = null, enabled = enabled)
                                Column(Modifier.weight(1f).padding(start = 8.dp)) {
                                    Text(title?.takeIf { it.isNotBlank() } ?: label, maxLines = 2, overflow = TextOverflow.Ellipsis)
                                    Text(listOfNotNull(stream.codec.take(64), language, stream.audio?.sampleRate?.let { "$it Hz" },
                                        stream.audio?.channelLayout?.take(64)).joinToString(" · "), style = MaterialTheme.typography.bodySmall,
                                        maxLines = 2, overflow = TextOverflow.Ellipsis)
                                }
                            }
                            if (checked) {
                                Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                                    Text("Output track ${index + 1}", style = MaterialTheme.typography.labelMedium, modifier = Modifier.weight(1f))
                                    TextButton(enabled = enabled && index > 0, onClick = { move(track, -1) },
                                        modifier = Modifier.semantics { contentDescription = "Move $label up" }) { Text("Up") }
                                    TextButton(enabled = enabled && index < selected.lastIndex, onClick = { move(track, 1) },
                                        modifier = Modifier.semantics { contentDescription = "Move $label down" }) { Text("Down") }
                                }
                            }
                            HorizontalDivider()
                        }
                    }
                }
            }
        }
    }
}
