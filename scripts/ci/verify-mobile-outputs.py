#!/usr/bin/env python3
"""Independently decode published outputs retained from real native test flows."""
import array
import hashlib
import importlib.util
import json
import math
from pathlib import Path
import re
import shutil
import sys
import tarfile


ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("media_verification", Path(__file__).with_name("verify-media-outputs.py"))
media = importlib.util.module_from_spec(spec)
spec.loader.exec_module(media)


def digest(path):
    result = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(128 * 1024), b""):
            result.update(block)
    return result.hexdigest()


def retained_copy(source, target):
    if source.is_symlink() or not source.is_file():
        raise AssertionError(f"A published test output is missing or is a symbolic link: {source}")
    target.parent.mkdir(parents=True, exist_ok=True)
    try:
        with source.open("rb") as original, target.open("xb") as evidence:
            shutil.copyfileobj(original, evidence, 128 * 1024)
    except FileExistsError:
        assert not target.is_symlink() and digest(target) == digest(source), f"Unidentified evidence file preserved: {target}"
    assert digest(target) == digest(source), f"Evidence does not match the published output: {source}"
    return target


def video_case(path):
    return {"path": str(path), "container": "mp4", "video_codec": "h264", "width": 320, "height": 180,
            "audio_codecs": ["aac"], "sample_rate": 48000, "channels": 2, "duration": 2.0,
            "frame_rate": 24000 / 1001, "tones": True, "source": "video.mp4",
            "preserve_video_timestamps": True, "reencoded_video": True, "decoded_video_frames": 48,
            "match_source_frame": True}


def audio_case(path, codec):
    return {"path": str(path), "container": {"flac": "flac", "mp3": "mp3"}.get(codec, "mp4"), "audio_codecs": [codec], "sample_rate": 48000,
            "channels": 2, "duration": 2.0, "tones": True}


def check_silence_publication(path):
    """Verify duration and retained fixture content without replaying the cut graph."""
    def samples(source):
        raw = media.run(["ffmpeg", "-v", "error", "-nostdin", "-i", str(source),
                         "-map", "0:a:0", "-f", "s16le", "-acodec", "pcm_s16le", "-"])
        result = array.array("h")
        result.frombytes(raw)
        if sys.byteorder != "little":
            result.byteswap()
        assert len(result) % 2 == 0, "Incomplete stereo sample frame"
        return result

    original = samples(media.FIXTURES / "silence-channels.wav")
    output = samples(path)
    assert len(original) // 2 == 192000, "The silence fixture changed"
    frames = len(output) // 2
    assert 2.60 < frames / 48000 < 2.67, "Silence removal did not shorten the actual decoded output"

    def right_only(values):
        return sum(left == 0 and abs(right) > 1000 for left, right in zip(values[::2], values[1::2]))

    original_right = right_only(original)
    retained_right = right_only(output)
    assert retained_right > 35000 and abs(retained_right - original_right) <= 2000, "Audible right-only content was discarded"
    crossings = [sum(before <= 0 < after for before, after in zip(output[channel::2], output[channel + 2::2]))
                 for channel in range(2)]
    assert abs(crossings[0] - 440) <= 15 and abs(crossings[1] - 1320) <= 25, "Retained tone content changed"
    return {"output": path.name, "decoded_frames": frames, "duration_seconds": frames / 48000,
            "original_right_only_signal_frames": original_right,
            "retained_right_only_signal_frames": retained_right, "positive_crossings": crossings}



def check_track_composition_publications(video_only, reordered, source=None):
    """Check every retained stream against independently demuxed source bytes."""
    source = source or media.FIXTURES / "audio-tracks.mkv"
    original = media.probe(source, packets=True)
    evidence = []
    source_video = media.media_packets(original, "video")
    for output, source_order in [(video_only, []), (reordered, [2, 1])]:
        actual = media.probe(output, packets=True)
        assert [stream["codec_type"] for stream in actual["streams"]] == ["video"] + ["audio"] * len(source_order), f"{output}: wrong intended stream composition"
        assert [packet["data_hash"] for packet in media.media_packets(actual, "video")] == [packet["data_hash"] for packet in source_video], f"{output}: audio-only decisions changed encoded video"
        media.run(["ffmpeg", "-v", "error", "-nostdin", "-i", str(output), "-map", "0", "-f", "null", "-"])
        for destination, source_index in enumerate(source_order, 1):
            new_stream = actual["streams"][destination]
            old_stream = original["streams"][source_index]
            for field in ["codec_name", "sample_rate", "channels"]:
                assert new_stream[field] == old_stream[field], f"{output}: reordered {field} changed"
            for tag in ["language", "title"]:
                assert new_stream.get("tags", {}).get(tag) == old_stream.get("tags", {}).get(tag), f"{output}: reordered {tag} lost"
            for disposition in ["default", "hearing_impaired"]:
                assert new_stream["disposition"][disposition] == old_stream["disposition"][disposition], f"{output}: track disposition changed"
            def pcm(path, index):
                return media.run(["ffmpeg", "-v", "error", "-nostdin", "-i", str(path), "-map", f"0:{index}", "-f", "s16le", "-acodec", "pcm_s16le", "-"])
            assert pcm(output, destination) == pcm(source, source_index), f"{output}: reordered track changed real samples or length"
        expected_duration = 6 if source_order else 48 * 1001 / 24000
        media.assert_close(float(actual["format"]["duration"]), expected_duration, 0.015, f"{output}: retained media duration")
        evidence.append({"path": str(output), "retained_audio_source_indices": source_order,
                         "video_packet_hashes_unchanged": True, "decoded_audio_and_metadata_unchanged": True})
    return evidence


def retained_xct_media(stem, extension, destination):
    """Retain one actual native publication exported from its XCTest attachment."""
    attachments = ROOT / "build/native-ios/attachments"
    manifest = json.loads((attachments / "manifest.json").read_text())
    matches = [attachment for test in manifest for attachment in test.get("attachments", [])
               if (attachment.get("suggestedHumanReadableName", "").startswith(stem + "_")
                   or attachment.get("suggestedHumanReadableName", "").startswith(stem + "." + extension + "_"))
               and attachment.get("suggestedHumanReadableName", "").endswith("." + extension)]
    assert len(matches) == 1, f"Expected one native composition attachment: {stem}"
    filename = matches[0]["exportedFileName"]
    assert Path(filename).name == filename and not Path(filename).is_absolute(), "Invalid exported attachment name"
    source = attachments / filename
    assert 0 < source.stat().st_size <= 64 * 1024 * 1024, "Unreasonable native fixture output size"
    return retained_copy(source, destination / f"{stem}.{extension}")


def main():
    platform, location = sys.argv[1], Path(sys.argv[2]).resolve()
    if platform == "ios":
        published = location / "Documents/Velmux"
        destination = ROOT / "build/ios-screenshots/media"
        outputs = {}
        for operation, extension in [("video", "mp4"), ("audio", "m4a")]:
            pattern = re.compile(rf"picker-{operation}-[0-9a-f]{{8}}-(?:[0-9a-f]{{4}}-){{3}}[0-9a-f]{{12}}\.{extension}")
            matches = [path for path in published.iterdir() if pattern.fullmatch(path.name)]
            assert len(matches) == 1, f"Expected one actual picker {operation} publication, found {matches}"
            outputs[operation] = retained_copy(matches[0], destination / matches[0].name)
        cases = [video_case(outputs["video"]), audio_case(outputs["audio"], "aac")]
        cases[1]['metadata_expectations'] = [
            {'scope': 'format', 'key': 'title', 'value': 'Velmux controlled audio title'}]
        outputs["composition_video"] = retained_xct_media("composition-video-only", "mp4", destination)
        outputs["composition_reordered"] = retained_xct_media("composition-french-then-english", "mkv", destination)
        composition_source = retained_xct_media("composition-source", "mkv", destination)
        reverse_source = retained_xct_media("audio-reverse-source", "wav", destination)
        reverse_output = retained_xct_media("audio-reversed", "flac", destination)
        avi_source = retained_xct_media("avi-copy-source", "mov", destination)
        avi_output = retained_xct_media("avi-copy-output", "avi", destination)
        assert digest(composition_source) == digest(media.FIXTURES / "audio-tracks.mkv"), "Retained native source differs from this run's fixture"
    elif platform == "android":
        api = sys.argv[3]
        assert api.isdecimal(), "An actual Android API level is required"
        destination = location.parent / "media"
        destination.mkdir(parents=True, exist_ok=True)
        outputs = {}
        with tarfile.open(location) as archive:
            for name in ["android-video-converted.mp4", "android-audio.m4a", "android-audio.flac", "android-audio-custom.mp3", "android-audio-silence.wav", "android-video-no-audio.mp4", "android-video-audio-reordered.mkv", "android-audio-reversed.flac", "android-audio-reverse-source-decoded.wav", "android-audio-reverse-output-decoded.wav", "android-video-avi-source.mov", "android-video-avi-copy.avi"]:
                member_name = f"evidence/api-{api}-{name}"
                members = [member for member in archive.getmembers() if member.name == member_name]
                assert len(members) == 1 and members[0].isfile(), f"Missing regular output evidence: {member_name}"
                assert 0 < members[0].size <= 64 * 1024 * 1024, f"Unreasonable fixture output size: {member_name}"
                data = archive.extractfile(members[0]).read(64 * 1024 * 1024 + 1)
                assert len(data) == members[0].size, f"Truncated output evidence: {member_name}"
                target = destination / Path(member_name).name
                try:
                    with target.open("xb") as evidence:
                        evidence.write(data)
                except FileExistsError:
                    assert not target.is_symlink() and digest(target) == hashlib.sha256(data).hexdigest(), f"Unidentified evidence preserved: {target}"
                outputs[name] = target
        cases = [video_case(outputs["android-video-converted.mp4"]),
                 audio_case(outputs["android-audio.m4a"], "aac"),
                 audio_case(outputs["android-audio.flac"], "flac"),
                 {**audio_case(outputs["android-audio-custom.mp3"], "mp3"),
                  "audio_bit_rate": 128000, "decoded_samples": 96000},
                 {"path": str(outputs["android-audio-silence.wav"]), "container": "wav",
                  "audio_codecs": ["pcm_s16le"], "sample_rate": 48000, "channels": 2,
                  "duration": 2.63075, "tones": False}]
    else:
        raise AssertionError(f"Unknown verification platform: {platform}")
    if platform == "android":
        reverse_source = outputs["android-audio-reverse-source-decoded.wav"]
        reverse_output = outputs["android-audio-reversed.flac"]
        avi_source = outputs["android-video-avi-source.mov"]
        avi_output = outputs["android-video-avi-copy.avi"]
    cases.append({**audio_case(reverse_output, "flac"), "tones": False,
                  "reverse_source": str(reverse_source), "reverse_raw_format": "s16le", "reverse_sample_bytes": 2})
    assert media.decoded_audio(reverse_source, 's16le', 'pcm_s16le') == media.decoded_audio(media.FIXTURES / 'stereo.wav', 's16le', 'pcm_s16le'), "The controlled reversal source samples differ from the manufactured fixture"
    cases.append({"path": str(avi_output), "source": str(avi_source), "container": "avi", "video_codec": "h264",
                  "width": 320, "height": 180, "audio_codecs": ["pcm_f32le"], "sample_rate": 48000, "channels": 2,
                  "duration": 2.002, "tones": True, "preserve_h264_nalus": True, "preserve_audio_packets": True,
                  "decoded_video_frames": 48})
    assert media.decoded_audio(avi_source, 'f32le', 'pcm_f32le') == media.decoded_audio(avi_output, 'f32le', 'pcm_f32le'), "AVI copy changed actual Float32 audio samples"
    media.OUTPUTS = destination
    fixtures = json.loads((media.FIXTURES / "fixtures.json").read_text())["files"]
    for name in ["video.mp4", "stereo.wav", "audio-tracks.mkv"] + (["silence-channels.wav"] if platform == "android" else []):
        assert digest(media.FIXTURES / name) == fixtures[name], f"Original fixture changed: {name}"
    verified = [media.check_case(case) for case in cases]
    silence_evidence = None
    composition_evidence = []
    if platform == "android":
        def pcm(path):
            return media.run(["ffmpeg", "-v", "error", "-nostdin", "-i", str(path), "-map", "0:a:0",
                              "-f", "s16le", "-acodec", "pcm_s16le", "-"])
        assert pcm(outputs["android-audio.flac"]) == pcm(media.FIXTURES / "stereo.wav"), "Published FLAC changed original decoded PCM"
        silence_evidence = check_silence_publication(outputs["android-audio-silence.wav"])
        assert pcm(outputs["android-audio-reverse-output-decoded.wav"]) == pcm(reverse_output), "Native reversed samples differ from independent publication decoding"
        composition_evidence = check_track_composition_publications(outputs["android-video-no-audio.mp4"], outputs["android-video-audio-reordered.mkv"])
    else:
        composition_evidence = check_track_composition_publications(outputs["composition_video"], outputs["composition_reordered"], composition_source)
    # These actual picker flows explicitly enable the native normalization
    # switch. Measure the published result, rather than accepting its UI state.
    normalized = outputs["audio"] if platform == "ios" else outputs["android-audio-custom.mp3"]
    source_i, _ = media.measured_loudness(media.FIXTURES / "stereo.wav")
    output_i, output_peak = media.measured_loudness(normalized)
    assert math.isfinite(source_i) and math.isfinite(output_i) and math.isfinite(output_peak), "Missing measurable published normalization"
    assert abs(output_i + 16) <= 0.6, f"Native normalization switch did not reach its default target on stationary tones: {output_i} LUFS"
    assert abs(source_i + 16) - abs(output_i + 16) > 0.4, "The UI-selected normalization did not measurably change the published audio"
    assert output_peak < 0, "The normalized stationary publication clips"
    normalization_evidence = {"output": normalized.name, "source_integrated_lufs": source_i,
                              "published_integrated_lufs": output_i, "measured_peak_dbfs": output_peak,
                              "verification": "Actual published stationary audio after the native normalization switch"}
    result = {"platform": platform, "verified_outputs": verified,
              "output_sha256": {case["path"]: digest(Path(case["path"])) for case in cases + composition_evidence},
              "independent_tool": media.run(["ffprobe", "-version"]).decode().splitlines()[0],
              "source_hashes_unchanged": True, "ui_normalization_evidence": normalization_evidence,
              "audio_reversal_evidence": {"source_sha256": digest(reverse_source), "publication_sha256": digest(reverse_output), "exact_sample_frame_tuples": True},
              "silence_removal_evidence": silence_evidence, "audio_track_composition_evidence": composition_evidence}
    (destination / "independent-mobile-verification.json").write_text(json.dumps(result, indent=2) + "\n")
    print(f"Independently decoded and verified {len(cases) + len(composition_evidence)} published {platform} outputs, including real picker video encoding")


if __name__ == "__main__":
    main()
