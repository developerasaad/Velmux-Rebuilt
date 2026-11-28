package com.velmux.ui.app

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.size
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import java.util.Locale
import kotlinx.coroutines.CancellationException
import uniffi.velmux_core.AudioWaveform
import uniffi.velmux_core.StreamKind

/** A lazy source overview. The native player retains its playback controls. */
@Composable
fun AudioWaveformPreview(media: MediaSession, source: SourceSnapshot) {
    val stream = source.info.streams.singleOrNull { it.kind == StreamKind.AUDIO } ?: return
    var requested by remember(source.id, stream.id) { mutableStateOf(false) }
    var generation by remember(source.id, stream.id) { mutableIntStateOf(0) }
    var loading by remember(source.id, stream.id) { mutableStateOf(false) }
    var waveform by remember(source.id, stream.id) { mutableStateOf<AudioWaveform?>(null) }
    var error by remember(source.id, stream.id) { mutableStateOf<String?>(null) }
    LaunchedEffect(source.id, stream.id, requested, generation) {
        if (!requested) { loading = false; return@LaunchedEffect }
        val current = generation
        val request = media.beginRequest()
        loading = true; error = null
        try {
            val result = media.waveform(source.id, stream.id, request)
            check(result.sourceId == source.id && result.streamId == stream.id) {
                "The waveform belongs to a different source. Select the source again."
            }
            if (current == generation) waveform = result
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (failure: Exception) {
            if (current == generation) error = failure.userMessage("The source waveform could not be prepared.")
        } finally {
            request.close()
            if (current == generation) loading = false
        }
    }
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Text("Source waveform", style = MaterialTheme.typography.labelMedium)
        waveform?.let { result ->
            val seconds = String.format(Locale.ROOT, "%.2f", result.durationUs.toDouble() / 1_000_000)
            val peakColor = MaterialTheme.colorScheme.onSurfaceVariant
            val rmsColor = MaterialTheme.colorScheme.primary
            Canvas(Modifier.fillMaxWidth().height(72.dp).testTag("source-waveform")
                .semantics { contentDescription = "Decoded source waveform, $seconds seconds. Peak and RMS across all audio channels." }) {
                val total = result.durationUs.toDouble()
                drawLine(peakColor.copy(alpha = 0.4f), Offset(0f, size.height / 2), Offset(size.width, size.height / 2))
                if (total > 0) for (bin in result.bins) {
                    val left = (bin.startUs.toDouble() / total * size.width).toFloat()
                    val width = (bin.durationUs.toDouble() / total * size.width).toFloat().coerceAtLeast(0.5f)
                    val peak = (bin.peakAmplitude.coerceIn(0.0, 1.0) * size.height / 2).toFloat()
                    val rms = (bin.rmsAmplitude.coerceIn(0.0, 1.0) * size.height / 2).toFloat()
                    drawRect(peakColor.copy(alpha = 0.55f), Offset(left, size.height / 2 - peak), Size(width, 2 * peak))
                    drawRect(rmsColor, Offset(left, size.height / 2 - rms), Size(width, 2 * rms))
                }
            }
            Text("$seconds s · Peak and RMS across all channels", style = MaterialTheme.typography.bodySmall)
            if (result.bins.any { it.peakAmplitude > 1 }) {
                Text("Some source samples exceed 0 dBFS. Waveform height is capped for display.", style = MaterialTheme.typography.bodySmall)
            }
        }
        if (waveform == null || loading || error != null) Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            if (loading) {
                CircularProgressIndicator(Modifier.size(20.dp))
                TextButton(onClick = { requested = false; generation += 1 }) { Text("Cancel waveform") }
            } else {
                TextButton(onClick = { requested = true; generation += 1 }, modifier = Modifier.testTag("prepare-waveform")) {
                    Text(if (error == null) "Show waveform" else "Retry waveform")
                }
            }
        }
        error?.let { Text(it, color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodySmall) }
    }
}
