#!/usr/bin/env python3
"""Independently inspect controlled physical-device publications, never personal files."""
import hashlib
import importlib.util
import json
from pathlib import Path
import sys
import tarfile

ROOT=Path(__file__).resolve().parents[2]
spec=importlib.util.spec_from_file_location('verification',ROOT/'scripts/ci/verify-media-outputs.py')
media=importlib.util.module_from_spec(spec);spec.loader.exec_module(media)
directory=ROOT/'build/physical-android/media';directory.mkdir(parents=True,exist_ok=True)
media.OUTPUTS=directory
api=int(sys.argv[2]); paths={}
names=['physical-video-converted.mp4','android-video-adjusted.mp4','android-audio.m4a','android-audio.flac','physical-source-video.mp4','physical-video-audio-copy.mp4','physical-source-audio-decoded.wav','physical-output-audio-decoded.wav','android-audio-reversed.flac','android-audio-reverse-source-decoded.wav','android-audio-reverse-output-decoded.wav','android-video-avi-source.mov','android-video-avi-copy.avi']
with tarfile.open(sys.argv[1]) as archive:
    for name in names:
        member=archive.getmember(f'evidence/api-{api}-{name}')
        assert member.isfile() and 0<member.size<=4*1024*1024, 'Unexpected physical verification extent'
        data=archive.extractfile(member).read()
        target=directory/name
        assert not target.is_symlink(), 'Evidence destination must not be a symbolic link'
        target.write_bytes(data);paths[name]=target
# The signed fixture provider preserves existing originals across APK replacement.
# A retained source may have an earlier independent fixture encoder version.
# Require the exact manufactured pictures, then compare publications with that
# same retained source rather than unrelated newly encoded AAC/H264 packets.
source_video=paths['physical-source-video.mp4']
canonical_video=media.FIXTURES/'video.mp4'
def rgb(path):
    return media.run(['ffmpeg','-v','error','-nostdin','-i',str(path),'-map','0:v:0','-pix_fmt','rgb24','-f','rawvideo','-'])
source_rgb=rgb(source_video)
assert source_rgb == rgb(canonical_video), 'The retained controlled source has different manufactured pictures'
media.check_case(dict(path=str(source_video),container='mp4',video_codec='h264',width=320,height=180,
                     audio_codecs=['aac'],sample_rate=48000,channels=2,duration=2.0,frame_rate=24000/1001,tones=True,
                     decoded_video_frames=48))
for name,codec,container in [('android-audio.m4a','aac','mp4'),('android-audio.flac','flac','flac')]:
    media.check_case(dict(path=str(paths[name]),container=container,audio_codecs=[codec],sample_rate=48000,channels=2,duration=2.0,tones=True))
source=media.FIXTURES/'stereo.wav'
def pcm(path): return media.run(['ffmpeg','-v','error','-nostdin','-i',str(path),'-map','0:a:0','-c:a','pcm_s16le','-f','s16le','-'])
assert pcm(paths['android-audio.flac'])==pcm(source), 'Physical lossless output changed source samples'
for name in ['physical-video-converted.mp4','physical-video-audio-copy.mp4']:
    media.check_case(dict(path=str(paths[name]),container='mp4',video_codec='h264',width=320,height=180,
                         audio_codecs=['aac'],sample_rate=48000,channels=2,duration=2.0,frame_rate=24000/1001,tones=True,
                         source=str(source_video),preserve_video_timestamps=True,reencoded_video=True,decoded_video_frames=48,match_source_frame=True,
                         metadata_expectations=([dict(scope='format',key='title',value='Velmux controlled video title')]
                                                if name == 'physical-video-converted.mp4' else [])))
video=paths['android-video-adjusted.mp4'];info=media.probe(video)
assert len(info['streams'])==1 and info['streams'][0]['codec_name']=='h264'
assert (int(info['streams'][0]['width']),int(info['streams'][0]['height']))==(96,160)
raw=media.run(['ffmpeg','-v','error','-nostdin','-i',str(video),'-map','0:v:0','-pix_fmt','rgb24','-f','rawvideo','-'])
size=96*160*3; assert len(raw)==12*size
for frame in range(12):
    for (x,y),expected in zip([(24,40),(72,40),(24,120),(72,120)],[(255,0,0),(0,0,255),(0,255,0),(255,255,0)]):
        start=frame*size+(y*96+x)*3
        assert all(abs(actual-required)<=35 for actual,required in zip(raw[start:start+3],expected)), 'Physical rotation/flip pixels differ'
copied_audio=paths['physical-video-audio-copy.mp4']
before=media.probe(source_video,packets=True);after=media.probe(copied_audio,packets=True)
assert [p['data_hash'] for p in media.media_packets(before,'audio')]==[p['data_hash'] for p in media.media_packets(after,'audio')], 'Copied AAC packets changed'
assert pcm(source_video)==pcm(copied_audio), 'Copied AAC independently decoded samples changed'
assert paths['physical-source-audio-decoded.wav'].read_bytes()==paths['physical-output-audio-decoded.wav'].read_bytes(), 'The phone decoded copied AAC differently from its original'
reverse_source=paths['android-audio-reverse-source-decoded.wav']
reverse_output=paths['android-audio-reversed.flac']
media.check_case(dict(path=str(reverse_output),container='flac',audio_codecs=['flac'],sample_rate=48000,channels=2,duration=2.0,tones=False))
media.check_audio_reversal(reverse_output,dict(reverse_source=str(reverse_source),reverse_raw_format='s16le',reverse_sample_bytes=2))
assert pcm(paths['android-audio-reverse-output-decoded.wav']) == pcm(reverse_output), 'Native reversed playback samples differ from independently decoded publication'
assert pcm(reverse_source) == pcm(source), 'The controlled native reversal source differs from the manufactured PCM samples'
avi_source=paths['android-video-avi-source.mov']
avi_output=paths['android-video-avi-copy.avi']
assert rgb(avi_source) == rgb(canonical_video), 'AVI copy source differs from the manufactured video pictures'
media.check_case(dict(path=str(avi_output),source=str(avi_source),container='avi',video_codec='h264',width=320,height=180,
                     audio_codecs=['pcm_f32le'],sample_rate=48000,channels=2,duration=2.002,tones=True,
                     preserve_h264_nalus=True,preserve_audio_packets=True,decoded_video_frames=48))
def float_pcm(path): return media.run(['ffmpeg','-v','error','-nostdin','-i',str(path),'-map','0:a:0','-f','f32le','-acodec','pcm_f32le','-'])
assert float_pcm(avi_source) == float_pcm(avi_output), 'AVI copy changed actual unprimed Float32 audio samples'
report=dict(target='physical Android',api=api,verified_outputs={name:hashlib.sha256(paths[name].read_bytes()).hexdigest() for name in names if name in ['physical-video-converted.mp4','android-video-adjusted.mp4','android-audio.m4a','android-audio.flac','physical-video-audio-copy.mp4','android-audio-reversed.flac','android-video-avi-copy.avi']},
            native_aac_copy_samples_equal=True,exact_reversed_audio_sample_tuples=True,exact_avi_copy_timing_and_pcm=True,independent_aac_packets_and_samples_equal=True,
            retained_source_sha256=hashlib.sha256(source_video.read_bytes()).hexdigest(),
            manufactured_source_rgb_sha256=hashlib.sha256(source_rgb).hexdigest(),
            retained_source_encoder=before['format'].get('tags',{}).get('encoder'),
            video_adjustment_frames=12,lossless_pcm_equal=True,independent_probe=media.run(['ffprobe','-version']).decode().splitlines()[0],
            limitations='Selected controlled fixtures only; hardware encoder execution is not established.')
(ROOT/'build/physical-android/independent-verification.json').write_text(json.dumps(report,indent=2)+'\n')
print('Independently verified seven actual physical-device publications, all transformed frames and exact lossless samples')
