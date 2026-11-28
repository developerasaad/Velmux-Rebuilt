#!/usr/bin/env python3
"""Inspect and decode real core outputs with independently installed FFmpeg tools."""
import array
import hashlib
import json
import math
import re
import struct
from pathlib import Path
import subprocess
import sys
import tempfile
from fractions import Fraction

ROOT = Path(__file__).resolve().parents[2]
FIXTURES = ROOT / "build/media-fixtures"
OUTPUTS = ROOT / "build/media-test-output"
AIFF_LAYOUT_EVIDENCE = []


def run(arguments):
    return subprocess.check_output(arguments, stderr=subprocess.PIPE)


def probe(path, packets=False):
    command = ["ffprobe", "-v", "error", "-show_streams", "-show_format", "-show_chapters"]
    if packets:
        command += ["-show_packets", "-show_data_hash", "sha256"]
    return json.loads(run(command + ["-of", "json", str(path)]))


def media_packets(info, kind):
    indices = {stream["index"] for stream in info["streams"] if stream["codec_type"] == kind}
    return [packet for packet in info.get("packets", []) if packet["stream_index"] in indices]


def assert_close(actual, expected, tolerance, detail):
    assert math.isfinite(actual) and abs(actual - expected) <= tolerance, f"{detail}: {actual} != {expected} ± {tolerance}"


def check_audio_reversal(path, case):
    source = FIXTURES / case['reverse_source']
    stream = next(stream for stream in probe(source)['streams'] if stream['codec_type'] == 'audio')
    channels, rate = stream['channels'], int(stream['sample_rate'])
    if case.get('reverse_materialize_gaps'):
        original = reconstructed_audio(source, 0, stream)
        reference = [sample for start in range(len(original) - channels, -1, -channels) for sample in original[start:start + channels]]
        actual = float_samples(decoded_audio(path, 'f64le', 'pcm_f64le'))
        assert list(actual) == reference, f'{path}: reversal changed actual samples or misplaced timestamp gaps'
        return
    if not case.get('reverse_adjustments'):
        raw = case['reverse_raw_format']
        codec = {'s16le': 'pcm_s16le', 's32le': 'pcm_s32le', 'f64le': 'pcm_f64le'}[raw]
        original = decoded_audio(source, raw, codec)
        stride = channels * case['reverse_sample_bytes']
        assert original and len(original) % stride == 0, f'{source}: incomplete reference sample tuples'
        reference = b''.join(original[start:start + stride] for start in range(len(original) - stride, -1, -stride))
        actual = decoded_audio(path, raw, codec)
        assert actual == reference, f'{path}: reversal lost precision, channels, sample order or replay-block boundaries'
        return
    original = decoded_audio(source, 'f64le', 'pcm_f64le')
    stride = channels * 8
    reversed_samples = b''.join(original[start:start + stride] for start in range(len(original) - stride, -1, -stride))
    filters = []
    if case['reverse_silence']:
        layout = stream.get('channel_layout', 'stereo')
        filters.append(f'aformat=sample_fmts=dbl:sample_rates={rate}:channel_layouts={layout},silenceremove=start_periods=1:start_duration=0:start_threshold=-50dB:start_silence=0.02:start_mode=any:stop_periods=-1:stop_duration=0.3:stop_threshold=-50dB:stop_silence=0:stop_mode=all:detection=peak:window=0.02:timestamp=write')
    speed = case['reverse_speed_milli']
    if speed != 1000:
        assert rate * speed % 1000 == 0, 'This reference uses an exact integer playback clock'
        filters += [f'asetrate={rate * speed // 1000}', f'aresample={rate}']
    command = ['ffmpeg', '-v', 'error', '-nostdin', '-f', 'f64le', '-ar', str(rate), '-ac', str(channels), '-i', '-']
    if filters: command += ['-af', ','.join(filters)]
    reference = float_samples(subprocess.run(command + ['-f', 'f64le', '-acodec', 'pcm_f64le', '-'], input=reversed_samples, stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=True).stdout)
    actual = float_samples(decoded_audio(path, 'f64le', 'pcm_f64le'))
    assert len(actual) == len(reference) > 0, f'{path}: reverse/speed/silence duration differs from independent processing'
    frames = len(reference) // channels
    fade_in = case['reverse_fade_in_us'] * rate / 1000000
    fade_out = case['reverse_fade_out_us'] * rate / 1000000
    gain = 10 ** (case['reverse_gain_centidb'] / 2000)
    def adjusted(index):
        frame = index // channels
        envelope = min(1, frame / fade_in if fade_in else 1, (frames - frame) / fade_out if fade_out else 1)
        return reference[index] * gain * max(0, envelope)
    error = max(abs(value - adjusted(index)) for index, value in enumerate(actual))
    assert error <= 3 / 32768, f'{path}: reversal/DSP order or sample content changed: {error}'


def check_h264_reframing(path, source):
    def units(media_path):
        data = run(["ffmpeg", "-v", "error", "-nostdin", "-i", str(media_path),
                    "-map", "0:v:0", "-c:v", "copy", "-bsf:v", "h264_mp4toannexb", "-f", "h264", "-"])
        parts = [unit for unit in re.split(b"\\x00{2,}\\x01", data) if unit]
        assert parts and any((unit[0] & 31) in range(1, 6) for unit in parts), f'{media_path}: no actual coded H264 pictures'
        return parts
    original, reframed = units(source), units(path)
    # SPS/PPS may be inserted at IDRs by packet reframing. Their complete values
    # and every other ordered NAL (including coded pictures/SEI) must be retained.
    assert {unit for unit in original if unit[0] & 31 in (7, 8)} == {unit for unit in reframed if unit[0] & 31 in (7, 8)}, f'{path}: reframing changed H264 parameters'
    assert [unit for unit in original if unit[0] & 31 not in (7, 8)] == [unit for unit in reframed if unit[0] & 31 not in (7, 8)], f'{path}: reframing changed coded H264 NAL units'
    def pictures(media_path):
        return run(["ffmpeg", "-v", "error", "-nostdin", "-i", str(media_path),
                    "-map", "0:v:0", "-fps_mode", "passthrough", "-pix_fmt", "yuv420p", "-f", "rawvideo", "-"])
    assert pictures(source) == pictures(path), f'{path}: copied H264 reframing changed decoded samples'
    before_times = decoded_video_timestamps(source, 0)
    after_times = decoded_video_timestamps(path, 0)
    assert len(before_times) == len(after_times) > 0, f'{path}: reframing changed presentation frame count'
    shift = after_times[0] - before_times[0]
    for before, after in zip(before_times, after_times):
        assert_close(after - shift, before, 0.002, f'{path}: reframing changed presentation cadence')
    original_audio = [stream for stream in probe(source)['streams'] if stream['codec_type'] == 'audio']
    output_audio = [stream for stream in probe(path)['streams'] if stream['codec_type'] == 'audio']
    if len(original_audio) == len(output_audio) == 1 and output_audio[0]['codec_name'].startswith('pcm_'):
        before_audio = decoded_video_timestamps(source, original_audio[0]['index'])
        after_audio = decoded_video_timestamps(path, output_audio[0]['index'])
        assert_close(after_audio[0] - after_times[0], before_audio[0] - before_times[0], 0.002,
                     f'{path}: AVI changed decoded audio/video alignment')




def check_metadata_expectations(path, info, expectations):
    for expected in expectations:
        if expected['scope'] == 'format':
            tags = info['format'].get('tags', {})
        else:
            assert expected['scope'] == 'stream', f'{path}: unknown metadata expectation scope'
            streams = [stream for stream in info['streams'] if stream['index'] == expected['stream_index']]
            assert len(streams) == 1, f'{path}: expected metadata stream is missing'
            tags = streams[0].get('tags', {})
        values = [value for key, value in tags.items() if key.casefold() == expected['key'].casefold()]
        if expected['value'] is None:
            assert not values, f"{path}: removed metadata {expected['key']} remains in {expected['scope']}"
        else:
            assert values == [expected['value']], f"{path}: embedded metadata {expected['key']} differs in {expected['scope']}: {values}"


def check_tones(path, expected_channels, expected_frequencies=None, samples=None):
    if samples is None:
        raw = run(["ffmpeg", "-v", "error", "-nostdin", "-i", str(path), "-map", "0:a:0",
                   "-ar", "48000", "-ac", str(expected_channels), "-f", "f32le", "-acodec", "pcm_f32le", "-"])
        samples = array.array("f")
        samples.frombytes(raw)
        if sys.byteorder != "little":
            samples.byteswap()
    assert len(samples) > 48000 * expected_channels, f"{path}: missing decoded tone samples"
    # Discard priming/tail regions; measure known frequencies from actual samples.
    begin, count = 12000, 24000
    for channel in range(expected_channels):
        values = samples[begin * expected_channels + channel:(begin + count) * expected_channels:expected_channels]
        rms = math.sqrt(sum(value * value for value in values) / len(values))
        assert 0.02 < rms < 0.3, f"{path}: silent/clipped tone channel {channel}: RMS {rms}"
        if expected_frequencies is not None:
            frequencies = expected_frequencies if expected_channels == 1 else [expected_frequencies[channel]]
        else:
            frequencies = [440, 660] if expected_channels == 1 else [[440], [660]][channel]
        for frequency in frequencies:
            cosine = sum(value * math.cos(2 * math.pi * frequency * i / 48000) for i, value in enumerate(values))
            sine = sum(value * math.sin(2 * math.pi * frequency * i / 48000) for i, value in enumerate(values))
            amplitude = 2 * math.hypot(cosine, sine) / len(values)
            assert amplitude > 0.02, f"{path}: expected {frequency} Hz missing in channel {channel}"


def verify_standard_float_stereo_wave(path, stream):
    # Standard two-channel WAVEFORMATEX has interleaved left/right samples.
    # FFmpeg deliberately writes ordinary IEEE-float tag 3 for mono/stereo;
    # ffprobe may omit a layout without WAVEFORMATEXTENSIBLE's explicit mask.
    # Verify this exact wire representation rather than accepting arbitrary
    # missing layouts. Multichannel files still require their declared mask.
    raw = path.read_bytes()
    assert raw[:4] == b'RIFF' and raw[8:12] == b'WAVE', f'{path}: missing standard WAV stereo representation'
    assert struct.unpack_from('<I', raw, 4)[0] + 8 == len(raw), f'{path}: unfinished RIFF extent'
    chunks = {}
    position = 12
    while position + 8 <= len(raw):
        name = raw[position:position + 4]
        size = struct.unpack_from('<I', raw, position + 4)[0]
        end = position + 8 + size
        assert end <= len(raw), f'{path}: truncated RIFF chunk'
        if name in (b'fmt ', b'fact', b'data'):
            assert name not in chunks, f'{path}: duplicate WAV structure'
            chunks[name] = raw[position + 8:end]
        position = end + (size & 1)
    assert position == len(raw) and all(name in chunks for name in (b'fmt ', b'fact', b'data')), f'{path}: incomplete WAV structure'
    fmt = chunks[b'fmt ']
    assert len(fmt) == 18, f'{path}: unexpected non-extensible stereo WAV header'
    tag, channels, rate, byte_rate, alignment, bits, extra = struct.unpack('<HHIIHHH', fmt)
    assert (tag, channels, rate, bits, extra) == (3, 2, int(stream['sample_rate']), 64, 0), f'{path}: missing IEEE float64 stereo declaration'
    assert stream['codec_name'] == 'pcm_f64le' and stream['channels'] == 2, f'{path}: decoder and stereo wire format disagree'
    assert alignment == 16 and byte_rate == rate * alignment, f'{path}: invalid stereo sample-frame packing'
    assert len(chunks[b'fact']) == 4 and len(chunks[b'data']) % alignment == 0, f'{path}: partial stereo samples'
    assert struct.unpack('<I', chunks[b'fact'])[0] == len(chunks[b'data']) // alignment > 0, f'{path}: float WAV sample count differs from its payload'


def decoded_audio(path, representation='s32le', codec='pcm_s32le'):
    return run(['ffmpeg', '-v', 'error', '-nostdin', '-i', str(path), '-map', '0:a:0',
                '-f', representation, '-acodec', codec, '-'])


def float_samples(raw):
    values = array.array('d')
    values.frombytes(raw)
    if sys.byteorder != 'little':
        values.byteswap()
    return values


def check_audio_speed(path, case):
    rate, channels = case['sample_rate'], case['channels']
    actual = float_samples(decoded_audio(path, 'f64le', 'pcm_f64le'))
    source = float_samples(decoded_audio(FIXTURES / case['speed_source'], 'f64le', 'pcm_f64le'))
    frames = len(actual) // channels
    ideal = len(source) / channels * 1000 / case['speed_milli']
    # WSOLA's boundary is content-dependent. Pinned atempo uses a power-of-two
    # rate/24 window; asetrate/resampling has only sample rounding here.
    window = 1 << max(0, (max(1, rate // 24) - 1).bit_length())
    tolerance = 2 * window if case['preserve_pitch'] else 2
    assert abs(frames - ideal) <= tolerance, f'{path}: transformed sample count {frames}, expected {ideal} ± {tolerance}'
    begin = min(frames // 4, rate // 4)
    count = min(frames // 4, rate // 4)
    assert count > rate // 20, f'{path}: missing audible speed samples'
    for channel in range(channels):
        values = actual[begin * channels + channel:(begin + count) * channels:channels]
        frequency = ([440, 660][channel] if channels == 2 else 440) * (1 if case['preserve_pitch'] else case['speed_milli'] / 1000)
        amplitude = 2 * math.hypot(
            sum(value * math.cos(2 * math.pi * frequency * i / rate) for i, value in enumerate(values)),
            sum(value * math.sin(2 * math.pi * frequency * i / rate) for i, value in enumerate(values))) / len(values)
        gain = 10 ** (case.get('speed_gain_centidb', 0) / 2000)
        assert 0.08 * gain < amplitude < 0.2 * gain, f'{path}: accepted pitch/channel tone {frequency} Hz is missing: {amplitude}'
    if 'speed_unfaded_output' in case:
        reference = float_samples(decoded_audio(case['speed_unfaded_output'], 'f64le', 'pcm_f64le'))
        assert len(actual) == len(reference), f'{path}: EOF fade changed transformed sample count'
        fade_in = case['speed_fade_in_us'] * rate / 1_000_000
        fade_out = case['speed_fade_out_us'] * rate / 1_000_000
        gain = 10 ** (case.get('speed_gain_centidb', 0) / 2000)
        def faded(index, value):
            sample = index // channels
            return value * gain * max(0, min(1, sample / fade_in, (frames - sample) / fade_out))
        error = max(abs(value - faded(index, reference[index])) for index, value in enumerate(actual))
        assert error <= 3 / 32768, f'{path}: speed fade does not reach the actual sample endpoint: {error}'
        peak = max(abs(value) for value in actual[-channels:])
        assert peak <= 2 / 32768, f'{path}: audible truncated EOF fade: last sample peak {peak}'
    elif not case['preserve_pitch']:
        # A separately installed tool performs the exact accepted representation,
        # including the integer-rate bridge needed at 11025 Hz × 0.5.
        speed = case['speed_milli']
        processing = rate if rate * speed % 1000 == 0 else math.ceil(rate / 48000) * 48000
        chain = (f'aresample={processing},' if processing != rate else '') + f'asetrate={processing * speed // 1000},aresample={rate}'
        raw = run(['ffmpeg', '-v', 'error', '-nostdin', '-i', str(FIXTURES / case['speed_source']),
                   '-af', chain, '-f', 'f64le', '-acodec', 'pcm_f64le', '-'])
        reference = float_samples(raw)
        assert len(reference) == len(actual), f'{path}: pitch-following sample sequence length differs from independent resampling'
        error = max(abs(a - b) for a, b in zip(actual, reference))
        assert error <= 3 / 32768, f'{path}: pitch-following samples/precision/channel order differ: {error}'


def reconstructed_audio(source, index, stream):
    rate, channels = int(stream['sample_rate']), stream['channels']
    frames_doc = json.loads(run(['ffprobe', '-v', 'error', '-select_streams', f'a:{index}',
                                '-show_frames', '-of', 'json', str(source)]))['frames']
    raw = run(['ffmpeg', '-v', 'error', '-nostdin', '-i', str(source), '-map', f'0:a:{index}',
               '-f', 'f64le', '-acodec', 'pcm_f64le', '-'])
    decoded = float_samples(raw)
    reconstructed = []
    consumed = 0
    start = float(stream.get('start_time', frames_doc[0]['best_effort_timestamp_time']))
    quantization = max(1, math.ceil(float(Fraction(stream['time_base'])) * rate))
    for frame in frames_doc:
        position = round((float(frame['best_effort_timestamp_time']) - start) * rate)
        count = int(frame['nb_samples'])
        current = len(reconstructed) // channels
        assert position >= current - quantization, f'{source}: fixture unexpectedly overlaps audio frames'
        if position > current + quantization:
            reconstructed.extend([0.0] * ((position - current) * channels))
        reconstructed.extend(decoded[consumed:consumed + count * channels])
        consumed += count * channels
    assert consumed == len(decoded), f'{source}: independent fixture frame/sample accounting differs'
    return reconstructed


def check_audio_speed_timing(path, case):
    source = FIXTURES / case['timing_speed_source']
    document = probe(source)
    source_origin = min(float(stream['start_time']) for stream in document['streams'])
    result = probe(path)
    speed = case['speed_milli'] / 1000
    for index, stream in enumerate(document['streams']):
        rate, channels = int(stream['sample_rate']), stream['channels']
        reconstructed = reconstructed_audio(source, index, stream)
        start = float(stream['start_time'])
        # Independent resampling of the timestamp-reconstructed PCM verifies the
        # actual long silence, not merely a container duration or first tone.
        command = ['ffmpeg', '-v', 'error', '-nostdin', '-f', 'f64le', '-ar', str(rate), '-ac', str(channels), '-i', '-',
                   '-af', f'asetrate={rate * case["speed_milli"] // 1000},aresample={rate}', '-f', 'f64le', '-acodec', 'pcm_f64le', '-']
        payload = array.array('d', reconstructed)
        if sys.byteorder != 'little': payload.byteswap()
        expected = float_samples(subprocess.run(command, input=payload.tobytes(), stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=True).stdout)
        actual = float_samples(run(['ffmpeg', '-v', 'error', '-nostdin', '-i', str(path), '-map', f'0:a:{index}', '-f', 'f64le', '-acodec', 'pcm_f64le', '-']))
        assert len(actual) == len(expected), f'{path}: speed dropped timestamp silence or track samples: {len(actual)} != {len(expected)}'
        assert max(abs(a - b) for a, b in zip(actual, expected)) <= 3 / 32768, f'{path}: independently reconstructed audio timeline differs'
        expected_start = (start - source_origin) / speed
        output_start = result['streams'][index].get('start_time')
        if output_start is None:
            output_frames = json.loads(run(['ffprobe', '-v', 'error', '-select_streams', f'a:{index}',
                                            '-show_frames', '-of', 'json', str(path)]))['frames']
            assert output_frames and 'best_effort_timestamp_time' in output_frames[0], f'{path}: missing independently decoded track origin'
            output_start = output_frames[0]['best_effort_timestamp_time']
        assert_close(float(output_start), expected_start, 0.0011, f'{path}: transformed track origin')
    if case['timing_speed_source'] == 'audio-gap.mkv':
        assert len(reconstructed) // channels >= rate * 3.9, 'Long-gap fixture no longer has a gap exceeding one second'


def check_silence_removal(path, case):
    source = FIXTURES / case['silence_source']
    stream = next(item for item in probe(source)['streams'] if item['codec_type'] == 'audio')
    rate, source_channels = int(stream['sample_rate']), stream['channels']
    channels, output_rate = case['channels'], case['sample_rate']
    input_layout = stream.get('channel_layout', 'mono' if source_channels == 1 else 'stereo')
    output_layout = case.get('channel_layout', 'mono' if channels == 1 else 'stereo')
    source_samples = reconstructed_audio(source, 0, stream)
    threshold = case['silence_threshold_centidb'] / 100
    pause = case['silence_pause_us'] / 1000000
    speed = case['silence_speed_milli'] / 1000
    # Independent maintained-filter reference starts from separately reconstructed
    # source samples, retaining every original channel before any downmix.
    filters = [f'aformat=sample_fmts=dbl:sample_rates={rate}:channel_layouts={input_layout}',
               f'silenceremove=start_periods=1:start_duration=0:start_threshold={threshold}dB:start_silence=0.02:start_mode=any:stop_periods=-1:stop_duration={pause}:stop_threshold={threshold}dB:stop_silence=0:stop_mode=all:detection=peak:window=0.02']
    if speed != 1:
        filters.append(f'atempo={speed}' if case['silence_preserve_pitch'] else f'asetrate={round(rate * speed)}')
    filters += [f'aresample={output_rate}', f'aformat=sample_fmts=dbl:sample_rates={output_rate}:channel_layouts={output_layout}']
    if case['silence_normalize']:
        filters += ['loudnorm=linear=false:I=-16:TP=-1:LRA=11', f'aresample={output_rate}',
                    f'aformat=sample_fmts=dbl:sample_rates={output_rate}:channel_layouts={output_layout}']
    payload = array.array('d', source_samples)
    if sys.byteorder != 'little': payload.byteswap()
    reference = float_samples(subprocess.run(['ffmpeg', '-v', 'error', '-nostdin', '-f', 'f64le',
                '-ar', str(rate), '-ac', str(source_channels), '-channel_layout', input_layout, '-i', '-',
                '-af', ','.join(filters), '-f', 'f64le', '-acodec', 'pcm_f64le', '-'],
                input=payload.tobytes(), stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=True).stdout)
    actual = float_samples(decoded_audio(path, 'f64le', 'pcm_f64le'))
    assert actual and all(math.isfinite(sample) for sample in actual), f'{path}: empty/non-finite silence-removal output'
    assert len(actual) == len(reference), f'{path}: actual cut/speed duration differs from independently reconstructed samples: {len(actual)} != {len(reference)}'
    frames = len(actual) // channels
    assert frames / output_rate < len(source_samples) / source_channels / rate / speed - 0.3, f'{path}: silence removal did not shorten actual sample duration'
    gain = 10 ** (case['silence_gain_centidb'] / 2000)
    fade_in = case['silence_fade_in_us'] * output_rate / 1000000
    fade_out = case['silence_fade_out_us'] * output_rate / 1000000
    def adjusted(index):
        frame = index // channels
        envelope = min(1, frame / fade_in if fade_in else 1, (frames - frame) / fade_out if fade_out else 1)
        return reference[index] * gain * max(0, envelope)
    if case.get('silence_lossy_target'):
        assert path.stat().st_size <= case['target_limit_bytes'], f'{path}: target was falsely marked attained'
        error = math.sqrt(sum((value - adjusted(index)) ** 2 for index, value in enumerate(actual)) / len(actual))
        assert error < 0.025, f'{path}: target encoding lost required cut media: RMSE {error}'
    else:
        error = max(abs(value - adjusted(index)) for index, value in enumerate(actual))
        assert error <= 3 / 32768, f'{path}: silence/speed/layout/normalization/gain/fade order differs from independent samples: {error}'
    if fade_out:
        assert max(abs(value) for value in actual[-channels:]) < 3 / 32768, f'{path}: actual shortened EOF fade did not finish'
    # Exact source-domain content check is independent of silenceremove itself:
    # every above-threshold sample pair must survive, in order, without mixing.
    if source_channels == channels and speed == 1 and not case['silence_normalize'] and gain == 1 and not fade_in and not fade_out and not case.get('silence_lossy_target'):
        linear = 10 ** (threshold / 20)
        def audible(samples):
            return [tuple(samples[index:index + channels]) for index in range(0, len(samples), channels)
                    if max(abs(value) for value in samples[index:index + channels]) > linear]
        original_audible, actual_audible = audible(source_samples), audible(actual)
        position = 0
        for sample in actual_audible:
            if position < len(original_audible) and sample == original_audible[position]:
                position += 1
            else:
                # The maintained filter can retain its first threshold-crossing
                # sample twice when joining leading padding. Only an identical
                # adjacent repeat is permissible; the separate exact reference
                # count/sample comparison still constrains the entire result.
                assert position > 0 and sample == original_audible[position - 1], f'{path}: silence removal introduced/reordered audible samples'
        assert position == len(original_audible), f'{path}: silence removal discarded audible channel samples'

    if case['silence_source'] == 'silence-channels.wav' and channels == 2 and speed == 1 and not case['silence_normalize'] and not case.get('silence_lossy_target'):
        right_only = sum(abs(actual[index]) < 3 / 32768 and abs(actual[index + 1]) > 0.03 for index in range(0, len(actual), 2))
        assert right_only > 35000, f'{path}: right-only audible content was discarded by a channel decision'


def measured_loudness(path):
    measured = subprocess.run(['ffmpeg', '-hide_banner', '-nostdin', '-threads', '1', '-i', str(path),
                               '-af', 'ebur128=peak=true:framelog=quiet', '-f', 'null', '-'],
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=True)
    text = measured.stderr.decode('utf-8', errors='replace')
    integrated = re.search(r'Integrated loudness:\s*I:\s*([-+0-9.inf]+) LUFS', text)
    peak = re.search(r'True peak:\s*Peak:\s*([-+0-9.inf]+) dBFS', text)
    assert integrated and peak, f'{path}: missing independent R128 measurement'
    return float(integrated[1]), float(peak[1])


def check_normalization(path, case):
    channels, rate = case['channels'], case['sample_rate']
    actual = float_samples(decoded_audio(path, 'f64le', 'pcm_f64le'))
    assert actual and all(math.isfinite(sample) for sample in actual), f'{path}: non-finite normalized samples'
    assert max(abs(sample) for sample in actual) < 0.99, f'{path}: normalization/manual gain lost peak protection'
    frames = len(actual) // channels
    if 'normalization_reference_output' in case:
        # Explicit gain and fades follow normalization. Compare every sample to
        # the actual unchanged normalized stage, including its true EOF length.
        reference = float_samples(decoded_audio(case['normalization_reference_output'], 'f64le', 'pcm_f64le'))
        assert len(actual) == len(reference), f'{path}: manual adjustments changed normalized duration'
        gain = 10 ** (case['normalization_gain_centidb'] / 2000)
        fade_in = case['normalization_fade_in_us'] * rate / 1_000_000
        fade_out = case['normalization_fade_out_us'] * rate / 1_000_000
        def expected(index):
            frame = index // channels
            envelope = min(1, frame / fade_in if fade_in else 1,
                           (frames - frame) / fade_out if fade_out else 1)
            return reference[index] * gain * max(0, envelope)
        error = max(abs(value - expected(index)) for index, value in enumerate(actual))
        assert error <= 3 / 32768, f'{path}: gain/fades were ignored, reordered before normalization or missed EOF: {error}'
        if fade_out:
            assert max(abs(value) for value in actual[-channels:]) <= 2 / 32768, f'{path}: normalized EOF fade is truncated'
        return
    integrated, true_peak = measured_loudness(path)
    source = FIXTURES / case['normalization_source']
    if case['normalization_source'] == 'normalization-modulated.wav':
        # Dynamic R128 follows running gated measurements; it does not promise
        # exact whole-file integrated LUFS across large level changes. Verify
        # the chosen algorithm against a separately executed real reference.
        with tempfile.TemporaryDirectory(prefix='velmux-normalization-reference-') as temporary:
            reference_path = Path(temporary) / 'dynamic.wav'
            run(['ffmpeg', '-v', 'error', '-nostdin', '-i', str(source), '-af',
                 f'loudnorm=linear=false:I=-16:TP=-1:LRA=11,aresample={rate}', '-c:a', 'pcm_f64le', str(reference_path)])
            reference_i, _ = measured_loudness(reference_path)
            assert_close(integrated, reference_i, 0.3, f'{path}: independently measured dynamic normalization LUFS')
            reference = float_samples(decoded_audio(reference_path, 'f64le', 'pcm_f64le'))
            assert len(actual) == len(reference), f'{path}: dynamic normalization changed reference duration'
            for begin in range(0, len(actual), rate * channels):
                actual_block = actual[begin:begin + rate * channels]
                reference_block = reference[begin:begin + rate * channels]
                actual_rms = math.sqrt(sum(sample * sample for sample in actual_block) / len(actual_block))
                reference_rms = math.sqrt(sum(sample * sample for sample in reference_block) / len(reference_block))
                assert abs(actual_rms / reference_rms - 1) < 0.03, f'{path}: dynamic normalization envelope differs from independent reference'
        original_i, _ = measured_loudness(source)
        assert abs(integrated - original_i) > 1.0, f'{path}: modulated audio was not normalized'
    else:
        assert_close(integrated, -16.0, 0.6, f'{path}: measured stationary normalization stage LUFS')
    assert math.isfinite(true_peak) and true_peak < 0.0, f'{path}: independently measured normalized output clips'
    if case['normalization_source'] in ('normalization-quiet.wav', 'normalization-loud.wav'):
        original, _ = measured_loudness(source)
        assert abs(original + 16) > 7, f'{source}: loudness fixture no longer challenges normalization'
        assert abs(integrated + 16) < abs(original + 16) / 5, f'{path}: real integrated loudness did not approach the accepted stage target'
    begin = frames // 4
    count = min(frames // 4, rate // 2)
    assert count > rate // 20, f'{path}: missing normalized media content'
    for channel, frequency in enumerate(case['normalization_frequencies']):
        values = actual[begin * channels + channel:(begin + count) * channels:channels]
        amplitude = 2 * math.hypot(
            sum(value * math.cos(2 * math.pi * frequency * index / rate) for index, value in enumerate(values)),
            sum(value * math.sin(2 * math.pi * frequency * index / rate) for index, value in enumerate(values))) / len(values)
        assert amplitude > 0.005, f'{path}: normalization lost/reordered channel {channel} tone {frequency} Hz'


def decoded_video_pixels(path, pixel):
    # Preserve one output picture per decoded frame, independently of the CLI's
    # default frame synchronization and the container's nominal frame rate.
    return run(['ffmpeg', '-v', 'error', '-nostdin', '-threads', '1', '-noautorotate', '-i', str(path),
                '-map', '0:v:0', '-pix_fmt', pixel, '-fps_mode', 'passthrough', '-f', 'rawvideo', '-'])


def decoded_video_timestamps(path, stream_index):
    frames = json.loads(run(['ffprobe', '-v', 'error', '-select_streams', str(stream_index),
                             '-show_frames', '-show_entries', 'frame=best_effort_timestamp_time',
                             '-of', 'json', str(path)]))['frames']
    assert frames and all('best_effort_timestamp_time' in frame for frame in frames), f'{path}: missing independently decoded frame timing'
    return [float(frame['best_effort_timestamp_time']) for frame in frames]


def spatial_frame_bytes(stream, pixel):
    assert pixel in ('yuv420p', 'yuv420p10le', 'yuv422p10le'), f'Unhandled spatial reference pixel format: {pixel}'
    width, height = stream['width'], stream['height']
    chroma_height = height if pixel == 'yuv422p10le' else (height + 1) // 2
    return (width * height + 2 * ((width + 1) // 2) * chroma_height) * (2 if '10le' in pixel else 1)


def spatial_plane(data, width, height, sample_bytes, quarter, horizontal=False, vertical=False):
    out_w, out_h = (height, width) if quarter % 2 else (width, height)
    output = bytearray(len(data))
    for y in range(height):
        for x in range(width):
            if quarter == 0: xx, yy = x, y
            elif quarter == 1: xx, yy = height - 1 - y, x
            elif quarter == 2: xx, yy = width - 1 - x, height - 1 - y
            else: xx, yy = y, width - 1 - x
            if horizontal: xx = out_w - 1 - xx
            if vertical: yy = out_h - 1 - yy
            begin = (y * width + x) * sample_bytes
            target = (yy * out_w + xx) * sample_bytes
            output[target:target + sample_bytes] = data[begin:begin + sample_bytes]
    return bytes(output), out_w, out_h


def display_matrix(stream):
    entry = next((side for side in stream.get('side_data_list', []) if side['side_data_type'] == 'Display Matrix'), None)
    if entry is None: return None
    return [int(value) for line in entry['displaymatrix'].strip().splitlines()
            for value in line.split(':', 1)[1].split()]


def check_spatial_video(path, case, info):
    source_path = FIXTURES / case['source']
    source_info = probe(source_path, packets=True)
    source = next(stream for stream in source_info['streams'] if stream['codec_type'] == 'video' and not stream.get('disposition', {}).get('attached_pic'))
    result = next(stream for stream in info['streams'] if stream['codec_type'] == 'video' and not stream.get('disposition', {}).get('attached_pic'))
    if case.get('spatial_preserve_source_orientation'):
        assert display_matrix(result) == display_matrix(source), f'{path}: legacy orientation was unexpectedly baked or discarded'
        return
    if case['spatial_baked']:
        assert display_matrix(result) in (None, [65536, 0, 0, 0, 65536, 0, 0, 0, 1 << 30]), f'{path}: baked orientation remains in display metadata'
        assert float(result.get('tags', {}).get('rotate', 0)) == 0, f'{path}: stale rotation tag'
    before_video = [packet for packet in source_info['packets'] if packet['stream_index'] == source['index']]
    after_video = [packet for packet in info['packets'] if packet['stream_index'] == result['index']]
    assert len(before_video) == len(after_video) > 0, f'{path}: video packet count changed: {len(before_video)} -> {len(after_video)}'
    before_pts = sorted(float(packet['pts_time']) for packet in before_video)
    after_pts = sorted(float(packet['pts_time']) for packet in after_video)
    timeline_shift = after_pts[0] - before_pts[0]
    for first, second in zip(before_pts, after_pts):
        assert_close(second - timeline_shift, first, 0.002, f'{path}: spatial video packet presentation timing')
    source_frames = decoded_video_timestamps(source_path, source['index'])
    result_frames = decoded_video_timestamps(path, result['index'])
    assert len(source_frames) == len(result_frames) == len(before_video), f'{path}: independently decoded picture count changed: source={len(source_frames)}, output={len(result_frames)}, packets={len(before_video)}'
    for first, second in zip(source_frames, result_frames):
        assert_close(second - timeline_shift, first, 0.002, f'{path}: spatial decoded picture presentation timing')
    sar = Fraction(result.get('sample_aspect_ratio', '1:1').replace(':', '/'))
    assert sar == Fraction(case['spatial_sar']), f'{path}: physical spatial output has incorrect pixel aspect ratio'
    pixel = case.get('spatial_pixel_format', 'yuv420p')
    actual = decoded_video_pixels(path, pixel)
    actual_frame_bytes = spatial_frame_bytes(result, pixel)
    assert len(actual) == len(result_frames) * actual_frame_bytes, f'{path}: raw decode extent disagrees with decoded pictures: actual={len(actual)} bytes, expected={len(result_frames)} * {actual_frame_bytes} bytes'
    if case.get('spatial_same_depth_promotion'):
        expected = run(['ffmpeg', '-v', 'error', '-nostdin', '-threads', '1', '-noautorotate', '-i', str(source_path),
                        '-map', '0:v:0', '-vf', 'format=pix_fmts=yuv444p10le,transpose=clock,scale=90:160:flags=bicubic,format=pix_fmts=yuv422p10le',
                        '-pix_fmt', pixel, '-fps_mode', 'passthrough', '-f', 'rawvideo', '-'])
    else:
        original = decoded_video_pixels(source_path, pixel)
        assert len(original) == len(source_frames) * spatial_frame_bytes(source, pixel), f'{source_path}: raw source decode extent disagrees with {len(source_frames)} decoded pictures: {len(original)} bytes'
        width, height = source['width'], source['height']
        sample_bytes = 2 if '10le' in pixel else 1
        planes = [(width, height), ((width + 1) // 2, (height + 1) // 2), ((width + 1) // 2, (height + 1) // 2)]
        frame_bytes = sum(w * h * sample_bytes for w, h in planes)
        assert len(original) % frame_bytes == 0, f'{source_path}: partial decoded source frame'
        expected = bytearray()
        for frame in range(len(original) // frame_bytes):
            position = frame * frame_bytes
            for w, h in planes:
                length = w * h * sample_bytes
                plane = original[position:position + length]
                plane, w, h = spatial_plane(plane, w, h, sample_bytes, case['spatial_source_clockwise'], case['spatial_source_horizontal'])
                plane, w, h = spatial_plane(plane, w, h, sample_bytes, case['spatial_clockwise'], case['spatial_horizontal'], case['spatial_vertical'])
                expected.extend(plane)
                position += length
    assert len(actual) == len(expected) > 0, f'{path}: spatial processing changed frame count or media extent: actual={len(actual)} bytes, expected={len(expected)} bytes, source pictures={len(source_frames)}, output pictures={len(result_frames)}'
    if case['spatial_exact_planes']:
        assert actual == expected, f'{path}: decoded planes do not match independent pixel-coordinate permutation'
    else:
        a, b = array.array('H'), array.array('H')
        a.frombytes(actual); b.frombytes(expected)
        if sys.byteorder != 'little': a.byteswap(); b.byteswap()
        assert any(value % 4 for value in a), f'{path}: spatial route reduced genuine ten-bit precision'
        error = math.sqrt(sum((x - y) ** 2 for x, y in zip(a, b)) / len(a))
        assert error < (1.5 if case.get('spatial_same_depth_promotion') else 32), f'{path}: spatial ten-bit content differs from independent reference: {error}'
    if case.get('spatial_preserve_auxiliary'):
        for kind in ['audio', 'subtitle']:
            before = [stream for stream in source_info['streams'] if stream['codec_type'] == kind]
            after = [stream for stream in info['streams'] if stream['codec_type'] == kind]
            assert len(before) == len(after), f'{path}: spatial operation lost auxiliary tracks'
            for src, dst in zip(before, after):
                assert src['codec_name'] == dst['codec_name'], f'{path}: auxiliary codec changed'
                for key in ['language', 'title']:
                    assert src.get('tags', {}).get(key) == dst.get('tags', {}).get(key), f'{path}: auxiliary {key} changed'
                for key in ['default', 'forced', 'hearing_impaired', 'visual_impaired']:
                    assert src.get('disposition', {}).get(key) == dst.get('disposition', {}).get(key), f'{path}: auxiliary {key} disposition changed'
                old = [packet for packet in source_info['packets'] if packet['stream_index'] == src['index']]
                new = [packet for packet in info['packets'] if packet['stream_index'] == dst['index']]
                assert old and [packet['data_hash'] for packet in old] == [packet['data_hash'] for packet in new], f'{path}: auxiliary packet payloads changed'
                for first, second in zip(old, new):
                    assert_close(float(second['pts_time']) - timeline_shift, float(first['pts_time']), 0.002, f'{path}: auxiliary packet timing and video synchronization')
        # A muxer may shift the entire presentation to accommodate copied AAC
        # priming. Chapters must follow the same measured video shift exactly.
        chapter_shift = (min(int(packet['pts']) for packet in after_video) * Fraction(result['time_base'])
                         - min(int(packet['pts']) for packet in before_video) * Fraction(source['time_base']))
        assert len(info['chapters']) == len(source_info['chapters']), f'{path}: chapter count changed'
        for first, second in zip(source_info['chapters'], info['chapters']):
            assert first.get('tags') == second.get('tags'), f'{path}: chapter metadata changed'
            for boundary in ['start', 'end']:
                actual = int(second[boundary]) * Fraction(second['time_base'])
                expected = int(first[boundary]) * Fraction(first['time_base'])
                assert actual - chapter_shift == expected, f'{path}: chapter {boundary} lost exact video-relative timing'


def described_aiff_pcm(path, case):
    """Check actual CoreAudio labels and decode PCM without guessing speakers.

    Unpatched independent FFmpeg may not recognize CoreAudio rear labels 33/34.
    Parse their standard CHAN descriptions and SSND samples independently; never
    accept that decoder's guessed layout as evidence of physical speaker identity.
    """
    raw = path.read_bytes()
    assert raw[:4] == b'FORM' and raw[8:12] in (b'AIFF', b'AIFC'), path
    assert struct.unpack_from('>I', raw, 4)[0] == len(raw) - 8, f'{path}: unfinished AIFF FORM'
    chunks = {}
    position = 12
    while position + 8 <= len(raw):
        tag = raw[position:position + 4]
        size = struct.unpack_from('>I', raw, position + 4)[0]
        end = position + 8 + size
        assert end <= len(raw), f'{path}: truncated AIFF chunk'
        assert tag not in chunks, f'{path}: duplicate AIFF chunk'
        chunks[tag] = raw[position + 8:end]
        position = end + (size & 1)
    assert position == len(raw), f'{path}: unparsed AIFF bytes'
    common, chan, sound = (chunks[key] for key in (b'COMM', b'CHAN', b'SSND'))
    channels, frames, bits = struct.unpack_from('>HIH', common)
    exponent, mantissa = struct.unpack_from('>HQ', common, 8)
    assert exponent < 0x7fff and mantissa > 0, f'{path}: invalid AIFF sample rate'
    rate = math.ldexp(mantissa, exponent - 16383 - 63)
    assert channels == case['channels'] and rate == case['sample_rate'], path
    layout, bitmap, count = struct.unpack_from('>III', chan)
    assert layout == bitmap == 0 and count == channels and len(chan) == 12 + count * 20, f'{path}: missing exact speaker descriptions'
    labels = []
    for index in range(count):
        label, flags, x, y, z = struct.unpack_from('>IIIII', chan, 12 + 20 * index)
        assert flags == x == y == z == 0, f'{path}: unexpected coordinate speaker mapping'
        labels.append(label)
    expected = {'5.1': [1, 2, 3, 4, 33, 34], '5.1(side)': [1, 2, 3, 4, 5, 6],
                '7.1': [1, 2, 3, 4, 33, 34, 5, 6]}[case['channel_layout']]
    assert labels == expected, f'{path}: actual CoreAudio speaker identities/order changed: {labels}'
    offset, block = struct.unpack_from('>II', sound)
    assert block == 0, f'{path}: unsupported blocked AIFF PCM'
    pcm = sound[8 + offset:]
    width = (bits + 7) // 8
    assert len(pcm) == frames * channels * width, f'{path}: AIFF sample count/precision changed'
    compression = common[18:22] if raw[8:12] == b'AIFC' else b'NONE'
    if compression.lower() in (b'fl32', b'fl64'):
        assert bits == (32 if compression.lower() == b'fl32' else 64), path
        values = [item[0] for item in struct.iter_unpack('>f' if bits == 32 else '>d', pcm)]
        integer = None
    else:
        assert compression in (b'NONE', b'twos', b'sowt') and bits in (8, 16, 24, 32), path
        order = 'little' if compression == b'sowt' else 'big'
        integers = [int.from_bytes(pcm[index:index + width], order, signed=True) for index in range(0, len(pcm), width)]
        values = [value / 2 ** (bits - 1) for value in integers]
        integer = b''.join((value << (32 - bits)).to_bytes(4, 'little', signed=True) for value in integers)
    assert values and all(math.isfinite(value) and abs(value) <= 1 for value in values), path
    return {'values': values, 's32': integer, 'frames': frames, 'labels': labels, 'bits': bits}


def verify_aiff_decoding(path, frames):
    # Decode the whole AIFF with independent libavcodec through ffprobe. This
    # needs no resampling/filter graph that could guess or relabel unknown labels.
    decoded = subprocess.run(['ffprobe', '-v', 'error', '-err_detect', 'explode', '-select_streams', 'a:0',
                              '-show_frames', '-of', 'json', str(path)], stdout=subprocess.PIPE,
                             stderr=subprocess.PIPE, check=True)
    assert not decoded.stderr.strip(), f'{path}: independent AIFF decoding reported errors: {decoded.stderr.decode()}'
    decoded_frames = json.loads(decoded.stdout)['frames']
    assert sum(int(frame['nb_samples']) for frame in decoded_frames) == frames, f'{path}: independently decoded AIFF sample count changed'


def first_rgb(path, width, height, start=0, tone_map=False):
    filters = []
    if tone_map:
        filters += ["zscale=t=linear:npl=100", "format=gbrpf32le", "zscale=p=bt709",
                    "tonemap=tonemap=hable:desat=0", "zscale=t=bt709:m=bt709:r=limited", "format=yuv420p"]
    filters.append(f"scale={width}:{height}:flags=bicubic")
    # Decode the first presentation frame sequentially. An unnecessary demuxer
    # seek to zero can skip an FLV's initial keyframe when reordered video and
    # audio have different positive starting timestamps.
    seek = ["-ss", str(start)] if start > 0 else []
    return run(["ffmpeg", "-v", "error", "-nostdin", "-threads", "1", *seek,
                "-i", str(path), "-map", "0:v:0", "-vf", ",".join(filters),
                "-frames:v", "1", "-pix_fmt", "rgb24", "-f", "rawvideo", "-"])


def rgb_error(actual, expected):
    assert len(actual) == len(expected) and actual, "A selected preview frame was not decoded"
    return math.sqrt(sum((a - b) ** 2 for a, b in zip(actual, expected)) / len(actual))


def check_case(case):
    path = Path(case["path"])
    assert path.is_file() and path.stat().st_size > 64, f"Missing/nontrivial output: {path}"
    info = probe(path, packets=True)
    check_metadata_expectations(path, info, case.get('metadata_expectations', []))
    if "container" in case:
        assert case["container"] in info["format"]["format_name"].split(','), f"{path}: output container differs from the accepted format"
    pictures = [stream for stream in info["streams"] if stream["codec_type"] == "video" and stream.get("disposition", {}).get("attached_pic")]
    video = [stream for stream in info["streams"] if stream["codec_type"] == "video" and not stream.get("disposition", {}).get("attached_pic")]
    audio = [stream for stream in info["streams"] if stream["codec_type"] == "audio"]
    described_aiff = None
    if 'channel_layout' in case and 'aiff' in info['format']['format_name'].split(','):
        described_aiff = described_aiff_pcm(path, case)
        verify_aiff_decoding(path, described_aiff['frames'])
        AIFF_LAYOUT_EVIDENCE.append({'path': str(path.relative_to(OUTPUTS)),
                                    'coreaudio_labels': described_aiff['labels'],
                                    'verified_layout': case['channel_layout'],
                                    'independent_ffprobe_layout': audio[0].get('channel_layout'),
                                    'decoded_sample_frames': described_aiff['frames'],
                                    'verification': 'Exact CHAN speaker identities, independent PCM values and full ffprobe decoding'})
    if "attached_picture_codec" in case:
        assert len(pictures) == 1 and pictures[0]["codec_name"] == case["attached_picture_codec"], f"{path}: attached artwork changed"
        assert (pictures[0]["width"], pictures[0]["height"]) == (32, 32), f"{path}: artwork geometry changed"
    else:
        assert not pictures, f"{path}: unexpected attached artwork"
    if "video_codec" in case:
        assert len(video) == 1 and video[0]["codec_name"] == case["video_codec"], path
        assert (video[0]["width"], video[0]["height"]) == (case["width"], case["height"]), path
        for property_name, expected_name in [('pix_fmt', 'pixel_format'), ('color_transfer', 'color_transfer'),
                                               ('color_primaries', 'color_primaries'), ('color_space', 'color_space')]:
            if expected_name in case:
                assert video[0].get(property_name) == case[expected_name], f'{path}: {property_name} differs from accepted representation'
        if "display_aspect_ratio" in case:
            actual = Fraction(video[0]["display_aspect_ratio"].replace(":", "/"))
            assert_close(float(actual), float(Fraction(case["display_aspect_ratio"])), 0.0001, f"{path}: display aspect ratio")
        if "frame_rate" in case:
            assert_close(float(Fraction(video[0]["avg_frame_rate"])), case["frame_rate"], 0.01, f"{path}: frame rate")
            packets = media_packets(info, "video")
            timestamps = (sorted(float(packet["pts_time"]) for packet in packets)
                          if all("pts_time" in packet for packet in packets)
                          else decoded_video_timestamps(path, video[0]['index']))
            for before, after in zip(timestamps, timestamps[1:]):
                assert_close(after - before, 1 / case["frame_rate"], 0.0001, f"{path}: frame presentation interval")
    else:
        assert not video, f"{path}: unexpected video in audio output"
    assert [stream["codec_name"] for stream in audio] == case.get("audio_codecs", []), path
    for stream in audio:
        assert int(stream["sample_rate"]) == case["sample_rate"], path
        assert stream["channels"] == case["channels"], path
        if 'audio_bit_rate' in case:
            assert int(stream.get('bit_rate', 0)) == case['audio_bit_rate'], f'{path}: encoded audio bitrate differs from the visible accepted control'
        if 'channel_layout' in case:
            if described_aiff is None:
                if (case.get('silence_source') and case['channel_layout'] == 'stereo'
                        and stream.get('channel_layout') is None and stream['codec_name'] == 'pcm_f64le'
                        and 'wav' in info['format']['format_name'].split(',')):
                    verify_standard_float_stereo_wave(path, stream)
                else:
                    assert stream.get('channel_layout') == case['channel_layout'], f'{path}: speaker layout changed'
        if 'audio_bits' in case:
            bits = int(stream.get('bits_per_raw_sample', 0) or stream.get('bits_per_sample', 0))
            assert bits == case['audio_bits'], f'{path}: sample precision changed: {bits}'
    if 'estimated_pcm_payload_bytes' in case:
        # Measure the produced sample payload independently of Rust's estimate
        # and distinguish it from container/metadata bytes in the saved file.
        assert len(audio) == 1 and audio[0]['codec_name'] == 'pcm_s24le', path
        payload = decoded_audio(path, 's24le', 'pcm_s24le')
        assert len(payload) == case['estimated_pcm_payload_bytes'], f'{path}: actual PCM payload differs from the sample-count projection'
        assert path.stat().st_size > len(payload), f'{path}: media payload was misrepresented as finalized file bytes'
    if "duration" in case:
        duration = float(info["format"]["duration"])
        if case.get("gapless_duration"):
            assert len(audio) == 1 and audio[0]["codec_name"] == "mp3", path
            # Low-rate MPEG audio has a sizeable coded priming/tail interval.
            # Require actual skip/discard metadata and exact independently
            # decoded sample count rather than widening a duration tolerance.
            packets = media_packets(info, "audio")
            skipped = sum(int(side.get("skip_samples", 0)) + int(side.get("discard_padding", 0))
                          for packet in packets for side in packet.get("side_data_list", [])
                          if side.get("side_data_type") == "Skip Samples")
            rate = int(audio[0]["sample_rate"])
            assert 0 < skipped < rate // 2, f"{path}: missing/unreasonable gapless padding"
            # New ffprobe versions already subtract padding from format.duration.
            # Derive coded time from actual rational packet durations so padding
            # is removed exactly once, independent of that header convention.
            assert packets and all(int(packet.get("duration", 0)) > 0 for packet in packets), f"{path}: missing coded MP3 timing"
            base = Fraction(audio[0]["time_base"])
            for previous, current in zip(packets, packets[1:]):
                assert int(current["pts"]) == int(previous["pts"]) + int(previous["duration"]), f"{path}: noncontiguous coded MP3 timeline"
            coded = sum(int(packet["duration"]) * base for packet in packets)
            assert_close(float(coded - Fraction(skipped, rate)), case["duration"], 1 / rate, f"{path}: playable duration")
        else:
            assert_close(duration, case["duration"], case.get("duration_tolerance", 0.15), str(path))
    if "decoded_samples" in case:
        if described_aiff is not None:
            assert described_aiff['frames'] == case['decoded_samples'], f'{path}: AIFF decoded sample count changed'
        else:
            raw = run(["ffmpeg", "-v", "error", "-nostdin", "-i", str(path), "-map", "0:a:0", "-f", "f32le", "-acodec", "pcm_f32le", "-"])
            assert len(raw) == case["decoded_samples"] * case["channels"] * 4, f"{path}: decoded sample count changed"
    if "duration_range" in case:
        lower, upper = case["duration_range"]
        assert lower <= float(info["format"]["duration"]) <= upper, f"{path}: preview is not bounded to its selected interval"
    if "reported_preview_duration_us" in case:
        assert_close(float(info["format"]["duration"]), case["reported_preview_duration_us"] / 1_000_000, 0.15, f"{path}: reported preview duration")
    if described_aiff is None:
        run(["ffmpeg", "-v", "error", "-xerror", "-err_detect", "explode", "-nostdin", "-threads", "1",
             "-i", str(path), "-map", "0:v?", "-map", "0:a?", "-f", "null", "-"])
    if case.get("tones"):
        check_tones(path, case["channels"], case.get("tone_frequencies"),
                    described_aiff['values'] if described_aiff is not None else None)
    if 'reverse_source' in case:
        check_audio_reversal(path, case)
    if 'exact_audio_source' in case:
        actual = described_aiff['s32'] if described_aiff is not None else decoded_audio(path)
        expected = decoded_audio(FIXTURES / case['exact_audio_source'])
        assert actual and actual == expected, f'{path}: lossless encoding changed sample values, speaker order or duration'
    if 'spatial_baked' in case or case.get('spatial_preserve_source_orientation'):
        check_spatial_video(path, case, info)
    if 'normalization_source' in case:
        check_normalization(path, case)
    if 'speed_source' in case:
        check_audio_speed(path, case)
    if 'composition_source' in case:
        check_audio_composition(path, case, info)
    if 'silence_source' in case:
        check_silence_removal(path, case)
    if 'timing_speed_source' in case:
        check_audio_speed_timing(path, case)
    if 'adjusted_audio_source' in case:
        actual = float_samples(decoded_audio(path, 'f64le', 'pcm_f64le'))
        original = float_samples(decoded_audio(FIXTURES / case['adjusted_audio_source'], 'f64le', 'pcm_f64le'))
        assert len(actual) == len(original) > 0, f'{path}: gain/fades or limiter lookahead changed sample count'
        gain = 10 ** (case['gain_centidb'] / 2000)
        if case['gain_centidb'] == 2400:
            peak = max(abs(value) for value in actual)
            assert 0.8 < peak <= 0.95005, f'{path}: positive gain did not apply bounded peak protection: {peak}'
            assert max(abs(value * gain) for value in original) > 1.5, 'The peak-protection fixture must actually exceed full scale'
        else:
            channels, rate = case['channels'], case['sample_rate']
            frames = len(original) // channels
            fade_in = case['fade_in_us'] * rate / 1_000_000
            fade_out = case['fade_out_us'] * rate / 1_000_000
            def reference(index, value):
                frame = index // channels
                envelope = min(1, frame / fade_in if fade_in else 1,
                               (frames - frame) / fade_out if fade_out else 1)
                return value * gain * max(0, envelope)
            error = max(abs(value - reference(index, original[index])) for index, value in enumerate(actual))
            assert error <= 2 / 32768, f'{path}: decoded gain/fade envelope, timing or channel order differs: {error}'
    if 'pcm_precision_source' in case:
        actual = described_aiff['values'] if described_aiff is not None else float_samples(decoded_audio(path, 'f64le', 'pcm_f64le'))
        expected = float_samples(decoded_audio(FIXTURES / case['pcm_precision_source'], 'f64le', 'pcm_f64le'))
        assert len(actual) == len(expected) > 0, f'{path}: PCM conversion changed sample count or channel count'
        tolerance = 2.0 ** (1 - case['pcm_quantization_bits'])
        assert max(abs(a - b) for a, b in zip(actual, expected)) <= tolerance, f'{path}: PCM samples exceed explicit quantization error or channels were reordered'
    if 'ten_bit_reference' in case:
        def decoded_ten_bit(media):
            raw = run(['ffmpeg', '-v', 'error', '-nostdin', '-threads', '1', '-i', str(media),
                       '-map', '0:v:0', '-pix_fmt', 'yuv420p10le', '-f', 'rawvideo', '-'])
            values = array.array('H')
            values.frombytes(raw)
            if sys.byteorder != 'little':
                values.byteswap()
            return values
        actual = decoded_ten_bit(path)
        expected = decoded_ten_bit(FIXTURES / case['ten_bit_reference'])
        assert len(actual) == len(expected) == case['width'] * case['height'] * 3 // 2 * 12, f'{path}: ten-bit frame content/count changed'
        assert any(value % 4 for value in expected), 'Independent ten-bit fixture lacks low-bit content'
        assert any(value % 4 for value in actual), f'{path}: decoded output contains only promoted eight-bit samples'
        error = math.sqrt(sum((a - b) ** 2 for a, b in zip(actual, expected)) / len(actual))
        assert error < 32, f'{path}: ten-bit decoded content differs from source: RMSE={error}'
    if case.get('hdr10_elementary_sei'):
        # Probe decoded elementary HEVC, excluding all MP4/TS container-side
        # metadata. These side data must come from actual encoded SEI NAL units.
        coded_pictures = []
        for media in [FIXTURES / case['source'], path]:
            elementary = run(['ffmpeg', '-v', 'error', '-nostdin', '-i', str(media), '-map', '0:v:0',
                              '-c:v', 'copy', '-bsf:v', 'hevc_mp4toannexb', '-f', 'hevc', '-'])
            vcl = [nal for nal in re.split(b'\x00\x00(?:\x00)?\x01', elementary) if len(nal) >= 2 and ((nal[0] >> 1) & 63) <= 31]
            assert len(vcl) >= 12, f'{media}: missing HEVC coded pictures'
            coded_pictures.append(vcl)
            decoded = subprocess.run(['ffprobe', '-v', 'error', '-f', 'hevc', '-show_frames', '-of', 'json', '-'],
                                     input=elementary, stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=True)
            frames = json.loads(decoded.stdout)['frames']
            sides = [side for frame in frames for side in frame.get('side_data_list', [])]
            mastering = [side for side in sides if side['side_data_type'] == 'Mastering display metadata']
            light = [side for side in sides if side['side_data_type'] == 'Content light level metadata']
            assert len(frames) == 12 and mastering and light, f'{media}: missing decoded HDR10 elementary SEI'
            expected_mastering = {'red_x': '34000/50000', 'red_y': '16000/50000',
                                  'green_x': '13250/50000', 'green_y': '34500/50000',
                                  'blue_x': '7500/50000', 'blue_y': '3000/50000',
                                  'white_point_x': '15635/50000', 'white_point_y': '16450/50000',
                                  'max_luminance': '10000000/10000', 'min_luminance': '50/10000'}
            for entry in mastering:
                assert all(Fraction(entry.get(key, '0')) == Fraction(value) for key, value in expected_mastering.items()), f'{media}: mastering SEI values changed'
            assert all(entry.get('max_content') == 1000 and entry.get('max_average') == 400 for entry in light), f'{media}: MaxCLL/MaxFALL SEI changed'
        assert coded_pictures[0] != coded_pictures[1], f'{path}: HEVC frames were only remuxed instead of re-encoded'
    if "quality_reference" in case:
        def decoded_luma(media):
            return run(["ffmpeg", "-v", "error", "-nostdin", "-i", str(media), "-map", "0:v:0",
                        "-pix_fmt", "gray", "-f", "rawvideo", "-"])
        reference = decoded_luma(case["quality_reference"])
        higher = decoded_luma(path)
        lower_path = Path(case["lower_quality_output"])
        lower = decoded_luma(lower_path)
        assert len(reference) == len(higher) == len(lower) > 0, f"{path}: quality changed frame count/geometry"
        higher_error = sum((a - b) ** 2 for a, b in zip(reference, higher)) / len(reference)
        lower_error = sum((a - b) ** 2 for a, b in zip(reference, lower)) / len(reference)
        assert higher_error < lower_error, f"{path}: the higher quality control did not improve decoded fidelity"
        assert path.stat().st_size > lower_path.stat().st_size, f"{path}: quality control produced no measurable size difference"
    if "lower_bitrate_output" in case:
        lower_path = Path(case["lower_bitrate_output"])
        lower_audio = [stream for stream in probe(lower_path)["streams"] if stream["codec_type"] == "audio"]
        assert int(audio[0]["bit_rate"]) > int(lower_audio[0]["bit_rate"]) * 1.2, f"{path}: explicit AAC bitrate did not change measured output rate"
        assert path.stat().st_size > lower_path.stat().st_size, f"{path}: bitrate control produced no measurable size difference"
    if case.get("source"):
        source = probe(FIXTURES / case["source"], packets=True)
        if "attached_picture_codec" in case:
            original_pictures = [stream for stream in source["streams"] if stream.get("disposition", {}).get("attached_pic")]
            assert len(original_pictures) == 1, f"{path}: missing independent source artwork"
            before = [packet["data_hash"] for packet in source["packets"] if packet["stream_index"] == original_pictures[0]["index"]]
            after = [packet["data_hash"] for packet in info["packets"] if packet["stream_index"] == pictures[0]["index"]]
            assert len(before) == 1 and before == after, f"{path}: copied artwork payload changed"
            assert first_rgb(path, 32, 32) == first_rgb(FIXTURES / case["source"], 32, 32), f"{path}: decoded artwork changed"
        if case.get('preserve_audio_packets'):
            before = [packet['data_hash'] for packet in media_packets(source, 'audio')]
            after = [packet['data_hash'] for packet in media_packets(info, 'audio')]
            assert before and before == after, f'{path}: Original/Automatic changed compatible encoded audio payloads'
        if case.get("preserve_h264_nalus"):
            check_h264_reframing(path, FIXTURES / case["source"])
        if case.get("preserve_video_packets"):
            original = media_packets(source, "video")
            result = media_packets(info, "video")
            assert len(original) == len(result), f"{path}: changed copied frame/packet count"
            assert [packet["data_hash"] for packet in original] == [packet["data_hash"] for packet in result], f"{path}: copied compressed video payload changed"
            if all("pts_time" in packet for packet in original + result):
                before_times = [float(packet["pts_time"]) for packet in original]
                after_times = [float(packet["pts_time"]) for packet in result]
            else:
                # ASF may expose DTS without packet PTS. Require actual decoded
                # presentation timestamps rather than substituting decode order.
                source_video = next(stream for stream in source['streams'] if stream['codec_type'] == 'video' and not stream.get('disposition', {}).get('attached_pic'))
                before_times = decoded_video_timestamps(FIXTURES / case["source"], source_video['index'])
                after_times = decoded_video_timestamps(path, video[0]['index'])
            assert len(before_times) == len(after_times) > 0, f'{path}: copied presentation frame count changed'
            shift = after_times[0] - before_times[0]
            for before, after in zip(before_times, after_times):
                assert_close(after - shift, before, 0.002, f"{path}: copied presentation timestamp")
        if case.get("reencoded_video"):
            original = media_packets(source, "video")
            result = media_packets(info, "video")
            assert len(original) == len(result) > 0, f"{path}: video encoding changed frame count"
            assert [packet["data_hash"] for packet in original] != [packet["data_hash"] for packet in result], f"{path}: explicit encoding only copied compressed video"
        if case.get('exact_video_planes'):
            assert video[0]['pix_fmt'] == 'yuv420p', f'{path}: lossless guard requires actual 8-bit 4:2:0'
            def planes(media):
                return run(['ffmpeg', '-v', 'error', '-nostdin', '-threads', '1', '-i', str(media),
                            '-map', '0:v:0', '-fps_mode', 'passthrough', '-pix_fmt', 'yuv420p',
                            '-f', 'rawvideo', '-'])
            before = planes(FIXTURES / case['source'])
            after = planes(path)
            frame_bytes = case['width'] * case['height'] * 3 // 2
            assert len(before) == len(media_packets(source, 'video')) * frame_bytes > 0, f'{path}: independent source frame/plane extent is invalid'
            assert len(after) == len(before), f'{path}: lossless encoding lost decoded frames/planes'
            assert after == before, f'{path}: CRF0 changed decoded luma/chroma sample values'
        if "decoded_video_frames" in case:
            frames = json.loads(run(["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_frames", "-of", "json", str(path)]))
            assert len(frames.get("frames", [])) == case["decoded_video_frames"], f"{path}: independently decoded frame count changed"
        if case.get("match_source_frame"):
            actual = first_rgb(path, case["width"], case["height"])
            original = first_rgb(FIXTURES / case["source"], case["width"], case["height"])
            assert rgb_error(actual, original) < 15, f"{path}: encoded picture does not match the selected source"
        if case.get("preserve_video_timestamps"):
            original = sorted(float(packet["pts_time"]) for packet in media_packets(source, "video"))
            result = sorted(float(packet["pts_time"]) for packet in media_packets(info, "video"))
            assert len(original) == len(result), f"{path}: Original timing changed frame count"
            # A common timeline-origin shift is valid; cadence and A/V offsets must survive.
            shift = result[0] - original[0]
            for before, after in zip(original, result):
                assert_close(after - shift, before, 0.002, f"{path}: Original encoded presentation timestamp")
        if case.get("preserve_av_offset"):
            def offset(document):
                return min(float(packet["pts_time"]) for packet in media_packets(document, "audio")) - min(float(packet["pts_time"]) for packet in media_packets(document, "video"))
            assert_close(offset(info), offset(source), 0.05, f"{path}: audio/video offset")
        if case.get("preserve_auxiliary_tracks_and_chapters"):
            assert [(stream["codec_type"], stream["codec_name"]) for stream in info["streams"]] == [
                (stream["codec_type"], stream["codec_name"]) for stream in source["streams"]], f"{path}: preserved track identities changed"
            shift = float(media_packets(info, "video")[0]["pts_time"]) - float(media_packets(source, "video")[0]["pts_time"])
            for original, result in zip(source["streams"], info["streams"]):
                for key in ["language", "title"]:
                    assert result.get("tags", {}).get(key) == original.get("tags", {}).get(key), f"{path}: track {key} changed"
                for key in ["default", "forced", "hearing_impaired", "visual_impaired"]:
                    assert result.get("disposition", {}).get(key) == original.get("disposition", {}).get(key), f"{path}: disposition {key} changed"
                if original["codec_type"] in {"audio", "subtitle"}:
                    before = [packet for packet in source["packets"] if packet["stream_index"] == original["index"]]
                    after = [packet for packet in info["packets"] if packet["stream_index"] == result["index"]]
                    assert len(before) == len(after) > 0, f"{path}: copied auxiliary packet count changed"
                    assert [packet["data_hash"] for packet in before] == [packet["data_hash"] for packet in after], f"{path}: copied auxiliary payload changed"
                    for old, new in zip(before, after):
                        assert_close(float(new["pts_time"]) - shift, float(old["pts_time"]), 0.002, f"{path}: auxiliary timing changed")
            assert len(info["chapters"]) == len(source["chapters"]) == 2, f"{path}: chapters lost"
            for original, result in zip(source["chapters"], info["chapters"]):
                assert original.get("tags") == result.get("tags"), f"{path}: chapter metadata changed"
                for key in ["start_time", "end_time"]:
                    assert_close(float(result[key]) - shift, float(original[key]), 0.002, f"{path}: chapter {key} changed")
        if "preview_source_seek" in case:
            actual = first_rgb(path, case["width"], case["height"])
            reference = first_rgb(FIXTURES / case["source"], case["width"], case["height"], case["preview_source_seek"])
            assert rgb_error(actual, reference) < 15, f"{path}: preview begins with the wrong source frame"
        if case.get("sdr_tone_map"):
            assert video[0].get("color_primaries") == "bt709", f"{path}: preview primaries remain HDR"
            assert video[0].get("color_transfer") == "bt709", f"{path}: preview transfer remains HDR"
            assert video[0].get("color_space") == "bt709", f"{path}: preview matrix remains HDR"
            assert video[0].get("pix_fmt") == "yuv420p", f"{path}: preview is not compatible 8-bit SDR"
            frames = json.loads(run(["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_frames", "-of", "json", str(path)]))
            sides = [entry.get("side_data_type", "") for frame in frames["frames"] for entry in frame.get("side_data_list", [])]
            assert not any("mastering" in side.lower() or "content light" in side.lower() for side in sides), f"{path}: stale HDR mastering information"
            actual = first_rgb(path, case["width"], case["height"])
            reference = first_rgb(FIXTURES / case["source"], case["width"], case["height"], tone_map=True)
            unconverted = first_rgb(FIXTURES / case["source"], case["width"], case["height"])
            error = rgb_error(actual, reference)
            assert error < 15, f"{path}: SDR pixels differ from independent tone-map reference: {error}"
            assert error < rgb_error(actual, unconverted) * 0.75, f"{path}: HDR was only relabeled instead of tone mapped"
    return str(path.relative_to(OUTPUTS))


def check_audio_composition(path, case, info):
    source_path = FIXTURES / case['composition_source']
    source = probe(source_path, packets=True)
    original_video = next(stream for stream in source['streams'] if stream['codec_type'] == 'video')
    output_video = next(stream for stream in info['streams'] if stream['codec_type'] == 'video')
    before = [packet for packet in source['packets'] if packet['stream_index'] == original_video['index']]
    after = [packet for packet in info['packets'] if packet['stream_index'] == output_video['index']]
    assert before and len(before) == len(after), f'{path}: track editing changed video packet count'
    assert [packet['data_hash'] for packet in before] == [packet['data_hash'] for packet in after], f'{path}: changing only audio re-encoded or changed video payload'
    shift = min(float(packet['pts_time']) for packet in after) - min(float(packet['pts_time']) for packet in before)
    for old, new in zip(before, after):
        assert_close(float(new['pts_time']) - shift, float(old['pts_time']), 0.002, f'{path}: unchanged video presentation timing')
        assert_close(float(new['duration_time']), float(old['duration_time']), 0.002, f'{path}: unchanged video frame duration')
    audio = [stream for stream in info['streams'] if stream['codec_type'] == 'audio']
    selected = case['composition_audio_indices']
    assert len(audio) == len(selected), f'{path}: selected audio composition was not applied'
    for output, index in zip(audio, selected):
        original = next(stream for stream in source['streams'] if stream['index'] == index)
        for key in ['language', 'title']:
            assert output.get('tags', {}).get(key) == original.get('tags', {}).get(key), f'{path}: reordered audio {key} belongs to another track'
        for key in ['default', 'forced', 'hearing_impaired', 'visual_impaired']:
            assert output.get('disposition', {}).get(key) == original.get('disposition', {}).get(key), f'{path}: retained audio disposition {key} changed'
        if case['composition_copy_audio']:
            old = [packet for packet in source['packets'] if packet['stream_index'] == index]
            new = [packet for packet in info['packets'] if packet['stream_index'] == output['index']]
            assert [packet['data_hash'] for packet in old] == [packet['data_hash'] for packet in new], f'{path}: retained independent audio samples changed or reordered'
            assert len(old) == len(new) > 0, f'{path}: retained audio has missing packets'
            for first, second in zip(old, new):
                assert_close(float(second['pts_time']) - shift, float(first['pts_time']), 0.002, f'{path}: retained audio/video synchronization')
        else:
            raw = run(['ffmpeg', '-v', 'error', '-nostdin', '-i', str(path), '-map', f'0:{output["index"]}', '-f', 'f64le', '-acodec', 'pcm_f64le', '-'])
            values = float_samples(raw)
            rate = int(output['sample_rate'])
            assert 0.75 <= len(values) / rate <= 0.75 + 2048 / rate, f'{path}: selected short audio was extended to the removed long track'
            region = values[rate // 10:rate // 2]
            amplitude = 2 * math.hypot(sum(sample * math.cos(2 * math.pi * 440 * index / rate) for index, sample in enumerate(region)), sum(sample * math.sin(2 * math.pi * 440 * index / rate) for index, sample in enumerate(region))) / len(region)
            assert 0.08 < amplitude < 0.16, f'{path}: target allocation encoded the wrong selected audio'
    original_other = [stream for stream in source['streams'] if stream['codec_type'] != 'audio']
    output_other = [stream for stream in info['streams'] if stream['codec_type'] != 'audio']
    assert len(original_other) == len(output_other), f'{path}: editing audio dropped another stream'
    for original, output in zip(original_other, output_other):
        assert (original['codec_type'], original['codec_name']) == (output['codec_type'], output['codec_name']), f'{path}: editing audio changed another stream type/order'
        for key in ['language', 'title']:
            before_tag = original.get('tags', {}).get(key)
            after_tag = output.get('tags', {}).get(key)
            # ISO BMFF mdhd requires a language code: the muxer writes 'und'
            # for an unspecified Matroska video language. Explicit languages,
            # every audio-track tag and titles retain their strict checks.
            unspecified_video_language = (key == 'language' and original['codec_type'] == 'video'
                                          and before_tag is None and after_tag == 'und'
                                          and 'mov' in info['format']['format_name'].split(','))
            assert before_tag == after_tag or unspecified_video_language, f'{path}: other stream {key} changed'
        if original['codec_type'] == 'subtitle':
            old = [packet for packet in source['packets'] if packet['stream_index'] == original['index']]
            new = [packet for packet in info['packets'] if packet['stream_index'] == output['index']]
            assert len(old) == len(new) > 0, f'{path}: editing audio dropped subtitle events'
            assert [packet['data_hash'] for packet in old] == [packet['data_hash'] for packet in new], f'{path}: subtitle payload changed'
            for first, second in zip(old, new):
                for key in ['pts_time', 'duration_time']:
                    assert_close(float(second[key]) - (shift if key == 'pts_time' else 0), float(first[key]), 0.002, f'{path}: subtitle event timing changed')
    assert len(info['chapters']) == len(source['chapters']), f'{path}: editing audio removed chapters'
    for old, new in zip(source['chapters'], info['chapters']):
        assert old.get('tags') == new.get('tags'), f'{path}: editing audio changed chapter metadata'
        for key in ['start_time', 'end_time']:
            assert_close(float(new[key]) - shift, float(old[key]), 0.002, f'{path}: editing audio changed chapter timing')
    if 'target_limit_bytes' in case:
        assert path.stat().st_size <= case['target_limit_bytes'], f'{path}: target attainment did not use finalized output bytes'


def verify_waveform_evidence():
    checked = []
    for manifest in sorted(OUTPUTS.glob('*/waveforms.json')):
        for entry in json.loads(manifest.read_text()):
            source = FIXTURES / entry['source']
            stream = next(stream for stream in probe(source)['streams'] if stream['codec_type'] == 'audio')
            rate, channels = int(stream['sample_rate']), stream['channels']
            actual = entry['waveform']
            samples = reconstructed_audio(source, 0, stream)
            total = len(samples) // channels
            assert abs(actual['duration_us'] * rate / 1000000 - total) < 1, f'{source}: waveform duration omits padding correction, samples or timeline gaps'
            bins = actual['bins']
            assert 0 < len(bins) <= 512 and bins[0]['start_us'] == 0, f'{source}: waveform bins are unbounded or have an incorrect origin'
            consumed = 0
            tolerance = 0.00005 if stream['codec_name'] == 'mp3' else 1e-12
            for bin in bins:
                begin = round(bin['start_us'] * rate / 1000000)
                end = round((bin['start_us'] + bin['duration_us']) * rate / 1000000)
                assert begin == consumed and end > begin, f'{source}: waveform bins overlap, skip or fabricate sample frames'
                region = samples[begin * channels:end * channels]
                assert len(region) == (end - begin) * channels, f'{source}: waveform extends beyond actual media'
                peak = max(abs(sample) for sample in region)
                rms = math.sqrt(sum(sample * sample for sample in region) / len(region))
                assert_close(bin['peak_amplitude'], peak, tolerance, f'{source}: independently decoded all-channel waveform peak')
                assert_close(bin['rms_amplitude'], rms, tolerance, f'{source}: independently decoded all-channel waveform RMS')
                consumed = end
            assert consumed == total, f'{source}: waveform did not include every decoded presentation sample'
            checked.append(entry['source'])
    assert len(checked) >= 7, f'Incomplete decoded waveform evidence: {checked}'
    return checked


def main():
    fixture_manifest = json.loads((FIXTURES / "fixtures.json").read_text())
    for name, digest in fixture_manifest["files"].items():
        assert hashlib.sha256((FIXTURES / name).read_bytes()).hexdigest() == digest, f"Original fixture changed: {name}"
    manifests = sorted(OUTPUTS.glob("*/expectations.json"))
    assert manifests, "No independently verifiable engine outputs were produced"
    checked = []
    for manifest in manifests:
        for case in json.loads(manifest.read_text()):
            try:
                checked.append(check_case(case))
            except AssertionError as error:
                raise AssertionError(f"{manifest}: {case.get('path', '<missing output>')}: {error}") from error
    assert len(checked) >= 8, f"Incomplete conversion output set: {checked}"
    waveforms = verify_waveform_evidence()
    result = {"verified_waveforms": waveforms, "verified_outputs": checked, "fixture_tool": fixture_manifest["ffmpeg_version"],
              "verification_tool": run(["ffprobe", "-version"]).decode().splitlines()[0],
              "original_hashes_unchanged": len(fixture_manifest["files"]),
              "aiff_speaker_evidence": AIFF_LAYOUT_EVIDENCE}
    (OUTPUTS / "independent-verification.json").write_text(json.dumps(result, indent=2) + "\n")
    print(f"Independently inspected and decoded {len(checked)} real outputs; original hashes unchanged")


if __name__ == "__main__":
    main()
