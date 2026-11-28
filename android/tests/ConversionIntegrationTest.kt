package com.velmux.mobile

import android.media.AudioFormat
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaExtractor
import android.media.MediaFormat
import android.media.MediaMetadataRetriever
import android.net.Uri
import android.graphics.Rect
import android.graphics.Color
import android.database.sqlite.SQLiteDatabase
import android.view.View
import android.view.ViewGroup
import android.view.accessibility.AccessibilityNodeInfo
import android.os.SystemClock
import android.os.Build
import android.os.Bundle
import android.util.Log
import android.provider.DocumentsContract
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.util.UnstableApi
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.video.VideoFrameMetadataListener
import androidx.media3.ui.PlayerView
import androidx.core.view.WindowCompat
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.By
import androidx.test.uiautomator.Direction
import androidx.test.uiautomator.UiDevice
import androidx.test.uiautomator.UiScrollable
import androidx.test.uiautomator.UiSelector
import androidx.test.uiautomator.UiObject2
import androidx.test.uiautomator.StaleObjectException
import androidx.test.uiautomator.Until
import com.velmux.ui.app.JobSnapshot
import com.velmux.ui.app.NativeVideoRequest
import org.junit.Assert.*
import org.junit.Test
import org.junit.Rule
import org.junit.rules.TestWatcher
import org.junit.runner.Description
import org.junit.runner.RunWith
import org.json.JSONObject
import uniffi.velmux_core.AudioCodec
import uniffi.velmux_core.EngineException
import uniffi.velmux_core.OutputFormat
import uniffi.velmux_core.VideoCodec
import uniffi.velmux_core.VideoRotation
import java.io.ByteArrayOutputStream
import java.io.File
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.security.MessageDigest
import java.util.UUID
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import kotlin.math.abs
import kotlin.math.sqrt

@RunWith(AndroidJUnit4::class)
class ConversionIntegrationTest {
    private val instrumentation get() = InstrumentationRegistry.getInstrumentation()
    private val context get() = instrumentation.targetContext
    private val media get() = (context.applicationContext as VelmuxApplication).session.media
    private val resolver get() = context.contentResolver
    private val provider = Uri.parse("content://com.velmux.mobile.test.control")
    private val device get() = UiDevice.getInstance(instrumentation)

    @get:Rule
    val retainFailureEvidence = object : TestWatcher() {
        override fun failed(error: Throwable, description: Description) {
            if (device.currentPackageName == context.packageName) {
                runCatching { capture("failure-${description.methodName.take(60)}.png") }
            }
            runCatching { retainText("failure-${description.methodName.take(60)}.txt", error.stackTraceToString()) }
        }
    }

    @Test
    fun nativeVideoCapabilitiesReportActualOsDeclarationsWithoutHardwareClaims() {
        val services = AndroidMediaServices(context)
        val request = NativeVideoRequest(
            codec = "h264", width = 320, height = 180,
            frameRateNumerator = 24, frameRateDenominator = 1,
            bitRate = 2_000_000, pixelFormat = "nv12", bitDepth = 8, hdr = false,
            colorSpace = "bt709", colorRange = "tv", colorPrimaries = "bt709", colorTransfer = "bt709",
        )
        val unsupported = listOf(
            request.copy(width = 0), request.copy(height = Int.MAX_VALUE),
            request.copy(frameRateNumerator = 0), request.copy(frameRateDenominator = 0),
            request.copy(frameRateNumerator = 24_000, frameRateDenominator = 1_001),
            request.copy(bitRate = -1), request.copy(hdr = true),
            request.copy(bitDepth = 10, pixelFormat = "p010le"),
            request.copy(codec = "av1"), request.copy(colorTransfer = "smpte2084"),
        )
        for (invalid in unsupported) {
            assertTrue("The initial native route must reject this representation: $invalid",
                services.nativeVideoCandidates(invalid).isEmpty())
        }
        // Query Android independently using the actual padded buffer geometry
        // required by the pinned byte-buffer encoder, not a generated manifest.
        val format = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, 320, 192).apply {
            setInteger(MediaFormat.KEY_FRAME_RATE, 24)
            setInteger(MediaFormat.KEY_BIT_RATE, 2_000_000)
            setInteger(MediaFormat.KEY_BITRATE_MODE, MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_VBR)
            setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatYUV420SemiPlanar)
            setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT709)
            setInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_LIMITED)
            setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_SDR_VIDEO)
        }
        val inventory = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
        val applicable = inventory.filter { codec ->
            codec.isEncoder && !codec.isAlias && codec.supportedTypes.any { it.equals(MediaFormat.MIMETYPE_VIDEO_AVC, ignoreCase = true) }
        }.mapNotNull { codec ->
            runCatching {
                val capability = codec.getCapabilitiesForType(MediaFormat.MIMETYPE_VIDEO_AVC)
                val video = capability.videoCapabilities
                if (video != null && video.areSizeAndRateSupported(320, 192, 24.0) &&
                    video.bitrateRange.contains(2_000_000) &&
                    MediaCodecInfo.CodecCapabilities.COLOR_FormatYUV420SemiPlanar in capability.colorFormats &&
                    capability.encoderCapabilities.isBitrateModeSupported(MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_VBR) &&
                    capability.isFormatSupported(format)) codec else null
            }.getOrNull()
        }
        val candidates = services.nativeVideoCandidates(request)
        assertTrue("Native enumeration must stay bounded", candidates.size <= 16)
        assertEquals("Native candidates must not duplicate OS identities", candidates.size, candidates.map { it.identifier }.toSet().size)
        val evidence = mutableListOf(
            "Android API${Build.VERSION.SDK_INT}; baseline H264, visible320x180/padded320x192,24fps,2Mbps,NV12,SDR BT709 limited.",
            "OS declarations only: no codec session or media frame was executed, and no physical-device acceleration is established.",
            "Applicable regular OS codecs: ${applicable.map { it.name }}",
        )
        for (candidate in candidates) {
            val actual = applicable.singleOrNull { it.name == candidate.identifier }
            assertNotNull("Candidate ${candidate.identifier} does not advertise the requested format in the actual OS registry", actual)
            val codec = requireNotNull(actual)
            val expectedHardware = when {
                codec.isSoftwareOnly -> false
                codec.isHardwareAccelerated -> true
                else -> null
            }
            assertEquals("Classification must report Android's declaration only", expectedHardware, candidate.osReportsHardware)
            assertFalse("Registry enumeration must not claim session preparation", candidate.sessionPrepared)
            evidence += "${candidate.identifier}: osReportsHardware=${candidate.osReportsHardware}, sessionPrepared=${candidate.sessionPrepared}."
        }
        if (candidates.isEmpty()) {
            assertTrue("The provider omitted an OS-declared compatible baseline encoder: ${applicable.map { it.name }}", applicable.isEmpty())
            evidence += "No candidate: the runtime OS exposes no compatible regular fixed-NV12/VBR encoder for this exact request. Software FFmpeg processing remains independent."
        }
        retainText("android-native-capabilities.txt", evidence.joinToString("\n"))
        Log.i("VelmuxNativeCapabilities", evidence.joinToString("\n"))
    }

    @Test
    fun systemPickerCancelThenVideoConversionPublishesDecodedOutput() {
        media.beginNative()
        val originalAppearance = media.appearanceNative()
        val before = media.jobsNative().map { it.id }.toSet()
        val uri = grant(PICKER_VIDEO)
        assertEquals("The generic-data fixture must not advertise a video MIME type", "application/octet-stream", resolver.getType(uri))
        val sourceHash = hash(uri)
        revoke(PICKER_VIDEO)
        assertFalse(resolver.persistedUriPermissions.any { it.uri == uri })
        try {
            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                awaitText("Video Converter")
                capture("ui-home.png")
                clickText("Video Converter")
                awaitPicker()
                device.pressBack()
                awaitText("Video Converter")
                assertFalse("Picker cancellation must not become a source error", device.hasObject(By.text("Source unavailable")))
                assertEquals(before, media.jobsNative().map { it.id }.toSet())
                clickText("Video Converter")
                chooseDocument(PICKER_VIDEO)
                awaitText(PICKER_VIDEO)
                awaitText("Convert", exact = true)
                assertTrue("The picker result must have durable read permission",
                    resolver.persistedUriPermissions.any { it.uri == uri && it.isReadPermission })
                clickText("Codec")
                clickText("H.264")
                capture("ui-video-workspace.png")
                exerciseEmbeddedPlayerControls(scenario, PICKER_VIDEO)
                exerciseResponsiveWorkspace(PICKER_VIDEO)
                clickText("Use compatibility preview", exact = true)
                awaitText("Preview ·")
                assertEquals("An explicit source preview must not create a persistent job", before,
                    media.jobsNative().map { it.id }.toSet())
                capture("ui-requested-compatibility-preview.png")
                exerciseCompressionWorkspace(before)
                exerciseInvalidOutputName(before)
                clickText("Convert", exact = true)
                val submitted = awaitNewJob(before)
                val completed = awaitJob(submitted.id)
                assertEquals("completed", completed.state)
                val output = Uri.parse(requireNotNull(completed.outputLocator))
                verifyVideo(output)
                retainOutput("android-video-converted.mp4", output)
                assertEquals(sourceHash, hash(uri))
                awaitText("Completed", exact = true)
                capture("ui-jobs.png")
                clickText("Back", exact = true)
                clickText("Settings", exact = true)
                clickText("Dark", exact = true)
                waitUntil("Appearance was not committed") { media.appearanceNative() == "dark" }
                awaitRenderedDarkAppearance()
                assertDarkSystemBars(scenario)
                capture("ui-settings-dark.png")
                scenario.recreate()
                awaitText("Video Converter", exact = true)
                clickText("Settings", exact = true)
                awaitRenderedDarkAppearance()
                assertDarkSystemBars(scenario)
                capture("ui-settings-dark-restored.png")
                clickText("Light", exact = true)
                waitUntil("Light appearance was not committed") { media.appearanceNative() == "light" }
                awaitRenderedLightAppearance()
                assertLightSystemBars(scenario)
                capture("ui-settings-light.png")
                scenario.recreate()
                awaitText("Video Converter", exact = true)
                clickText("Settings", exact = true)
                awaitRenderedLightAppearance()
                assertLightSystemBars(scenario)
                capture("ui-settings-light-restored.png")
            }
            val accepted = media.jobsNative().filter { it.id !in before }
            assertEquals("One Convert action must produce one accepted job", 1, accepted.size)
        } finally {
            runCatching { media.setAppearanceNative(originalAppearance) }
            cleanupNewJobs(before)
            revoke(PICKER_VIDEO)
        }
    }

    @Test
    fun audioPickerSubmitsCustomDraftThatBecomesApplicableAfterSampleRateChanges() {
        media.beginNative()
        val before = media.jobsNative().map { it.id }.toSet()
        val uri = grant("stereo.wav")
        val sourceHash = hash(uri)
        revoke("stereo.wav")
        try {
            ActivityScenario.launch(MainActivity::class.java).use {
                awaitText("Audio Converter")
                clickText("Audio Converter")
                chooseDocument("stereo.wav")
                awaitText("stereo.wav", exact = true)
                awaitText("Convert", exact = true)
                assertTrue("The actual audio picker must supply durable original access",
                    resolver.persistedUriPermissions.any { it.uri == uri && it.isReadPermission })
                clickText("Show waveform", exact = true)
                waitUntil("The actual source waveform did not reach the native workspace", 30_000) {
                    device.hasObject(By.desc("Decoded source waveform, 2.00 seconds. Peak and RMS across all audio channels."))
                }
                assertEquals("Waveform analysis must stay outside persistent Jobs", before,
                    media.jobsNative().map { it.id }.toSet())
                device.waitForIdle(2_000)
                capture("ui-audio-source-waveform.png")
                clickText("Format")
                clickText("MP3", exact = true)
                clickText("Audio codec")
                clickText("MP3", exact = true)
                clickText("Sample rate")
                clickText("8000 Hz", exact = true)
                reachableText("Reduce File Size", exact = true)
                val reduce = requireNotNull(checkableControl("Reduce File Size"))
                assertTrue("The actual audio compression switch must be enabled and clickable", reduce.isEnabled && reduce.isClickable)
                assertFalse("The new audio workspace must preserve the disabled compression default", reduce.isChecked)
                reduce.click()
                reachableText("Compression")
                requireNotNull(device.findObject(By.desc("Compression"))).click()
                clickText("Custom", exact = true)
                reachableText("Audio rate control")
                requireNotNull(device.findObject(By.desc("Audio rate control"))).click()
                clickText("Average bitrate", exact = true)
                waitUntil("The Audio rate control sheet did not acknowledge its selection") {
                    !hasOptionSheetHeading("Audio rate control")
                }
                device.waitForIdle(2_000)
                fun audioValue() = labeledEditText("Audio compression value")
                fun showAudioValue(direction: Direction = Direction.DOWN): UiObject2 {
                    try {
                        // The decoded source waveform adds genuine workspace
                        // content above this field. Scroll the actual workspace
                        // in the known direction without a legacy reset gesture.
                        return reachableWorkspaceField("Audio compression value", direction)
                    } catch (failure: Throwable) {
                        runCatching { capture("failure-audio-custom-value-field.png") }
                        throw failure
                    }
                }
                showAudioValue().text = "32000"
                waitUntil("The initial valid Custom draft was not reflected by the workspace") {
                    audioValue()?.text == "32000" && convertControl()?.let { it.isEnabled && it.isClickable } == true
                }
                requireNotNull(audioValue()).text = "128000"
                waitUntil("The incompatible Custom draft must disable conversion") {
                    audioValue()?.text == "128000" && convertControl()?.isEnabled == false
                }
                assertEquals("Editing an incompatible draft created a job", before, media.jobsNative().map { it.id }.toSet())
                capture("ui-audio-custom-invalid-draft.png")
                // Do not edit the bitrate again. The new sampling makes that
                // visible draft applicable, so acceptance must use 128000,
                // rather than the prior representable 32000 configuration.
                try {
                    openSettledSampleRateSheet()
                    selectSampleRateForward("48000 Hz")
                    waitUntil("The Sample rate sheet did not acknowledge its selection") {
                        !hasOptionSheetHeading("Sample rate")
                    }
                } catch (failure: Throwable) {
                    // Capture before ActivityScenario closes the real screen;
                    // TestWatcher's later teardown capture shows Launcher.
                    runCatching { capture("failure-audio-custom-sample-rate-options.png") }
                    throw failure
                }
                waitUntil("Changing sampling did not make the retained Custom draft applicable") {
                    convertControl()?.let { it.isEnabled && it.isClickable } == true
                }
                assertEquals("Changing sampling replaced the explicit Custom draft", "128000", showAudioValue().text)
                assertEquals(before, media.jobsNative().map { it.id }.toSet())
                capture("ui-audio-custom-applicable-draft.png")
                try {
                    reachableText("Audio adjustments", exact = true)
                    device.waitForIdle(2_000)
                    var disclosure = device.findObject(By.text("Audio adjustments"))
                    repeat(4) {
                        val current = disclosure ?: return@repeat
                        if (!current.isClickable) disclosure = current.parent
                    }
                    val adjustmentAction = requireNotNull(disclosure) { "The Audio adjustments action is unavailable" }
                    assertTrue("The actual Audio adjustments action must be enabled and clickable",
                        adjustmentAction.isEnabled && adjustmentAction.isClickable)
                    adjustmentAction.click()
                    reachableText("Normalize loudness", exact = true)
                    val normalize = requireNotNull(checkableControl("Normalize audio loudness")) {
                        "The actual loudness normalization switch is unavailable"
                    }
                    assertTrue(normalize.isCheckable && normalize.isEnabled && normalize.isClickable)
                    assertFalse("Loudness normalization must start disabled in a fresh workspace", normalize.isChecked)
                    normalize.click()
                    waitUntil("The normalization switch did not acknowledge the real UI action") {
                        checkableControl("Normalize audio loudness")?.isChecked == true
                    }
                    capture("ui-audio-custom-normalization-enabled.png")
                } catch (failure: Throwable) {
                    runCatching { capture("failure-audio-custom-normalization.png") }
                    throw failure
                }
                assertEquals("Editing normalization unexpectedly submitted a job", before, media.jobsNative().map { it.id }.toSet())
                assertEquals("Changing normalization replaced the explicit Custom draft", "128000", showAudioValue(Direction.UP).text)
                clickText("Convert", exact = true)
                val submitted = awaitNewJob(before)
                val accepted = acceptedRequestJson(submitted.id)
                val config = JSONObject(accepted).getJSONObject("plan").getJSONObject("config")
                assertEquals(48_000, config.getInt("sample_rate"))
                val compression = config.getJSONObject("compression")
                assertTrue(compression.getBoolean("reduce_file_size"))
                assertEquals("Custom", compression.getString("mode"))
                assertEquals("Acceptance used an obsolete Custom bitrate", 128_000L,
                    compression.getJSONObject("custom_audio").getJSONObject("AverageBitrate").getLong("bits_per_second"))
                assertTrue("Acceptance ignored the visible normalization switch",
                    config.getJSONObject("audio_adjustments").getBoolean("normalize_loudness"))
                retainText("android-audio-custom-accepted.json", config.toString(2))
                val completed = awaitJob(submitted.id)
                assertEquals("completed", completed.state)
                assertEquals("Accepted configuration changed during processing", accepted, acceptedRequestJson(submitted.id))
                val output = Uri.parse(requireNotNull(completed.outputLocator))
                val track = tracks(output).single()
                assertEquals("audio/mpeg", track.getString(MediaFormat.KEY_MIME))
                assertEquals(48_000, track.getInteger(MediaFormat.KEY_SAMPLE_RATE))
                assertEquals(2, track.getInteger(MediaFormat.KEY_CHANNEL_COUNT))
                assertDuration(track)
                verifyTones(decodeAudio(output))
                retainOutput("android-audio-custom.mp3", output)
                assertEquals("The native converter altered its original", sourceHash, hash(uri))
                assertEquals("One Convert action created duplicate jobs", 1, media.jobsNative().count { it.id !in before })
            }
        } finally {
            cleanupNewJobs(before)
            revoke("stereo.wav")
        }
    }

    @Test
    fun pickerVideoConversionPreservesDeviceSettingsAndUnrelatedJobs() {
        media.beginNative()
        val before = media.jobsNative().map { it.id }.toSet()
        val uri = grant(PICKER_VIDEO)
        val sourceHash = hash(uri)
        revoke(PICKER_VIDEO)
        var acceptedId: String? = null
        try {
            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                scenario.onActivity { activity -> activity.window.addFlags(android.view.WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON) }
                awaitText("Video Converter")
                clickText("Video Converter")
                chooseDocument(PICKER_VIDEO)
                awaitText(PICKER_VIDEO)
                awaitText("Convert", exact = true)
                clickText("Codec", exact = true)
                clickText("H.264", exact = true)
                clickText("Metadata", exact = true)
                metadataAction("Title").click()
                clickMetadataMode("Title", "Set")
                reachableWorkspaceField("Title metadata value").let { field ->
                    field.click(); field.text = "Discarded controlled title"
                }
                device.pressBack()
                metadataAction("Title").click()
                clickMetadataMode("Title", "Remove")
                assertTrue("Remove retained a Set editor", device.wait(Until.gone(By.desc("Title metadata value")), 5_000))
                metadataAction("Title").click()
                clickMetadataMode("Title", "Keep original")
                assertTrue("Keep original retained a Set editor", device.wait(Until.gone(By.desc("Title metadata value")), 5_000))
                metadataAction("Title").click()
                clickMetadataMode("Title", "Set")
                val expectedTitle = "Velmux controlled video title"
                reachableWorkspaceField("Title metadata value").let { field ->
                    assertEquals("Metadata mode changes discarded the inactive Set draft", "Discarded controlled title", field.text)
                    field.click(); field.text = expectedTitle
                }
                device.pressBack()
                clickText("Codec", exact = true)
                clickText("Automatic", exact = true)
                assertEquals("A selector change discarded the metadata draft", expectedTitle,
                    reachableWorkspaceField("Title metadata value").text)
                clickText("Codec", exact = true)
                clickText("H.264", exact = true)
                assertEquals("The restored codec discarded the metadata draft", expectedTitle,
                    reachableWorkspaceField("Title metadata value").text)
                capture("ui-video-metadata.png")
                clickText("Convert", exact = true)
                val accepted = awaitNewJob(before)
                acceptedId = accepted.id
                val frozen = acceptedRequestJson(accepted.id)
                val metadata = JSONObject(frozen).getJSONObject("plan").getJSONObject("config").getJSONArray("metadata_edits")
                assertEquals(1, metadata.length())
                assertEquals("Title", metadata.getJSONObject(0).getString("field"))
                assertEquals(expectedTitle, metadata.getJSONObject(0).getJSONObject("change").getJSONObject("Set").getString("value"))
                val completed = awaitJob(accepted.id)
                assertEquals("completed", completed.state)
                assertEquals("Processing changed the immutable metadata intent", frozen, acceptedRequestJson(accepted.id))
                val output = Uri.parse(requireNotNull(completed.outputLocator))
                retainOutput("physical-video-converted.mp4", output)
                verifyVideo(output)
                val metadataReader = MediaMetadataRetriever()
                try {
                    metadataReader.setDataSource(context, output)
                    assertEquals("The native platform reader did not observe the actual embedded title", expectedTitle,
                        metadataReader.extractMetadata(MediaMetadataRetriever.METADATA_KEY_TITLE))
                } finally { metadataReader.release() }
                assertEquals(sourceHash, hash(uri))
                assertTrue("The controlled picker flow discarded an unrelated job",
                    media.jobsNative().map { it.id }.toSet().containsAll(before))
            }
        } finally {
            acceptedId?.let { cleanupJob(it) }
            revoke(PICKER_VIDEO)
        }
    }

    @Test
    fun videoAudioCopyPreservesNativeDecodedSamplesAndRetainsDiagnosticMedia() {
        media.beginNative()
        val uri = grant("video.mp4")
        val originalHash = hash(uri)
        val source = media.inspectNative(uri.toString(), "video.mp4", true)
        var acceptedId: String? = null
        try {
            val configuration = media.defaultsNative(source.id, true).copy(
                format = OutputFormat.MP4, videoCodec = VideoCodec.H264, audioCodec = AudioCodec.COPY,
                fileName = "native-video-audio-copy-${UUID.randomUUID()}",
            )
            val accepted = media.submitNative(source.id, UUID.randomUUID().toString(), configuration)
            acceptedId = accepted.id
            val completed = awaitJob(accepted.id)
            assertEquals("completed", completed.state)
            val output = Uri.parse(requireNotNull(completed.outputLocator))
            retainOutput("physical-source-video.mp4", uri)
            retainOutput("physical-video-audio-copy.mp4", output)
            val originalPcm = decodeAudio(uri)
            val outputPcm = decodeAudio(output)
            retainEvidence("physical-source-audio-decoded.wav", pcmWave(originalPcm))
            retainEvidence("physical-output-audio-decoded.wav", pcmWave(outputPcm))
            assertEquals(originalHash, hash(uri))
            assertArrayEquals("Compatible copied AAC changed native decoded samples or padding", originalPcm, outputPcm)
            verifyTones(outputPcm)
        } finally {
            media.releaseNative(source.id)
            acceptedId?.let { cleanupJob(it) }
            revoke("video.mp4")
        }
    }

    @Test
    fun aviH264CopyReframesRealPacketsWithoutEncodingOrChangingTheOriginal() {
        media.beginNative()
        val uri = grant("video-pcm.mov")
        val sourceHash = hash(uri)
        val source = media.inspectNative(uri.toString(), "video-pcm.mov", true)
        var acceptedId: String? = null
        var outputInspectionId: String? = null
        try {
            val sourceAudio = source.info.streams.single { it.kind == uniffi.velmux_core.StreamKind.AUDIO }
            assertEquals("The controlled AVI copy source must avoid unrepresentable AAC priming", "pcm_f32le", sourceAudio.codec)
            val configuration = media.defaultsNative(source.id, true).copy(
                format = OutputFormat.AVI, videoCodec = VideoCodec.COPY, audioCodec = AudioCodec.COPY,
                fileName = "native-avi-copy-${UUID.randomUUID()}",
            )
            val accepted = media.submitNative(source.id, UUID.randomUUID().toString(), configuration)
            acceptedId = accepted.id
            val frozen = acceptedRequestJson(accepted.id)
            val plan = JSONObject(frozen).getJSONObject("plan")
            assertEquals("Copy", plan.getJSONObject("config").getString("video_codec"))
            assertEquals("Copy", plan.getJSONObject("config").getString("audio_codec"))
            val streamPlans = plan.getJSONArray("streams")
            assertEquals(2, streamPlans.length())
            for (index in 0 until streamPlans.length()) {
                assertTrue("A container framing change unnecessarily selected an encoder", streamPlans.getJSONObject(index).isNull("encoder"))
            }
            val completed = awaitJob(accepted.id)
            assertEquals("completed", completed.state)
            assertEquals("AVI copy changed immutable accepted intent", frozen, acceptedRequestJson(accepted.id))
            val output = Uri.parse(requireNotNull(completed.outputLocator))
            assertFalse("A new app-owned publication unexpectedly has a SAF grant", resolver.persistedUriPermissions.any { it.uri == output })
            val inspected = media.inspectNative(output.toString(), requireNotNull(completed.outputName), true)
            assertFalse("Reading our published output must not fabricate a document-grant receipt", resolver.persistedUriPermissions.any { it.uri == output })
            outputInspectionId = inspected.id
            assertEquals("avi", inspected.info.container)
            assertEquals(2, inspected.info.streams.size)
            val video = inspected.info.streams.single { it.kind == uniffi.velmux_core.StreamKind.VIDEO }
            val audio = inspected.info.streams.single { it.kind == uniffi.velmux_core.StreamKind.AUDIO }
            assertEquals("h264", video.codec)
            assertEquals("pcm_f32le", audio.codec)
            assertEquals(320u, requireNotNull(video.video).width)
            assertEquals(180u, requireNotNull(video.video).height)
            assertEquals(48_000u, requireNotNull(audio.audio).sampleRate)
            assertEquals(2u, requireNotNull(audio.audio).channels)
            assertEquals("AVI copy reduced the controlled floating-point PCM precision", 32u, requireNotNull(audio.audio).bitDepth)
            assertTrue("AVI copy lost the controlled media timeline", requireNotNull(inspected.durationUs) in 1_950_000L..2_100_000L)
            retainOutput("android-video-avi-source.mov", uri)
            retainOutput("android-video-avi-copy.avi", output)
            retainText("android-video-avi-copy-intent.json", frozen)
            assertEquals("AVI copy altered its user original", sourceHash, hash(uri))
        } finally {
            outputInspectionId?.let { media.releaseNative(it) }
            media.releaseNative(source.id)
            acceptedId?.let { cleanupJob(it) }
            revoke("video-pcm.mov")
        }
    }

    @Test
    fun publicFacadeAudioEncodingIsImmutableIdempotentAndIndependentlyDecoded() {
        media.beginNative()
        val uri = grant("stereo.wav")
        val beforeHash = hash(uri)
        val inspected = media.inspectNative(uri.toString(), "stereo.wav", false)
        val acceptedIds = mutableListOf<String>()
        try {
            val defaults = media.defaultsNative(inspected.id, false)
            val beforeInvalid = media.jobsNative().size
            try {
                media.submitNative(inspected.id, UUID.randomUUID().toString(), defaults.copy(sampleRate = 12_345u))
                fail("The core accepted an unsupported rate submitted without UI constraints")
            } catch (_: EngineException.Configuration) { }
            assertEquals(beforeInvalid, media.jobsNative().size)

            for ((format, codec) in listOf(OutputFormat.M4A to AudioCodec.AAC, OutputFormat.FLAC to AudioCodec.FLAC)) {
                val stem = "native-audio-${UUID.randomUUID()}"
                val configuration = defaults.copy(format = format, audioCodec = codec, fileName = stem)
                val facts = "Source: ${inspected.info}\nAccepted intent: $configuration\n"
                Log.i("VelmuxMediaVerification", facts.take(3000))
                retainText("audio-${format.name.lowercase()}-facts.txt", facts)
                val key = UUID.randomUUID().toString()
                val accepted = media.submitNative(inspected.id, key, configuration)
                acceptedIds.add(accepted.id)
                assertEquals(accepted.id, media.submitNative(inspected.id, key, configuration).id)
                try {
                    media.submitNative(inspected.id, key, configuration.copy(fileName = "changed-after-acceptance"))
                    fail("An accepted idempotency key was reused for a changed request")
                } catch (_: EngineException.Configuration) { }
                val completed = awaitJob(accepted.id)
                assertTrue(completed.fileName.startsWith(stem))
                val output = Uri.parse(requireNotNull(completed.outputLocator))
                val expectedMime = if (format == OutputFormat.M4A) "audio/mp4a-latm" else "audio/flac"
                val formats = tracks(output)
                assertEquals(1, formats.size)
                val extractedMime = formats.single().getString(MediaFormat.KEY_MIME)
                if (format == OutputFormat.FLAC) {
                    verifyFlacRepresentation(output)
                    // Android's FLAC extractor may decode during extraction and expose raw PCM.
                    assertTrue("Unexpected native FLAC track representation: $extractedMime",
                        extractedMime == "audio/flac" || extractedMime == "audio/raw")
                } else assertEquals(expectedMime, extractedMime)
                assertEquals(48_000, formats.single().getInteger(MediaFormat.KEY_SAMPLE_RATE))
                assertEquals(2, formats.single().getInteger(MediaFormat.KEY_CHANNEL_COUNT))
                assertDuration(formats.single())
                val decoded = decodeAudio(output)
                verifyTones(decoded)
                if (format == OutputFormat.FLAC) {
                    val originalPcm = instrumentation.context.assets.open("stereo.wav").use { wavPcm(it.readBytes()) }
                    assertArrayEquals("Lossless conversion changed the known source PCM samples", originalPcm, decoded)
                }
                retainOutput(if (format == OutputFormat.FLAC) "android-audio.flac" else "android-audio.m4a", output)
                assertEquals(1, media.jobsNative().count { it.id == accepted.id })
            }
            assertEquals(beforeHash, hash(uri))
        } finally {
            media.releaseNative(inspected.id)
            acceptedIds.forEach { cleanupJob(it) }
            revoke("stereo.wav")
        }
    }

    @Test
    fun audioReversalPreservesExactStereoSampleFramesAndImmutableIntent() {
        media.beginNative()
        val uri = grant("stereo.wav")
        val sourceHash = hash(uri)
        val source = media.inspectNative(uri.toString(), "stereo.wav", false)
        var acceptedId: String? = null
        try {
            val defaults = media.audioAdjustmentDefaults()
            assertFalse("Audio reversal must be opt-in", defaults.reverse)
            val base = media.defaultsNative(source.id, false).copy(
                format = OutputFormat.FLAC, audioCodec = AudioCodec.FLAC,
                fileName = "native-reversed-${UUID.randomUUID()}",
            )
            val limits = requireNotNull(media.configurationChoices(source.id, base).audioAdjustmentLimits)
            assertTrue("The known stereo source must support actual reversal", limits.reverseAvailable)
            val original = decodeAudio(uri)
            assertEquals("The controlled original must have exactly 96,000 stereo PCM16 frames", 384_000, original.size)
            val frameBytes = 4
            val frames = original.size / frameBytes
            val expected = ByteArray(original.size)
            for (frame in 0 until frames) {
                val start = (frames - frame - 1) * frameBytes
                original.copyInto(expected, frame * frameBytes, start, start + frameBytes)
            }
            assertFalse("The manufactured sample sequence must distinguish forward and reverse order", original.contentEquals(expected))
            val config = base.copy(audioAdjustments = defaults.copy(reverse = true))
            val accepted = media.submitNative(source.id, UUID.randomUUID().toString(), config)
            acceptedId = accepted.id
            val frozen = acceptedRequestJson(accepted.id)
            assertTrue(JSONObject(frozen).getJSONObject("plan").getJSONObject("config")
                .getJSONObject("audio_adjustments").getBoolean("reverse"))
            val completed = awaitJob(accepted.id)
            assertEquals("completed", completed.state)
            assertEquals("Reversal changed immutable accepted intent", frozen, acceptedRequestJson(accepted.id))
            val output = Uri.parse(requireNotNull(completed.outputLocator))
            verifyFlacRepresentation(output)
            val track = tracks(output).single()
            assertEquals(48_000, track.getInteger(MediaFormat.KEY_SAMPLE_RATE))
            assertEquals(2, track.getInteger(MediaFormat.KEY_CHANNEL_COUNT))
            assertDuration(track)
            val actual = decodeAudio(output)
            assertArrayEquals("Reversal must reverse complete sample frames without swapping channels or reducing precision", expected, actual)
            retainOutput("android-audio-reversed.flac", output)
            retainEvidence("android-audio-reverse-source-decoded.wav", pcmWave(original))
            retainEvidence("android-audio-reverse-output-decoded.wav", pcmWave(actual))
            retainText("android-audio-reverse-facts.txt",
                "Actual native PCM16 stereo at 48,000 Hz: $frames frames; every output frame equals the corresponding original frame in reverse order. Channel tuples and source bytes are preserved.\n$track")
            assertEquals("Reversal altered its user original", sourceHash, hash(uri))
        } finally {
            media.releaseNative(source.id)
            acceptedId?.let { cleanupJob(it) }
            revoke("stereo.wav")
        }
    }

    @Test
    fun audioGainAndFadesTransformSamplesWithoutChangingTheirTimeline() {
        media.beginNative()
        val uri = grant("stereo.wav")
        val beforeHash = hash(uri)
        val source = media.inspectNative(uri.toString(), "stereo.wav", false)
        var acceptedId: String? = null
        try {
            val configuration = media.defaultsNative(source.id, false).copy(
                format = OutputFormat.WAV, audioCodec = AudioCodec.PCM,
                fileName = "native-adjustments-${UUID.randomUUID()}",
                audioAdjustments = media.audioAdjustmentDefaults().copy(gainCentidb = -602, fadeInUs = 500_000uL, fadeOutUs = 500_000uL),
            )
            try {
                media.submitNative(source.id, UUID.randomUUID().toString(), configuration.copy(
                    audioAdjustments = media.audioAdjustmentDefaults().copy(gainCentidb = 2401)))
                fail("Rust accepted an invalid gain submitted without UI constraints")
            } catch (_: EngineException.Configuration) { }
            val accepted = media.submitNative(source.id, UUID.randomUUID().toString(), configuration)
            acceptedId = accepted.id
            val completed = awaitJob(accepted.id)
            val output = Uri.parse(requireNotNull(completed.outputLocator))
            val actual = ByteBuffer.wrap(decodeAudio(output)).order(ByteOrder.LITTLE_ENDIAN)
            val original = ByteBuffer.wrap(instrumentation.context.assets.open("stereo.wav").use { wavPcm(it.readBytes()) }).order(ByteOrder.LITTLE_ENDIAN)
            assertEquals("Sample-domain adjustments changed duration or channels", original.remaining(), actual.remaining())
            var sample = 0
            while (original.hasRemaining()) {
                val frame = sample / 2
                val envelope = minOf(1.0, frame / 24_000.0, (96_000 - frame) / 24_000.0)
                val expected = original.short * Math.pow(10.0, -6.02 / 20.0) * envelope
                assertEquals("Gain/fade sample $sample differs from its independently calculated envelope", expected, actual.short.toDouble(), 2.0)
                sample++
            }
            assertEquals(192_000, sample)
            assertEquals(beforeHash, hash(uri))
        } finally {
            media.releaseNative(source.id)
            acceptedId?.let { cleanupJob(it) }
            revoke("stereo.wav")
        }
    }

    @Test
    fun audioSpeedChangesRealSamplesAndPreservesOrChangesPitchAsRequested() {
        media.beginNative()
        val uri = grant("stereo.wav")
        val sourceHash = hash(uri)
        val source = media.inspectNative(uri.toString(), "stereo.wav", false)
        val acceptedIds = mutableListOf<String>()
        try {
            val defaults = media.audioAdjustmentDefaults()
            assertEquals(1000u, defaults.speedMilli)
            assertTrue("Audio speed must preserve pitch by default", defaults.preservePitch)
            val base = media.defaultsNative(source.id, false).copy(format = OutputFormat.WAV, audioCodec = AudioCodec.PCM)
            val beforeInvalid = media.jobsNative().map { it.id }.toSet()
            try {
                media.submitNative(source.id, UUID.randomUUID().toString(), base.copy(
                    audioAdjustments = defaults.copy(speedMilli = 499u)))
                fail("Rust accepted an out-of-range speed submitted without UI restrictions")
            } catch (_: EngineException.Configuration) { }
            assertEquals(beforeInvalid, media.jobsNative().map { it.id }.toSet())
            for ((speed, preservePitch) in listOf(2000u to true, 2000u to false, 500u to true)) {
                val name = "android-audio-speed-$speed-${if (preservePitch) "preserved" else "shifted"}.wav"
                val configuration = base.copy(fileName = "native-speed-${UUID.randomUUID()}",
                    audioAdjustments = defaults.copy(speedMilli = speed, preservePitch = preservePitch))
                val accepted = media.submitNative(source.id, UUID.randomUUID().toString(), configuration)
                acceptedIds += accepted.id
                val frozen = acceptedRequestJson(accepted.id)
                val completed = awaitJob(accepted.id)
                assertEquals("completed", completed.state)
                assertEquals("Speed processing changed immutable accepted intent", frozen, acceptedRequestJson(accepted.id))
                val output = Uri.parse(requireNotNull(completed.outputLocator))
                val track = tracks(output).single()
                assertEquals("audio/raw", track.getString(MediaFormat.KEY_MIME))
                assertEquals(48_000, track.getInteger(MediaFormat.KEY_SAMPLE_RATE))
                assertEquals(2, track.getInteger(MediaFormat.KEY_CHANNEL_COUNT))
                val pcm = decodeAudio(output)
                assertEquals("Decoded audio did not contain complete stereo PCM16 frames", 0, pcm.size % 4)
                val frames = pcm.size / 4
                val expectedFrames = (96_000uL * 1000uL / speed.toULong()).toInt()
                // atempo is a windowed time-domain algorithm; asetrate with
                // exact-ratio resampling preserves the expected sample count.
                // FFmpeg 7.1.5 uses 2048-sample windows at 48 kHz. Bound
                // approximate tempo duration by two windows, and verify the
                // independent tone frequencies as well as actual frame counts.
                val frameTolerance = if (preservePitch) 4096 else 1
                assertTrue("Speed $speed produced $frames frames instead of approximately $expectedFrames",
                    abs(frames - expectedFrames) <= frameTolerance)
                val expectedDurationUs = 2_000_000L * 1000 / speed.toLong()
                assertTrue("The WAV timeline disagrees with the accepted speed",
                    track.containsKey(MediaFormat.KEY_DURATION) &&
                        abs(track.getLong(MediaFormat.KEY_DURATION) - expectedDurationUs) <= if (preservePitch) 85_334 else 1_000)
                val ratio = if (preservePitch) 1.0 else speed.toDouble() / 1000
                verifySpeedTones(pcm, 440.0 * ratio, 660.0 * ratio)
                val facts = "Actual native decoded PCM16 stereo at 48,000 Hz: $frames frames; speedMilli=$speed; preservePitch=$preservePitch; expectedFrames=$expectedFrames.\n$track"
                Log.i("VelmuxMediaVerification", facts)
                retainText(name.removeSuffix(".wav") + "-facts.txt", facts)
                retainOutput(name, output)
                assertEquals("Speed conversion altered its user original", sourceHash, hash(uri))
            }
        } finally {
            media.releaseNative(source.id)
            acceptedIds.forEach { cleanupJob(it) }
            revoke("stereo.wav")
        }
    }

    @Test
    fun audioLoudnessNormalizationChangesRealPcmAndPreservesItsTracksAndTimeline() {
        media.beginNative()
        val uri = grant("stereo.wav")
        val sourceHash = hash(uri)
        val source = media.inspectNative(uri.toString(), "stereo.wav", false)
        var acceptedId: String? = null
        try {
            val defaults = media.audioAdjustmentDefaults()
            assertFalse("Loudness normalization must be opt-in", defaults.normalizeLoudness)
            val configuration = media.defaultsNative(source.id, false).copy(
                format = OutputFormat.WAV, audioCodec = AudioCodec.PCM,
                fileName = "native-normalized-${UUID.randomUUID()}",
                audioAdjustments = defaults.copy(normalizeLoudness = true),
            )
            val accepted = media.submitNative(source.id, UUID.randomUUID().toString(), configuration)
            acceptedId = accepted.id
            val frozen = acceptedRequestJson(accepted.id)
            assertTrue(JSONObject(frozen).getJSONObject("plan").getJSONObject("config")
                .getJSONObject("audio_adjustments").getBoolean("normalize_loudness"))
            val completed = awaitJob(accepted.id)
            assertEquals("completed", completed.state)
            assertEquals("Normalization changed immutable accepted intent", frozen, acceptedRequestJson(accepted.id))
            val output = Uri.parse(requireNotNull(completed.outputLocator))
            val track = tracks(output).single()
            assertEquals("audio/raw", track.getString(MediaFormat.KEY_MIME))
            assertEquals(48_000, track.getInteger(MediaFormat.KEY_SAMPLE_RATE))
            assertEquals(2, track.getInteger(MediaFormat.KEY_CHANNEL_COUNT))
            assertDuration(track)
            val actual = decodeAudio(output)
            val original = instrumentation.context.assets.open("stereo.wav").use { wavPcm(it.readBytes()) }
            assertEquals("Normalization changed the known 96,000-frame stereo timeline", 384_000, actual.size)
            assertEquals(original.size, actual.size)
            verifyTones(actual)
            fun rms(bytes: ByteArray): Double {
                val samples = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN).asShortBuffer()
                val count = samples.remaining()
                var squares = 0.0
                while (samples.hasRemaining()) {
                    val sample = samples.get().toDouble() / 32768
                    squares += sample * sample
                }
                return sqrt(squares / count)
            }
            val sourceRms = rms(original)
            val outputRms = rms(actual)
            assertTrue("Normalization did not apply the expected gain to the known tones", outputRms >= sourceRms * 1.08)
            assertTrue("The normalized fixture's actual sample amplitude is unexpected", outputRms in 0.115..0.130)
            val samples = ByteBuffer.wrap(actual).order(ByteOrder.LITTLE_ENDIAN).asShortBuffer()
            var peak = 0
            while (samples.hasRemaining()) peak = maxOf(peak, abs(samples.get().toInt()))
            assertTrue("Normalization produced an implausible sample peak for the known tones", peak / 32768.0 < 0.3)
            retainOutput("android-audio-normalized.wav", output)
            retainText("android-audio-normalized-facts.txt",
                "Actual native PCM16 stereo at 48,000 Hz: 96,000 frames; source RMS=$sourceRms; normalized RMS=$outputRms; sample peak=${peak / 32768.0}. This sample check does not claim final LUFS or intersample true-peak accuracy.\n$track")
            assertEquals("Normalization altered its user original", sourceHash, hash(uri))
        } finally {
            media.releaseNative(source.id)
            acceptedId?.let { cleanupJob(it) }
            revoke("stereo.wav")
        }
    }

    @Test
    fun embeddedAudioEditorPreservesOrderAndPublishesExplicitVideoOnlyComposition() {
        media.beginNative()
        val before = media.jobsNative().map { it.id }.toSet()
        val uri = grant("audio-tracks.mkv")
        val sourceHash = hash(uri)
        revoke("audio-tracks.mkv")
        try {
            ActivityScenario.launch(MainActivity::class.java).use {
                awaitText("Video Converter", exact = true)
                clickText("Video Converter", exact = true)
                chooseDocument("audio-tracks.mkv")
                awaitText("Convert", exact = true)
                clickText("Audio tracks", exact = true)
                assertTrue(device.wait(Until.hasObject(By.desc("Source audio track 1")), 10_000))
                assertTrue(requireNotNull(checkableControl("Source audio track 1")).isChecked)
                assertTrue(requireNotNull(checkableControl("Source audio track 2")).isChecked)
                requireNotNull(device.findObject(By.desc("Move Source audio track 2 up"))).click()
                device.waitForIdle(2_000)
                assertFalse("The first output track still permits moving up",
                    requireNotNull(device.findObject(By.desc("Move Source audio track 2 up"))).isEnabled)
                capture("ui-audio-tracks-reordered.png")
                device.pressBack()
                clickText("Audio tracks", exact = true)
                assertFalse("Back lost the selected output order",
                    requireNotNull(device.findObject(By.desc("Move Source audio track 2 up"))).isEnabled)
                requireNotNull(checkableControl("Source audio track 1")).click()
                assertFalse(requireNotNull(checkableControl("Source audio track 1")).isChecked)
                assertTrue(requireNotNull(checkableControl("Source audio track 2")).isChecked)
                clickText("Remove all", exact = true)
                awaitText("The output will have no audio tracks.", exact = true)
                capture("ui-audio-tracks-empty.png")
                device.pressBack()
                clickText("Format", exact = true)
                clickText("MP4", exact = true)
                clickText("Convert", exact = true)
                val submitted = awaitNewJob(before)
                val frozen = acceptedRequestJson(submitted.id)
                val configuration = JSONObject(frozen).getJSONObject("plan").getJSONObject("config")
                assertEquals(0, configuration.getJSONArray("video_audio_tracks").length())
                val completed = awaitJob(submitted.id)
                assertEquals("completed", completed.state)
                assertEquals(frozen, acceptedRequestJson(submitted.id))
                val output = Uri.parse(requireNotNull(completed.outputLocator))
                val actual = tracks(output)
                assertEquals("Explicit removal retained an audio stream", 1, actual.size)
                assertEquals("video/avc", actual.single().getString(MediaFormat.KEY_MIME))
                assertTrue(actual.single().getLong(MediaFormat.KEY_DURATION) in 1_950_000..2_100_000)
                retainOutput("android-video-no-audio.mp4", output)
                retainText("android-video-no-audio-intent.json", frozen)
                assertEquals("Audio selection changed the user original", sourceHash, hash(uri))
            }
        } finally {
            cleanupNewJobs(before)
            revoke("audio-tracks.mkv")
        }
    }

    @Test
    fun reorderedEmbeddedAudioSurvivesAcceptanceAndRealNativePublication() {
        media.beginNative()
        val uri = grant("audio-tracks.mkv")
        val sourceHash = hash(uri)
        val source = media.inspectNative(uri.toString(), "audio-tracks.mkv", true)
        var acceptedId: String? = null
        try {
            val original = media.defaultVideoAudioTracks(source.id)
            assertEquals(2, original.size)
            val configuration = media.defaultsNative(source.id, true).copy(
                format = OutputFormat.MATROSKA, videoCodec = VideoCodec.COPY, audioCodec = AudioCodec.COPY,
                videoAudioTracks = original.reversed(), fileName = "native-track-order-${UUID.randomUUID()}",
            )
            val accepted = media.submitNative(source.id, UUID.randomUUID().toString(), configuration)
            acceptedId = accepted.id
            val frozen = acceptedRequestJson(accepted.id)
            val stored = JSONObject(frozen).getJSONObject("plan").getJSONObject("config").getJSONArray("video_audio_tracks")
            assertEquals(original[1].trackId, stored.getJSONObject(0).getString("track_id"))
            assertEquals(original[0].trackId, stored.getJSONObject(1).getString("track_id"))
            val completed = awaitJob(accepted.id)
            assertEquals("completed", completed.state)
            assertEquals(frozen, acceptedRequestJson(accepted.id))
            retainOutput("android-video-audio-reordered.mkv", Uri.parse(requireNotNull(completed.outputLocator)))
            retainText("android-video-audio-reordered-intent.json", frozen)
            assertEquals(sourceHash, hash(uri))
        } finally {
            media.releaseNative(source.id)
            acceptedId?.let { cleanupJob(it) }
            revoke("audio-tracks.mkv")
        }
    }

    @Test
    fun videoRotationAndFlipBakeTheRequestedCornerPositionsIntoRealFrames() {
        media.beginNative()
        val uri = grant("orientation-grid.mp4")
        val sourceHash = hash(uri)
        val source = media.inspectNative(uri.toString(), "orientation-grid.mp4", true)
        var acceptedId: String? = null
        try {
            val defaults = media.videoAdjustmentDefaults()
            assertEquals(VideoRotation.ZERO, defaults.rotation)
            assertFalse(defaults.horizontalFlip)
            assertFalse(defaults.verticalFlip)
            val adjustments = defaults.copy(rotation = VideoRotation.CLOCKWISE90, horizontalFlip = true)
            val configuration = media.defaultsNative(source.id, true).copy(
                format = OutputFormat.MP4, videoCodec = VideoCodec.H264,
                fileName = "native-video-adjustments-${UUID.randomUUID()}", videoAdjustments = adjustments,
            )
            val beforeInvalid = media.jobsNative().map { it.id }.toSet()
            try {
                media.submitNative(source.id, UUID.randomUUID().toString(), configuration.copy(videoCodec = VideoCodec.COPY))
                fail("Rust accepted stream copying with an active pixel transformation")
            } catch (_: EngineException.Configuration) { }
            assertEquals(beforeInvalid, media.jobsNative().map { it.id }.toSet())
            verifyGridCorners(uri, 160, 96, listOf(Color.RED, Color.GREEN, Color.BLUE, Color.YELLOW))
            val accepted = media.submitNative(source.id, UUID.randomUUID().toString(), configuration)
            acceptedId = accepted.id
            val frozen = acceptedRequestJson(accepted.id)
            val stored = JSONObject(frozen).getJSONObject("plan").getJSONObject("config").getJSONObject("video_adjustments")
            assertEquals("Clockwise90", stored.getString("rotation"))
            assertTrue(stored.getBoolean("horizontal_flip"))
            assertFalse(stored.getBoolean("vertical_flip"))
            val completed = awaitJob(accepted.id)
            assertEquals("completed", completed.state)
            assertEquals("Processing changed immutable video adjustment intent", frozen, acceptedRequestJson(accepted.id))
            val output = Uri.parse(requireNotNull(completed.outputLocator))
            val track = tracks(output).single()
            assertEquals("video/avc", track.getString(MediaFormat.KEY_MIME))
            assertEquals("Rotation must change coded geometry, not only a display matrix", 96, track.getInteger(MediaFormat.KEY_WIDTH))
            assertEquals(160, track.getInteger(MediaFormat.KEY_HEIGHT))
            assertTrue("Rotation/flip changed the one-second source timeline", track.containsKey(MediaFormat.KEY_DURATION) &&
                track.getLong(MediaFormat.KEY_DURATION) in 950_000..1_050_000)
            // Clockwise90 followed by a displayed horizontal flip maps the
            // original quadrants to red/blue/lime/yellow in raster order.
            verifyGridCorners(output, 96, 160, listOf(Color.RED, Color.BLUE, Color.GREEN, Color.YELLOW))
            retainText("android-video-adjusted-facts.txt", "Native decoded corner identities and physical 96×160 raster verified.\n$stored\n$track")
            retainOutput("android-video-adjusted.mp4", output)
            assertEquals("Video adjustments altered their user original", sourceHash, hash(uri))
        } finally {
            media.releaseNative(source.id)
            acceptedId?.let { cleanupJob(it) }
            revoke("orientation-grid.mp4")
        }
    }

    @Test
    fun silenceRemovalShortensRealAudioAndRetainsActivityInEitherSourceChannel() {
        media.beginNative()
        val uri = grant("silence-channels.wav")
        val sourceHash = hash(uri)
        val source = media.inspectNative(uri.toString(), "silence-channels.wav", false)
        var acceptedId: String? = null
        try {
            val defaults = media.audioAdjustmentDefaults()
            assertNull("Silence removal must be opt-in", defaults.silenceRemoval)
            val base = media.defaultsNative(source.id, false).copy(format = OutputFormat.WAV, audioCodec = AudioCodec.PCM)
            val limits = requireNotNull(media.configurationChoices(source.id, base).audioAdjustmentLimits?.silenceRemoval) {
                "The actual native build does not expose its required silence-removal filter"
            }
            val beforeInvalid = media.jobsNative().map { it.id }.toSet()
            try {
                media.submitNative(source.id, UUID.randomUUID().toString(), base.copy(audioAdjustments = defaults.copy(
                    silenceRemoval = limits.defaultSettings.copy(thresholdCentidb = limits.maximumThresholdCentidb + 1))))
                fail("Rust accepted an invalid silence threshold submitted without UI restrictions")
            } catch (_: EngineException.Configuration) { }
            assertEquals(beforeInvalid, media.jobsNative().map { it.id }.toSet())
            val configuration = base.copy(fileName = "native-silence-${UUID.randomUUID()}",
                audioAdjustments = defaults.copy(silenceRemoval = limits.defaultSettings))
            val accepted = media.submitNative(source.id, UUID.randomUUID().toString(), configuration)
            acceptedId = accepted.id
            val frozen = acceptedRequestJson(accepted.id)
            val settings = JSONObject(frozen).getJSONObject("plan").getJSONObject("config")
                .getJSONObject("audio_adjustments").getJSONObject("silence_removal")
            assertEquals(limits.defaultSettings.thresholdCentidb, settings.getInt("threshold_centidb"))
            assertEquals(limits.defaultSettings.pauseUs.toLong(), settings.getLong("pause_us"))
            val completed = awaitJob(accepted.id)
            assertEquals("completed", completed.state)
            assertEquals("Silence processing changed immutable accepted intent", frozen, acceptedRequestJson(accepted.id))
            val output = Uri.parse(requireNotNull(completed.outputLocator))
            val track = tracks(output).single()
            assertEquals("audio/raw", track.getString(MediaFormat.KEY_MIME))
            assertEquals(48_000, track.getInteger(MediaFormat.KEY_SAMPLE_RATE))
            assertEquals(2, track.getInteger(MediaFormat.KEY_CHANNEL_COUNT))
            val pcm = decodeAudio(output)
            assertEquals(0, pcm.size % 4)
            val frames = pcm.size / 4
            // Independent maintained-filter experiments bound the detector's
            // window/padding result; this is not a promise of sample-exact cuts.
            assertTrue("The four-second fixture was not shortened as required: $frames frames", frames in 124_800..128_160)
            assertTrue("Published timing differs from the actual shortened samples",
                track.containsKey(MediaFormat.KEY_DURATION) && track.getLong(MediaFormat.KEY_DURATION) in 2_600_000..2_670_000)
            val samples = ShortArray(pcm.size / 2)
            ByteBuffer.wrap(pcm).order(ByteOrder.LITTLE_ENDIAN).asShortBuffer().get(samples)
            val window = 12_000
            var stereoStart = -1
            var stereoEnergy = -1.0
            var rightOnlyStart = -1
            var rightEnergy = -1.0
            for (start in 0..frames - window step window / 2) {
                var left = 0.0
                var right = 0.0
                for (frame in start until start + window) {
                    val l = samples[frame * 2].toDouble()
                    val r = samples[frame * 2 + 1].toDouble()
                    left += l * l; right += r * r
                }
                if (left / window > 1_000_000 && right / window > 1_000_000 && left > stereoEnergy) {
                    stereoStart = start; stereoEnergy = left
                }
                if (left / window <= 1 && right / window > 1_000_000 && right > rightEnergy) {
                    rightOnlyStart = start; rightEnergy = right
                }
            }
            assertTrue("Silence removal discarded the original stereo region", stereoStart >= 0)
            assertTrue("Silence removal discarded audio present only in the right source channel", rightOnlyStart >= 0)
            fun assertTone(start: Int, channel: Int, expected: Double) {
                var crossings = 0
                var previous = samples[start * 2 + channel].toInt()
                for (frame in start + 1 until start + window) {
                    val current = samples[frame * 2 + channel].toInt()
                    if (previous <= 0 && current > 0) crossings += 1
                    previous = current
                }
                val frequency = crossings * 48_000.0 / (window - 1)
                assertTrue("Retained channel $channel expected $expected Hz but contained $frequency Hz", abs(frequency - expected) < 8)
            }
            assertTone(stereoStart, 0, 440.0)
            assertTone(stereoStart, 1, 660.0)
            assertTone(rightOnlyStart, 1, 660.0)
            val facts = "Actual shortened PCM16 stereo at 48,000 Hz: $frames frames; retained stereo 440/660 Hz and right-only 660 Hz windows.\n$settings\n$track"
            Log.i("VelmuxMediaVerification", facts)
            retainText("android-audio-silence-facts.txt", facts)
            retainOutput("android-audio-silence.wav", output)
            assertEquals("Silence removal altered its user original", sourceHash, hash(uri))
        } finally {
            media.releaseNative(source.id)
            acceptedId?.let { cleanupJob(it) }
            revoke("silence-channels.wav")
        }
    }

    @Test
    fun waveformUsesDecodedAllChannelSamplesWithoutCreatingJobsOrChangingTheSource() {
        media.beginNative()
        val before = media.jobsNative().map { it.id }.toSet()
        val uri = grant("silence-channels.wav")
        val original = hash(uri)
        val source = media.inspectNative(uri.toString(), "silence-channels.wav", false)
        try {
            val stream = source.info.streams.single { it.kind == uniffi.velmux_core.StreamKind.AUDIO }
            val waveform = media.waveformNative(source.id, stream.id)
            assertEquals(source.id, waveform.sourceId)
            assertEquals(stream.id, waveform.streamId)
            assertEquals(4_000_000uL, waveform.durationUs)
            assertTrue(waveform.bins.isNotEmpty() && waveform.bins.size <= 512)
            var end = 0uL
            for (bin in waveform.bins) {
                assertEquals("Waveform presentation bins must be contiguous", end, bin.startUs)
                assertTrue(bin.durationUs > 0uL && bin.peakAmplitude.isFinite() && bin.rmsAmplitude.isFinite())
                assertTrue(bin.peakAmplitude >= bin.rmsAmplitude && bin.rmsAmplitude >= 0)
                end = bin.startUs + bin.durationUs
            }
            assertEquals(waveform.durationUs, end)
            fun interior(start: ULong, finish: ULong) = waveform.bins.filter {
                it.startUs >= start && it.startUs + it.durationUs <= finish
            }.also { assertTrue("A source region is absent from the waveform", it.isNotEmpty()) }
            for ((start, finish) in listOf(50_000uL to 450_000uL, 1_550_000uL to 2_450_000uL, 3_550_000uL to 3_950_000uL)) {
                assertTrue("Silent samples must remain actual zero-height waveform regions",
                    interior(start, finish).all { it.peakAmplitude == 0.0 && it.rmsAmplitude == 0.0 })
            }
            assertTrue(interior(600_000uL, 1_400_000uL).all {
                it.peakAmplitude in 0.149..0.151 && it.rmsAmplitude in 0.09..0.12
            })
            assertTrue("Right-only audio must not vanish from an all-channel waveform",
                interior(2_600_000uL, 3_400_000uL).all {
                    it.peakAmplitude in 0.149..0.151 && it.rmsAmplitude in 0.065..0.085
                })
            val rms = kotlin.math.sqrt(waveform.bins.sumOf {
                it.rmsAmplitude * it.rmsAmplitude * it.durationUs.toDouble()
            } / waveform.durationUs.toDouble())
            assertTrue("Decoded whole-source energy differs from the manufactured samples: $rms", abs(rms - 0.06495) < 0.0002)
            assertEquals(before, media.jobsNative().map { it.id }.toSet())
            assertEquals("Waveform analysis changed its user original", original, hash(uri))
            retainText("android-source-waveform-facts.txt", "Decoded duration=${waveform.durationUs}us, bins=${waveform.bins.size}, all-channel RMS=$rms; exact silent regions and right-only activity verified. Source unchanged; no job created.")
        } finally {
            media.releaseNative(source.id)
            revoke("silence-channels.wav")
        }
    }

    @Test
    fun coreInspectionReferencesOwnDurableAccessUntilLastRelease() {
        media.beginNative()
        val uri = grantTransient("video-large.mp4")
        val original = hash(uri)
        val first = media.inspectNative(uri.toString(), "video-large.mp4", true)
        var secondId: String? = null
        fun hasRead() = resolver.persistedUriPermissions.any { it.uri == uri && it.isReadPermission }
        try {
            val second = media.inspectNative(uri.toString(), "video-large.mp4", true)
            secondId = second.id
            assertTrue("The first core reference did not acquire durable access", hasRead())
            media.releaseNative(first.id)
            assertTrue("A remaining live inspection lost source access", hasRead())
            assertEquals(original, hash(uri))
            media.releaseNative(second.id)
            waitUntil("The last released inspection retained its document permission", 5_000) { !hasRead() }
            // The original still exists and can be granted again; cleanup changed only permission.
            grantTransient("video-large.mp4")
            assertEquals(original, hash(uri))
        } finally {
            runCatching { media.releaseNative(first.id) }
            secondId?.let { id -> runCatching { media.releaseNative(id) } }
            revoke("video-large.mp4")
        }
    }

    @androidx.annotation.OptIn(UnstableApi::class)
    @Test
    fun media3PreparesRendersAndSeeksTheRealProviderSource() {
        val uri = grant("video.mp4")
        val ready = CountDownLatch(1)
        val rendered = CountDownLatch(1)
        val sought = CountDownLatch(1)
        val failure = AtomicReference<PlaybackException?>(null)
        val seeking = AtomicBoolean(false)
        var player: ExoPlayer? = null
        try {
            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                scenario.onActivity { activity ->
                    activity.window.addFlags(android.view.WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                    player = ExoPlayer.Builder(activity).build().also { native ->
                        native.addListener(object : Player.Listener {
                            override fun onPlaybackStateChanged(playbackState: Int) {
                                if (playbackState == Player.STATE_READY) ready.countDown()
                            }
                            override fun onRenderedFirstFrame() { rendered.countDown() }
                            override fun onPlayerError(error: PlaybackException) {
                                failure.set(error); ready.countDown(); rendered.countDown(); sought.countDown()
                            }
                        })
                        native.setVideoFrameMetadataListener { presentationTimeUs, _, _, _ ->
                            if (seeking.get() && presentationTimeUs in 900_000..1_500_000) sought.countDown()
                        }
                        activity.setContentView(PlayerView(activity).apply {
                            useController = true
                            controllerShowTimeoutMs = 0
                            this.player = native
                        })
                        native.setMediaItem(MediaItem.fromUri(uri))
                        native.prepare()
                    }
                }
                assertTrue("Media3 did not become ready", ready.await(30, TimeUnit.SECONDS))
                assertNull("Media3 failed to prepare the provider source", failure.get())
                assertTrue("No video frame was rendered", rendered.await(30, TimeUnit.SECONDS))
                assertNull("Media3 failed to render the provider source", failure.get())
                instrumentation.runOnMainSync {
                    val native = requireNotNull(player)
                    assertTrue(native.duration in 1_900..2_200)
                    seeking.set(true)
                    native.seekTo(1_000)
                }
                assertTrue("The player did not acknowledge an actual seek", sought.await(15, TimeUnit.SECONDS))
                assertNull(failure.get())
                instrumentation.runOnMainSync {
                    assertTrue(requireNotNull(player).currentPosition >= 900)
                    requireNotNull(player).play()
                }
                waitUntil("Playback did not advance after seeking", 15_000) {
                    var advanced = false
                    instrumentation.runOnMainSync { advanced = requireNotNull(player).currentPosition >= 1_200 }
                    advanced
                }
                instrumentation.runOnMainSync {
                    requireNotNull(player).pause()
                    assertFalse(requireNotNull(player).playWhenReady)
                }
                capture("ui-native-player-seek.png")
                instrumentation.runOnMainSync { player?.release(); player = null }
            }
        } finally {
            instrumentation.runOnMainSync { player?.release() }
            revoke("video.mp4")
        }
    }

    @androidx.annotation.OptIn(UnstableApi::class)
    private fun exerciseEmbeddedPlayerControls(scenario: ActivityScenario<MainActivity>, sourceName: String) {
        reachableText(sourceName, exact = true)
        var embedded: PlayerView? = null
        waitUntil("The converter's embedded player did not prepare", 30_000) {
            var prepared = false
            scenario.onActivity { activity ->
                embedded = findPlayerView(activity.window.decorView)
                prepared = embedded?.player?.playbackState == Player.STATE_READY
            }
            prepared
        }
        fun clickControl(description: String) {
            val controlBounds = Rect()
            var visible = false
            scenario.onActivity {
                val control = requireNotNull(embedded?.findViewById<View>(androidx.media3.ui.R.id.exo_play_pause))
                visible = control.getGlobalVisibleRect(controlBounds)
            }
            if (!visible) {
                val bounds = Rect()
                scenario.onActivity { assertTrue(requireNotNull(embedded).getGlobalVisibleRect(bounds)) }
                device.click(bounds.centerX(), bounds.centerY())
            }
            waitUntil("The embedded player did not expose its $description control", 3_000) {
                var matches = false
                scenario.onActivity {
                    val control = requireNotNull(embedded?.findViewById<View>(androidx.media3.ui.R.id.exo_play_pause))
                    matches = control.contentDescription?.toString() == description && control.getGlobalVisibleRect(controlBounds)
                }
                matches
            }
            // Read the actual native control's bounds without a slow complete
            // accessibility-tree traversal: this fixture is only two seconds.
            assertTrue(device.click(controlBounds.centerX(), controlBounds.centerY()))
        }
        try {
            clickControl("Play")
            waitUntil("Embedded playback did not advance after the real Play control", 10_000) {
                var advancing = false
                scenario.onActivity { advancing = requireNotNull(embedded?.player).currentPosition >= 150 }
                advancing
            }
            clickControl("Pause")
            waitUntil("The real Pause control did not pause playback", 3_000) {
                var paused = false
                scenario.onActivity { paused = !requireNotNull(embedded?.player).playWhenReady }
                paused
            }
            val frameTimestamp = AtomicLong(-1)
            val listener = VideoFrameMetadataListener { presentationTimeUs, _, _, _ -> frameTimestamp.set(presentationTimeUs) }
            var native: ExoPlayer? = null
            runCatching {
                UiScrollable(UiSelector().scrollable(true)).setMaxSearchSwipes(6)
                    .scrollIntoView(UiSelector().resourceIdMatches(".*:id/exo_progress"))
            }
            val timebar = Rect()
            scenario.onActivity {
                native = requireNotNull(embedded?.player) as ExoPlayer
                native?.setVideoFrameMetadataListener(listener)
                val progress = requireNotNull(embedded?.findViewById<View>(androidx.media3.ui.R.id.exo_progress))
                assertTrue("The native seek bar is not reachable in the workspace", progress.getGlobalVisibleRect(timebar))
                assertTrue(timebar.width() > 40 && timebar.height() > 0)
            }
            try {
                // Tap the actual native timebar; observing a decoded presentation
                // timestamp proves this is more than a displayed seek position.
                device.click(timebar.left + timebar.width() * 2 / 3, timebar.centerY())
                waitUntil("The embedded native seek control did not decode the requested interval", 10_000) {
                    frameTimestamp.get() in 900_000L..1_900_000L
                }
                scenario.onActivity { assertTrue(requireNotNull(embedded?.player).currentPosition in 900L..1_900L) }
                capture("ui-video-embedded-seek.png")
            } finally {
                scenario.onActivity { native?.clearVideoFrameMetadataListener(listener) }
            }
        } catch (error: Throwable) {
            runCatching { capture("failure-embedded-player.png") }
            throw error
        }
    }

    private fun exerciseCompressionWorkspace(before: Set<String>) = try {
        reachableText("Reduce File Size", exact = true)
        val reduce = requireNotNull(checkableControl("Reduce File Size")) {
            "The native Reduce File Size switch is not reachable"
        }
        capture("ui-compression-default-switch.png")
        assertTrue("Reduce File Size must expose an actual checkable switch", reduce.isCheckable)
        assertTrue("Reduce File Size must expose an enabled clickable control", reduce.isEnabled && reduce.isClickable)
        assertFalse("Reduce File Size must start disabled", reduce.isChecked)
        reduce.click()
        waitUntil("The compression switch did not acknowledge its change") {
            checkableControl("Reduce File Size")?.isChecked == true
        }
        openCompressionModeSheet()
        clickText("Target File Size", exact = true)
        waitUntil("The Compression sheet did not acknowledge Target File Size") {
            !hasOptionSheetHeading("Compression")
        }
        capture("ui-compression-target-workspace.png")
        waitUntil("An empty target left Convert enabled") {
            convertControl()?.isEnabled == false
        }
        assertEquals("An empty target created an accepted job", before, media.jobsNative().map { it.id }.toSet())
        val target = reachableWorkspaceField("Target file size")
        target.text = "0"
        waitUntil("The target field did not acknowledge the invalid edit") {
            labeledEditText("Target file size")?.text == "0"
        }
        waitUntil("An invalid target left Convert enabled") {
            convertControl()?.isEnabled == false
        }
        // This is a rejected editing draft, not a failed accepted job. Ordinary
        // interaction must remain available so the user can choose a preset.
        assertEquals("An invalid target created an accepted job", before, media.jobsNative().map { it.id }.toSet())
        capture("ui-compression-invalid-target.png")
        openCompressionModeSheet()
        clickText("Balanced Quality", exact = true)
        waitUntil("The Compression sheet did not acknowledge Balanced Quality") {
            !hasOptionSheetHeading("Compression")
        }
        waitUntil("Choosing a valid preset did not restore Convert") {
            convertControl()?.let { it.isEnabled && it.isClickable } == true
        }
        assertEquals("Editing compression unexpectedly submitted a job", before, media.jobsNative().map { it.id }.toSet())
        capture("ui-compression-balanced.png")
        // The caller now submits this actual UI-selected preset and performs
        // the existing independent video/audio decode and source-protection checks.
    } catch (failure: Throwable) {
        runCatching { capture("failure-compression-workspace.png") }
        throw failure
    }

    private fun exerciseInvalidOutputName(before: Set<String>) {
        reachableText("Output name", exact = true)
        val field = requireNotNull(device.findObjects(By.clazz("android.widget.EditText"))
            .firstOrNull { it.text.isNotBlank() && it.text.toIntOrNull() == null }) {
            "The output name field is not reachable"
        }
        val validName = field.text
        field.text = "../invalid-output"
        clickText("Convert", exact = true)
        awaitText("Conversion was not accepted", exact = true)
        awaitText("Use a filename")
        assertTrue("The shared alert exposed generated binding field labels",
            device.hasObject(By.text("Use a filename of 1–180 bytes without path separators or control characters.")))
        assertEquals("Rejected configuration created a job", before, media.jobsNative().map { it.id }.toSet())
        capture("ui-invalid-output-alert.png")
        clickText("OK", exact = true)
        assertFalse("The dismissed error remained visible", device.hasObject(By.text("Conversion was not accepted")))
        reachableText("Output name", exact = true)
        requireNotNull(device.findObject(By.clazz("android.widget.EditText").text("../invalid-output"))).text = validName
        awaitText("Convert", exact = true)
    }

    private fun findPlayerView(view: View): PlayerView? {
        if (view is PlayerView) return view
        if (view is ViewGroup) for (index in 0 until view.childCount) {
            findPlayerView(view.getChildAt(index))?.let { return it }
        }
        return null
    }

    private fun exerciseResponsiveWorkspace(sourceName: String) {
        val originalFontScale = device.executeShellCommand("settings get system font_scale").trim().toFloatOrNull()
            ?.takeIf { it.isFinite() && it > 0 }?.toString() ?: "1.0"
        val originalRotation = device.executeShellCommand("settings get system user_rotation").trim().toIntOrNull() ?: 0
        val originalAutoRotation = device.executeShellCommand("settings get system accelerometer_rotation").trim().toIntOrNull() ?: 0
        var phase = "landscape"
        try {
            device.setOrientationLeft()
            waitUntil("The emulator did not enter landscape", 10_000) { device.displayWidth > device.displayHeight }
            awaitText("Convert", exact = true)
            reachableText(sourceName, exact = true)
            capture("ui-video-landscape.png")
            clickText("Codec")
            awaitText("H.264")
            clickText("H.264")
            assertTrue("Convert became unreachable in landscape", device.hasObject(By.text("Convert")))
            device.setOrientationNatural()
            waitUntil("The emulator did not return to portrait", 10_000) { device.displayHeight > device.displayWidth }
            phase = "large-font"
            device.executeShellCommand("settings put system font_scale 1.3")
            waitUntil("The emulator did not apply 1.3 font scale", 10_000) { abs(context.resources.configuration.fontScale - 1.3f) < 0.01f }
            awaitText("Convert", exact = true)
            reachableText(sourceName, exact = true)
            capture("ui-video-large-font.png")
            clickText("Format")
            awaitText("MP4", exact = true)
            clickText("MP4", exact = true)
            assertTrue("Convert became unreachable at 1.3 font scale", device.hasObject(By.text("Convert")))
        } catch (error: Throwable) {
            runCatching { capture("failure-responsive-$phase.png") }
            throw error
        } finally {
            device.executeShellCommand("settings put system font_scale $originalFontScale")
            device.setOrientationNatural()
            device.unfreezeRotation()
            device.executeShellCommand("settings put system user_rotation $originalRotation")
            device.executeShellCommand("settings put system accelerometer_rotation $originalAutoRotation")
        }
        awaitText("Convert", exact = true)
    }

    private fun verifyVideo(uri: Uri) {
        val formats = tracks(uri)
        val video = formats.single { it.getString(MediaFormat.KEY_MIME)?.startsWith("video/") == true }
        val audio = formats.single { it.getString(MediaFormat.KEY_MIME)?.startsWith("audio/") == true }
        assertEquals(2, formats.size)
        assertEquals("video/avc", video.getString(MediaFormat.KEY_MIME))
        assertEquals(320, video.getInteger(MediaFormat.KEY_WIDTH))
        assertEquals(180, video.getInteger(MediaFormat.KEY_HEIGHT))
        assertDuration(video)
        assertEquals("audio/mp4a-latm", audio.getString(MediaFormat.KEY_MIME))
        assertEquals(48_000, audio.getInteger(MediaFormat.KEY_SAMPLE_RATE))
        assertEquals(2, audio.getInteger(MediaFormat.KEY_CHANNEL_COUNT))
        assertDuration(audio)
        val retriever = MediaMetadataRetriever()
        try {
            retriever.setDataSource(context, uri)
            val first = requireNotNull(retriever.getFrameAtTime(500_000, MediaMetadataRetriever.OPTION_CLOSEST))
            val second = requireNotNull(retriever.getFrameAtTime(1_500_000, MediaMetadataRetriever.OPTION_CLOSEST))
            try {
                assertEquals(320, first.width); assertEquals(180, first.height)
                val firstPixels = IntArray(first.width * first.height)
                val secondPixels = IntArray(second.width * second.height)
                first.getPixels(firstPixels, 0, first.width, 0, 0, first.width, first.height)
                second.getPixels(secondPixels, 0, second.width, 0, 0, second.width, second.height)
                assertTrue("Decoded output is a blank frame", firstPixels.toSet().size > 8)
                assertFalse("The moving test pattern became a frozen frame", firstPixels.contentEquals(secondPixels))
            } finally { first.recycle(); second.recycle() }
        } finally { retriever.release() }
        verifyTones(decodeAudio(uri))
    }

    private fun verifyGridCorners(uri: Uri, width: Int, height: Int, expected: List<Int>) {
        val retriever = MediaMetadataRetriever()
        try {
            retriever.setDataSource(context, uri)
            val frame = requireNotNull(retriever.getFrameAtTime(500_000, MediaMetadataRetriever.OPTION_CLOSEST))
            try {
                assertEquals(width, frame.width)
                assertEquals(height, frame.height)
                assertTrue("The corner fixture unexpectedly retained display rotation",
                    retriever.extractMetadata(MediaMetadataRetriever.METADATA_KEY_VIDEO_ROTATION) in listOf(null, "0"))
                for ((index, color) in expected.withIndex()) {
                    val x = if (index % 2 == 0) width / 4 else width * 3 / 4
                    val y = if (index < 2) height / 4 else height * 3 / 4
                    var red = 0
                    var green = 0
                    var blue = 0
                    for (dy in -2..2) for (dx in -2..2) {
                        val pixel = frame.getPixel(x + dx, y + dy)
                        red += Color.red(pixel); green += Color.green(pixel); blue += Color.blue(pixel)
                    }
                    assertTrue("Decoded corner $index has the wrong red component", abs(red / 25 - Color.red(color)) <= 60)
                    assertTrue("Decoded corner $index has the wrong green component", abs(green / 25 - Color.green(color)) <= 60)
                    assertTrue("Decoded corner $index has the wrong blue component", abs(blue / 25 - Color.blue(color)) <= 60)
                }
            } finally { frame.recycle() }
        } finally { retriever.release() }
    }

    private fun verifyFlacRepresentation(uri: Uri) {
        val header = ByteArray(42)
        resolver.openInputStream(uri)!!.use { input ->
            var offset = 0
            while (offset < header.size) {
                val count = input.read(header, offset, header.size - offset)
                assertTrue("The FLAC STREAMINFO header is truncated", count > 0)
                offset += count
            }
        }
        assertEquals("fLaC", String(header, 0, 4, Charsets.US_ASCII))
        assertEquals("STREAMINFO must be the first FLAC metadata block", 0, header[4].toInt() and 0x7f)
        val blockLength = ((header[5].toInt() and 0xff) shl 16) or
            ((header[6].toInt() and 0xff) shl 8) or (header[7].toInt() and 0xff)
        assertEquals(34, blockLength)
        val stream = ByteBuffer.wrap(header, 18, 8).order(ByteOrder.BIG_ENDIAN).long
        assertEquals(48_000L, (stream ushr 44) and 0xfffff)
        assertEquals(2L, ((stream ushr 41) and 7) + 1)
        assertEquals(16L, ((stream ushr 36) and 31) + 1)
        assertEquals("Lossless output changed the independently known sample count", 96_000L, stream and 0xfffffffffL)
    }

    private fun tracks(uri: Uri): List<MediaFormat> {
        val extractor = extractor(uri)
        try { return (0 until extractor.trackCount).map { extractor.getTrackFormat(it) } }
        finally { extractor.release() }
    }

    private fun extractor(uri: Uri): MediaExtractor = MediaExtractor().also { extractor ->
        try {
            resolver.openAssetFileDescriptor(uri, "r")!!.use { descriptor ->
                extractor.setDataSource(descriptor.fileDescriptor, descriptor.startOffset, descriptor.length)
            }
        } catch (error: Throwable) { extractor.release(); throw error }
    }

    private fun decodeAudio(uri: Uri): ByteArray {
        val extractor = extractor(uri)
        var decoder: MediaCodec? = null
        try {
            val index = (0 until extractor.trackCount).first { extractor.getTrackFormat(it).getString(MediaFormat.KEY_MIME)?.startsWith("audio/") == true }
            val format = extractor.getTrackFormat(index)
            extractor.selectTrack(index)
            if (format.getString(MediaFormat.KEY_MIME) == "audio/raw") {
                assertEquals(48_000, format.getInteger(MediaFormat.KEY_SAMPLE_RATE))
                assertEquals(2, format.getInteger(MediaFormat.KEY_CHANNEL_COUNT))
                if (format.containsKey(MediaFormat.KEY_PCM_ENCODING)) {
                    assertEquals(AudioFormat.ENCODING_PCM_16BIT, format.getInteger(MediaFormat.KEY_PCM_ENCODING))
                }
                val pcm = ByteArrayOutputStream()
                val buffer = ByteBuffer.allocate(256 * 1024)
                val deadline = SystemClock.elapsedRealtime() + 30_000
                while (true) {
                    assertTrue("Native FLAC extraction exceeded its deadline", SystemClock.elapsedRealtime() < deadline)
                    buffer.clear()
                    val count = extractor.readSampleData(buffer, 0)
                    if (count < 0) break
                    assertTrue("Native FLAC extraction exceeded its PCM budget", pcm.size() + count <= 1_000_000)
                    val chunk = ByteArray(count)
                    buffer.position(0); buffer.get(chunk)
                    pcm.write(chunk)
                    if (!extractor.advance()) break
                }
                return pcm.toByteArray()
            }
            format.setInteger(MediaFormat.KEY_PCM_ENCODING, AudioFormat.ENCODING_PCM_16BIT)
            val codec = MediaCodec.createDecoderByType(requireNotNull(format.getString(MediaFormat.KEY_MIME)))
            decoder = codec
            codec.configure(format, null, null, 0)
            codec.start()
            val output = ByteArrayOutputStream()
            val info = MediaCodec.BufferInfo()
            var inputDone = false
            var outputDone = false
            val deadline = SystemClock.elapsedRealtime() + 30_000
            while (!outputDone && SystemClock.elapsedRealtime() < deadline) {
                if (!inputDone) {
                    val inputIndex = codec.dequeueInputBuffer(10_000)
                    if (inputIndex >= 0) {
                        val buffer = requireNotNull(codec.getInputBuffer(inputIndex)).apply { clear() }
                        val count = extractor.readSampleData(buffer, 0)
                        if (count < 0) {
                            codec.queueInputBuffer(inputIndex, 0, 0, 0, MediaCodec.BUFFER_FLAG_END_OF_STREAM)
                            inputDone = true
                        } else {
                            codec.queueInputBuffer(inputIndex, 0, count, extractor.sampleTime, 0)
                            extractor.advance()
                        }
                    }
                }
                val outputIndex = codec.dequeueOutputBuffer(info, 10_000)
                if (outputIndex == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    assertEquals(48_000, codec.outputFormat.getInteger(MediaFormat.KEY_SAMPLE_RATE))
                    assertEquals(2, codec.outputFormat.getInteger(MediaFormat.KEY_CHANNEL_COUNT))
                    if (codec.outputFormat.containsKey(MediaFormat.KEY_PCM_ENCODING)) {
                        assertEquals(AudioFormat.ENCODING_PCM_16BIT, codec.outputFormat.getInteger(MediaFormat.KEY_PCM_ENCODING))
                    }
                } else if (outputIndex >= 0) {
                    if (info.size > 0) {
                        assertTrue("Decoder exceeded the fixture's bounded PCM budget", output.size() + info.size <= 1_000_000)
                        val buffer = requireNotNull(codec.getOutputBuffer(outputIndex))
                        buffer.position(info.offset); buffer.limit(info.offset + info.size)
                        val bytes = ByteArray(info.size)
                        buffer.get(bytes); output.write(bytes)
                    }
                    outputDone = info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM != 0
                    codec.releaseOutputBuffer(outputIndex, false)
                }
            }
            assertTrue("Audio decoding did not reach EOS", outputDone)
            return output.toByteArray()
        } finally {
            runCatching { decoder?.stop() }
            decoder?.release()
            extractor.release()
        }
    }

    private fun pcmWave(pcm: ByteArray): ByteArray {
        val header = ByteBuffer.allocate(44).order(ByteOrder.LITTLE_ENDIAN)
        header.put("RIFF".toByteArray(Charsets.US_ASCII)); header.putInt(36 + pcm.size)
        header.put("WAVEfmt ".toByteArray(Charsets.US_ASCII)); header.putInt(16)
        header.putShort(1); header.putShort(2); header.putInt(48_000); header.putInt(192_000)
        header.putShort(4); header.putShort(16); header.put("data".toByteArray(Charsets.US_ASCII)); header.putInt(pcm.size)
        return header.array() + pcm
    }

    private fun verifyTones(pcm: ByteArray) {
        assertTrue("Decoded audio is unexpectedly short or long", pcm.size in 360_000..405_000)
        val samples = ByteBuffer.wrap(pcm).order(ByteOrder.LITTLE_ENDIAN).asShortBuffer()
        val frames = samples.remaining() / 2
        // Preserve full-frame/RMS checks, but measure the stationary tone away
        // from codec priming/tail noise. The same window is used by speed tests.
        val toneStart = frames / 10
        val toneEnd = frames * 9 / 10
        for ((channel, expectedFrequency) in listOf(0 to 440.0, 1 to 660.0)) {
            var positiveCrossings = 0
            var sumSquares = 0.0
            var previous = 0
            for (frame in 0 until frames) {
                val sample = samples.get(frame * 2 + channel).toInt()
                if (frame in toneStart until toneEnd && previous <= 0 && sample > 0) positiveCrossings += 1
                sumSquares += sample.toDouble() * sample
                previous = sample
            }
            assertTrue("Decoded tone is silent or severely attenuated", sqrt(sumSquares / frames) > 1_000)
            val frequency = positiveCrossings * 48_000.0 / (toneEnd - toneStart)
            assertTrue("Channel $channel expected $expectedFrequency Hz but decoded $frequency Hz", abs(frequency - expectedFrequency) < 12)
        }
    }

    private fun verifySpeedTones(pcm: ByteArray, leftFrequency: Double, rightFrequency: Double) {
        val samples = ByteBuffer.wrap(pcm).order(ByteOrder.LITTLE_ENDIAN).asShortBuffer()
        val frames = samples.remaining() / 2
        val start = frames / 10
        val end = frames * 9 / 10
        assertTrue("The speed-adjusted signal is too short to inspect", end - start >= 24_000)
        for ((channel, expected) in listOf(0 to leftFrequency, 1 to rightFrequency)) {
            var crossings = 0
            var squareSum = 0.0
            var previous = samples.get(start * 2 + channel).toInt()
            for (frame in start + 1 until end) {
                val sample = samples.get(frame * 2 + channel).toInt()
                if (previous <= 0 && sample > 0) crossings += 1
                squareSum += sample.toDouble() * sample
                previous = sample
            }
            val count = end - start - 1
            assertTrue("Speed processing silenced channel $channel", sqrt(squareSum / count) > 1_000)
            val frequency = crossings * 48_000.0 / count
            assertTrue("Channel $channel expected $expected Hz but speed processing produced $frequency Hz",
                abs(frequency - expected) < 12)
        }
    }

    private fun wavPcm(bytes: ByteArray): ByteArray {
        assertEquals("RIFF", String(bytes, 0, 4, Charsets.US_ASCII))
        assertEquals("WAVE", String(bytes, 8, 4, Charsets.US_ASCII))
        var offset = 12
        while (offset + 8 <= bytes.size) {
            val size = ByteBuffer.wrap(bytes, offset + 4, 4).order(ByteOrder.LITTLE_ENDIAN).int
            assertTrue(size >= 0 && offset.toLong() + 8 + size <= bytes.size)
            if (String(bytes, offset, 4, Charsets.US_ASCII) == "data") return bytes.copyOfRange(offset + 8, offset + 8 + size)
            offset += 8 + size + (size and 1)
        }
        error("The independent WAV fixture has no PCM data chunk")
    }

    private fun assertDuration(format: MediaFormat) {
        assertTrue("Output duration is unavailable", format.containsKey(MediaFormat.KEY_DURATION))
        assertTrue("Output duration differs from the independently generated two-second source: $format",
            format.getLong(MediaFormat.KEY_DURATION) in 1_900_000..2_150_000)
    }

    private fun grantTransient(name: String): Uri {
        val result = resolver.call(provider, "grant-fixture", name, null)!!
        return Uri.parse(result.getString("uri")!!)
    }

    private fun grant(name: String): Uri = grantTransient(name).also { uri ->
        resolver.takePersistableUriPermission(uri, android.content.Intent.FLAG_GRANT_READ_URI_PERMISSION)
    }

    private fun revoke(name: String) {
        val uri = DocumentsContract.buildDocumentUri(AUTHORITY, name)
        runCatching { resolver.releasePersistableUriPermission(uri, android.content.Intent.FLAG_GRANT_READ_URI_PERMISSION) }
        resolver.call(provider, "revoke-fixture", name, null)
    }

    private fun hash(uri: Uri): String {
        val digest = MessageDigest.getInstance("SHA-256")
        resolver.openInputStream(uri)!!.use { input ->
            val buffer = ByteArray(64 * 1024)
            while (true) {
                val count = input.read(buffer)
                if (count < 0) break
                digest.update(buffer, 0, count)
            }
        }
        return digest.digest().joinToString("") { "%02x".format(it) }
    }

    private fun awaitJob(id: String): JobSnapshot {
        var last: JobSnapshot? = null
        waitUntil("Conversion did not complete within the bounded test timeout", 120_000) {
            last = media.jobsNative().firstOrNull { it.id == id }
            if (last?.state in setOf("failed", "canceled", "interrupted")) fail("Conversion ended as ${last?.state}: ${last?.error}")
            last?.state == "completed"
        }
        return requireNotNull(last)
    }

    private fun awaitNewJob(previous: Set<String>): JobSnapshot {
        var result: JobSnapshot? = null
        waitUntil("The visible Convert action did not submit a job", 30_000) {
            result = media.jobsNative().firstOrNull { it.id !in previous }
            result != null
        }
        return requireNotNull(result)
    }

    private fun acceptedRequestJson(id: String): String {
        val path = File(context.filesDir, "operations.sqlite3").absolutePath
        return SQLiteDatabase.openDatabase(path, null, SQLiteDatabase.OPEN_READONLY).use { database ->
            database.rawQuery("SELECT request FROM jobs WHERE id = ?", arrayOf(id)).use { cursor ->
                assertTrue("The accepted request was not durably recorded", cursor.moveToFirst())
                val request = cursor.getString(0)
                assertFalse("A job identity matched multiple persisted requests", cursor.moveToNext())
                request
            }
        }
    }

    private fun cleanupNewJobs(previous: Set<String>) = media.jobsNative().filter { it.id !in previous }.forEach { cleanupJob(it.id) }

    private fun cleanupJob(id: String) {
        var job = media.jobsNative().firstOrNull { it.id == id } ?: return
        if (job.state !in setOf("completed", "failed", "canceled")) {
            media.cancelNative(id)
            waitUntil("Test job did not stop before cleanup", 30_000) {
                job = media.jobsNative().first { it.id == id }
                job.state in setOf("completed", "failed", "canceled")
            }
        }
        job.outputLocator?.let { resolver.delete(Uri.parse(it), null, null) }
        media.dismissNative(id)
    }

    private fun awaitPicker() {
        // Package visibility can hide an intent handler from resolveActivity
        // even though Android successfully launches it. Observe the real
        // DocumentsUI surface on these emulator images instead of querying it.
        waitUntil("The system document picker did not open", 15_000) {
            val foreground = device.currentPackageName
            foreground?.endsWith(".documentsui") == true && device.hasObject(By.pkg(foreground))
        }
    }

    private fun chooseDocument(name: String) {
        awaitPicker()
        var root = device.wait(Until.findObject(By.text("Velmux Test Sources")), 2_000)
        if (root == null) {
            val drawer = device.findObject(By.desc("Show roots"))
                ?: device.findObject(By.descContains("navigation drawer"))
                ?: error("The system picker has no accessible roots control")
            drawer.click()
            root = device.wait(Until.findObject(By.text("Velmux Test Sources")), 10_000)
        }
        requireNotNull(root) { "The read-only test document provider was not listed by DocumentsUI" }.click()
        // Compact DocumentsUI can expose an action's description behind the
        // overflow button. Choose the visible menu row, then verify the actual
        // one-column layout before searching for the document.
        device.wait(Until.hasObject(By.res("android", "title")), 10_000)
        val moreOptions = device.findObject(By.desc("More options"))
        moreOptions?.click()
        val listOption = device.wait(Until.findObject(By.text("List view")), 3_000)
        if (listOption != null) listOption.click()
        else if (device.hasObject(By.text("Grid view"))) device.pressBack()
        else {
            if (moreOptions != null) device.pressBack()
            device.findObject(By.desc("List view"))?.click()
        }
        device.waitForIdle(2_000)
        waitUntil("DocumentsUI did not apply its list layout", 10_000) {
            val titles = device.findObjects(By.res("android", "title")).filter {
                it.text.substringAfterLast('.', "") in setOf("bin", "mp4", "mkv", "wav", "flac")
            }
            titles.size >= 2 && titles.map { it.visibleBounds.left }.distinct().size == 1
        }
        var document = device.wait(Until.findObject(By.text(name)), 3_000)
        if (document == null) {
            // DocumentsUI sorts these genuine source rows; the requested video
            // can be below the first screen when all fixture formats are listed.
            val list = UiScrollable(UiSelector().resourceIdMatches(".*:id/dir_list")).setAsVerticalList().setMaxSearchSwipes(12)
            runCatching { list.scrollIntoView(UiSelector().text(name)) }
            document = device.wait(Until.findObject(By.text(name)), 3_000)
        }
        if (document == null) {
            capture("failure-picker-source-list.png")
            error("The generated verification source was not visible after scrolling: $name")
        }
        document.click()
        if (!device.wait(Until.hasObject(By.pkg(context.packageName)), 5_000)) {
            device.findObject(By.text(java.util.regex.Pattern.compile("(?i)open")))?.click()
        }
        assertTrue("The picker did not return the selected document", device.wait(Until.hasObject(By.pkg(context.packageName)), 15_000))
    }

    private fun awaitText(text: String, exact: Boolean = false) {
        val selector = if (exact) By.text(text) else By.textContains(text)
        assertTrue("Visible UI text was not found: $text", device.wait(Until.hasObject(selector), 30_000))
    }

    private fun clickText(text: String, exact: Boolean = false) = reachableText(text, exact).click()

    private fun checkableControl(description: String): UiObject2? {
        // The retained API29 hierarchy exposes a synthetic description child
        // inside the actual checkable/clickable Compose row. Read state from
        // that labeled control, never from the description-only child.
        var node = device.findObject(By.desc(description))
        repeat(4) {
            val current = node ?: return null
            if (current.isCheckable) return current
            node = current.parent
        }
        return null
    }

    private fun openCompressionModeSheet() {
        assertFalse("A previous Compression sheet is still open", hasOptionSheetHeading("Compression"))
        reachableText("Compression", exact = true)
        device.waitForIdle(2_000)
        var node = device.findObject(By.desc("Compression"))
        repeat(4) {
            val current = node ?: return@repeat
            if (!current.isClickable) node = current.parent
        }
        val action = requireNotNull(node) { "The actual Compression action is unavailable" }
        assertTrue("The actual Compression action must be enabled and clickable", action.isEnabled && action.isClickable)
        action.click()
        waitUntil("The actual Compression options heading did not appear", 10_000) {
            hasOptionSheetHeading("Compression")
        }
    }

    private fun clickMetadataMode(label: String, mode: String) {
        var lastStale: StaleObjectException? = null
        repeat(3) {
            try {
                var settledBounds: Rect? = null
                var unchangedSince = 0L
                fun action(): UiObject2? {
                    val menu = device.findObject(By.desc("$label metadata choices")) ?: return null
                    val matches = menu.findObjects(By.text(mode))
                    check(matches.size <= 1) { "The metadata menu has ambiguous $mode actions" }
                    var node = matches.singleOrNull()
                    repeat(4) {
                        val current = node ?: return null
                        if (current.isClickable && current.isEnabled && !current.visibleBounds.isEmpty) return current
                        node = current.parent
                    }
                    return null
                }
                waitUntil("The actual $label metadata $mode action did not settle", 5_000) {
                    val control = action() ?: return@waitUntil false
                    val bounds = control.visibleBounds
                    if (bounds != settledBounds) {
                        settledBounds = Rect(bounds)
                        unchangedSince = SystemClock.elapsedRealtime()
                        false
                    } else SystemClock.elapsedRealtime() - unchangedSince >= 200
                }
                // Recomposition can retire a previously queried accessibility
                // node. Resolve the same unique menu action immediately before
                // clicking; only a stale-node failure permits another attempt.
                val control = requireNotNull(action()) { "The settled metadata action disappeared" }
                check(control.visibleBounds == settledBounds) { "The metadata action moved after settling" }
                control.click()
                return
            } catch (stale: StaleObjectException) {
                lastStale = stale
            }
        }
        throw requireNotNull(lastStale)
    }

    private fun metadataAction(label: String): UiObject2 {
        repeat(4) { attempt ->
            var node = device.findObject(By.desc("$label metadata action"))
            repeat(4) parents@{
                val current = node ?: return@parents
                if (current.isClickable && current.isEnabled && !current.visibleBounds.isEmpty) return current
                node = current.parent
            }
            check(attempt < 3) { "The metadata action was absent after bounded workspace scrolling: $label" }
            val workspace = requireNotNull(device.findObjects(By.clazz("android.widget.ScrollView").scrollable(true)).singleOrNull()) {
                "The actual metadata workspace scroll container is not uniquely reachable"
            }
            workspace.scroll(Direction.DOWN, 0.6f)
            device.waitForIdle(2_000)
        }
        error("The metadata action is unavailable: $label")
    }

    private fun reachableWorkspaceField(description: String, direction: Direction = Direction.DOWN): UiObject2 {
        repeat(4) { attempt ->
            val field = labeledEditText(description)
            if (field != null && !field.visibleBounds.isEmpty) {
                assertTrue("The labeled field is not an enabled native editor", field.isEnabled && field.className == "android.widget.EditText")
                return field
            }
            check(attempt < 3) { "The exact labeled field was absent after bounded workspace scrolling: $description" }
            val workspace = requireNotNull(device.findObjects(By.clazz("android.widget.ScrollView").scrollable(true)).singleOrNull()) {
                "The actual workspace scroll container is not uniquely reachable"
            }
            workspace.scroll(direction, 0.6f)
            device.waitForIdle(2_000)
        }
        error("The exact labeled workspace field is unavailable: $description")
    }

    private fun openSettledSampleRateSheet() {
        reachableText("Sample rate", exact = true)
        device.waitForIdle(2_000)
        var settledBounds: Rect? = null
        var unchangedSince = SystemClock.elapsedRealtime()
        fun action(): UiObject2? {
            var node = device.findObject(By.text("Sample rate"))
            repeat(4) {
                val current = node ?: return null
                if (current.isEnabled && current.isClickable) return current
                node = current.parent
            }
            return null
        }
        waitUntil("The actual Sample rate action did not settle after scrolling", 5_000) {
            val current = action() ?: return@waitUntil false
            val bounds = current.visibleBounds
            if (bounds.isEmpty) return@waitUntil false
            if (settledBounds != bounds) {
                settledBounds = Rect(bounds)
                unchangedSince = SystemClock.elapsedRealtime()
                false
            } else SystemClock.elapsedRealtime() - unchangedSince >= 200
        }
        capture("ui-audio-custom-sample-rate-action.png")
        val current = requireNotNull(action()) { "The settled Sample rate action disappeared" }
        assertEquals("Sample rate moved before its actual action was tapped", settledBounds, current.visibleBounds)
        assertTrue(current.isEnabled && current.isClickable)
        current.click()
        capture("ui-audio-custom-sample-rate-options.png")
        waitUntil("The actual Sample rate options heading did not appear", 10_000) {
            hasOptionSheetHeading("Sample rate")
        }
    }

    private fun hasOptionSheetHeading(title: String): Boolean {
        var remaining = 256
        fun visit(node: AccessibilityNodeInfo, depth: Int): Boolean {
            try {
                if (--remaining < 0 || depth > 20) return false
                if (node.isVisibleToUser && node.packageName?.toString() == context.packageName &&
                    node.isHeading && node.text?.toString() == title) return true
                for (index in 0 until node.childCount) {
                    if (remaining <= 0) return false
                    val child = node.getChild(index) ?: continue
                    if (visit(child, depth + 1)) return true
                }
                return false
            } finally {
                node.recycle()
            }
        }
        return instrumentation.uiAutomation.rootInActiveWindow?.let { visit(it, 0) } == true
    }

    private fun selectSampleRateForward(label: String) {
        repeat(4) { attempt ->
            assertTrue("The Sample rate sheet disappeared before its value was selected", hasOptionSheetHeading("Sample rate"))
            // The retained hierarchy identifies the sheet's LazyColumn as a
            // scrollable View; the underlying workspace is a ScrollView. Do
            // not reset to the top: a downward drag there dismisses the sheet.
            val list = requireNotNull(device.findObjects(By.clazz("android.view.View").scrollable(true)).singleOrNull()) {
                "The actual Sample rate sheet list is not uniquely reachable"
            }
            val option = list.findObject(By.text(label))
            if (option != null) {
                assertTrue("The requested rate is outside the actual sheet list", list.visibleBounds.contains(option.visibleBounds))
                capture("ui-audio-custom-sample-rate-choice.png")
                option.click()
                return
            }
            check(attempt < 3) { "The requested rate was absent after bounded forward sheet scrolling: $label" }
            list.scroll(Direction.DOWN, 0.6f)
            device.waitForIdle(2_000)
        }
    }

    private fun labeledEditText(description: String): UiObject2? {
        val descriptions = device.findObjects(By.desc(description))
        if (descriptions.size != 1) return null
        val label = descriptions.single()
        val bounds = label.visibleBounds
        var node: UiObject2? = label
        repeat(4) {
            val current = node ?: return null
            if (current.className == "android.widget.EditText") return current
            // A semantics-only description may be a child of the native field,
            // or a sibling of its editable descendant. Search only the same
            // bounded field container, never an encompassing workspace/scroll.
            if (current.visibleBounds == bounds) {
                val fields = current.findObjects(By.clazz("android.widget.EditText"))
                if (fields.size == 1) return fields.single()
                if (fields.size > 1) return null
            }
            node = current.parent
        }
        return null
    }

    private fun convertControl(): UiObject2? {
        var node = device.findObject(By.text("Convert"))
        repeat(4) {
            val current = node ?: return null
            if (current.className == "android.widget.Button") return current
            val children = current.children
            // The inspected Compose hierarchy puts the role-only Button and
            // its text beside each other inside the actual action container.
            // Enabled/clickable state belongs to that container, including when
            // disabled; the text child is not the button's state authority.
            if (children.count { it.className == "android.widget.Button" } == 1 &&
                children.any { it.text == "Convert" }) return current
            node = current.parent
        }
        return null
    }

    private fun reachableText(text: String, exact: Boolean = false): UiObject2 {
        val selector = if (exact) By.text(text) else By.textContains(text)
        var target = device.wait(Until.findObject(selector), 5_000)
        if (target == null) {
            val scroll = UiScrollable(UiSelector().scrollable(true)).setMaxSearchSwipes(6)
            runCatching { scroll.scrollIntoView(if (exact) UiSelector().text(text) else UiSelector().textContains(text)) }
            target = device.wait(Until.findObject(selector), 5_000)
        }
        if (target == null) {
            // In a short landscape viewport the native player can occupy the
            // entire middle of the scroll area and consume those gestures.
            // Swipe the real shared content gutter instead of its controls.
            for (forward in listOf(true, false)) {
                repeat(12) {
                    if (target == null) {
                        val area = device.findObject(By.scrollable(true))?.visibleBounds
                        if (area != null && area.height() > 32) {
                            val x = area.left + minOf(8, area.width() / 8)
                            val top = area.top + 8
                            val bottom = area.bottom - 8
                            device.swipe(x, if (forward) bottom else top, x, if (forward) top else bottom, 20)
                            target = device.findObject(selector)
                        }
                    }
                }
            }
        }
        return requireNotNull(target) { "The UI content could not be reached by scrolling: $text" }
    }

    private fun assertDarkSystemBars(scenario: ActivityScenario<MainActivity>) {
        scenario.onActivity { activity ->
            val bars = WindowCompat.getInsetsController(activity.window, activity.window.decorView)
            assertFalse("Dark Settings must retain readable status-bar icons", bars.isAppearanceLightStatusBars)
            assertFalse("Dark Settings must retain readable navigation-bar icons", bars.isAppearanceLightNavigationBars)
        }
    }

    private fun assertLightSystemBars(scenario: ActivityScenario<MainActivity>) {
        scenario.onActivity { activity ->
            val bars = WindowCompat.getInsetsController(activity.window, activity.window.decorView)
            assertTrue("Light Settings must retain readable status-bar icons", bars.isAppearanceLightStatusBars)
            assertTrue("Light Settings must retain readable navigation-bar icons", bars.isAppearanceLightNavigationBars)
        }
    }

    private fun awaitRenderedLightAppearance() {
        waitUntil("The selected light appearance did not reach the actual Settings UI") {
            device.findObject(By.text("Light"))?.parent?.isChecked == true
        }
        waitUntil("The Settings surface did not render its neutral light palette") {
            val screenshot = instrumentation.uiAutomation.takeScreenshot() ?: return@waitUntil false
            try {
                fun lightBackground(pixel: Int) = abs(Color.red(pixel) - 0xf5) <= 2 &&
                    abs(Color.green(pixel) - 0xf5) <= 2 && abs(Color.blue(pixel) - 0xf7) <= 2
                lightBackground(screenshot.getPixel(screenshot.width - 8, screenshot.height / 2)) &&
                    lightBackground(screenshot.getPixel(screenshot.width / 2, 8))
            } finally { screenshot.recycle() }
        }
    }

    private fun awaitRenderedDarkAppearance() {
        waitUntil("The selected dark appearance did not reach the actual Settings UI") {
            device.findObject(By.text("Dark"))?.parent?.isChecked == true
        }
        waitUntil("The Settings surface did not render its dark palette") {
            val screenshot = instrumentation.uiAutomation.takeScreenshot() ?: return@waitUntil false
            try {
                // The right content margin is the native theme's background,
                // away from labels, controls and system status/navigation bars.
                fun darkBackground(pixel: Int) = Color.red(pixel) <= 2 &&
                    Color.green(pixel) <= 2 && Color.blue(pixel) <= 2
                val content = screenshot.getPixel(screenshot.width - 8, screenshot.height / 2)
                // The emulator's top-center status-bar gap contains no icons.
                // Icon-mode flags alone cannot prove a contrasting background.
                val statusBar = screenshot.getPixel(screenshot.width / 2, 8)
                darkBackground(content) && darkBackground(statusBar)
            } finally { screenshot.recycle() }
        }
    }

    private fun capture(name: String) {
        device.waitForIdle(2_000)
        val directory = File(context.filesDir, "screenshots")
        check(directory.isDirectory || directory.mkdirs())
        val screenshot = File(directory, name)
        assertTrue("Could not retain an actual device screenshot", device.takeScreenshot(screenshot))
        retainEvidence(name, screenshot.readBytes())
        val hierarchy = File(directory, name.removeSuffix(".png") + ".xml")
        device.dumpWindowHierarchy(hierarchy)
        retainEvidence(hierarchy.name, hierarchy.readBytes())
    }

    private fun retainOutput(name: String, uri: Uri) {
        val bytes = resolver.openInputStream(uri)!!.use { input ->
            val output = ByteArrayOutputStream()
            val buffer = ByteArray(64 * 1024)
            while (true) {
                val count = input.read(buffer)
                if (count < 0) break
                assertTrue("Verification output exceeded its bounded artifact size", output.size() + count <= 4 * 1024 * 1024)
                output.write(buffer, 0, count)
            }
            output.toByteArray()
        }
        retainEvidence(name, bytes)
    }

    private fun retainText(name: String, text: String) = retainEvidence(name, text.take(100_000).toByteArray(Charsets.UTF_8))

    private fun retainEvidence(name: String, bytes: ByteArray) {
        val key = "api-${Build.VERSION.SDK_INT}-$name"
        for (offset in bytes.indices step 256 * 1024) {
            val chunk = bytes.copyOfRange(offset, minOf(bytes.size, offset + 256 * 1024))
            resolver.call(provider, "write-evidence", key, Bundle().apply {
                putByteArray("bytes", chunk)
                putLong("offset", offset.toLong())
            }) ?: error("The standalone fixture APK did not retain verification evidence")
        }
    }

    private fun waitUntil(message: String, timeout: Long = 30_000, predicate: () -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + timeout
        while (SystemClock.elapsedRealtime() < deadline) {
            if (predicate()) return
            SystemClock.sleep(50)
        }
        fail(message)
    }

    private companion object {
        const val AUTHORITY = "com.velmux.mobile.test.documents"
        const val PICKER_VIDEO = "video.bin"
    }
}
