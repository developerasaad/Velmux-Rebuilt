//! Stable workspace track identities resolve once against the inspected source.
//! Output order is explicit; immutable source indices remain execution details.
use super::{invalid, ConversionConfig, Operation};
use crate::{EngineError, MediaInfo, StreamKind};
use serde::{Deserialize, Serialize};
use std::{borrow::Cow, collections::HashSet};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, uniffi::Enum)]
pub enum AudioTrackSource {
    Embedded { stream_id: String },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
pub struct VideoAudioTrack {
    pub track_id: String,
    pub source: AudioTrackSource,
}

pub(crate) fn defaults(info: &MediaInfo) -> Vec<VideoAudioTrack> {
    info.streams
        .iter()
        .filter(|stream| stream.kind == StreamKind::Audio)
        .map(|stream| VideoAudioTrack {
            track_id: stream.id.clone(),
            source: AudioTrackSource::Embedded {
                stream_id: stream.id.clone(),
            },
        })
        .collect()
}

pub(crate) fn indices(
    info: &MediaInfo,
    config: &ConversionConfig,
) -> Result<Vec<u32>, EngineError> {
    let Some(tracks) = &config.video_audio_tracks else {
        return Ok(info.streams.iter().map(|stream| stream.index).collect());
    };
    if config.operation != Operation::VideoConverter {
        return Err(invalid(
            "Video audio-track decisions apply only to Video Converter.",
        ));
    }
    if tracks.len() > 256 {
        return Err(invalid(
            "The audio-track selection exceeds the supported stream bound.",
        ));
    }
    let mut ids = HashSet::new();
    let mut selected = HashSet::new();
    let mut audio = Vec::with_capacity(tracks.len());
    for track in tracks {
        if track.track_id.is_empty()
            || track.track_id.len() > 1024
            || !ids.insert(track.track_id.as_str())
        {
            return Err(invalid(
                "Each output audio track requires a unique stable identity.",
            ));
        }
        let AudioTrackSource::Embedded { stream_id } = &track.source;
        let stream=info.streams.iter().find(|stream|stream.id==*stream_id&&stream.kind==StreamKind::Audio)
            .ok_or_else(||invalid("An audio track no longer belongs to this inspected source. Select the intended track again."))?;
        if !selected.insert(stream.index) {
            return Err(invalid(
                "The same embedded stream cannot be selected twice.",
            ));
        }
        audio.push(stream.index);
    }
    let mut output = Vec::with_capacity(info.streams.len());
    let mut inserted = false;
    for stream in &info.streams {
        if stream.kind == StreamKind::Audio {
            if !inserted {
                output.extend(audio.iter().copied());
                inserted = true;
            }
        } else {
            output.push(stream.index);
        }
    }
    if !inserted && !audio.is_empty() {
        return Err(invalid("This source has no embedded audio tracks."));
    }
    Ok(output)
}

pub(crate) fn project<'a>(
    info: &'a MediaInfo,
    config: &ConversionConfig,
) -> Result<Cow<'a, MediaInfo>, EngineError> {
    if config.video_audio_tracks.is_none() {
        return Ok(Cow::Borrowed(info));
    }
    let selected = indices(info, config)?;
    let mut projected = info.clone();
    projected.streams = selected
        .into_iter()
        .map(|index| {
            info.streams
                .iter()
                .find(|stream| stream.index == index)
                .cloned()
                .ok_or_else(|| invalid("The selected source stream is missing."))
        })
        .collect::<Result<_, _>>()?;
    // A removed track may have determined the original container endpoint.
    // Cached duration is usable only when each retained timed stream supplies
    // its own positive span; execution measures missing facts from actual media.
    let timed: Vec<_> = projected
        .streams
        .iter()
        .filter(|stream| {
            matches!(stream.kind, StreamKind::Audio | StreamKind::Video)
                && !stream
                    .video
                    .as_ref()
                    .is_some_and(|video| video.attached_picture)
        })
        .collect();
    projected.start_time_us = timed
        .iter()
        .map(|stream| stream.start_time_us)
        .collect::<Option<Vec<_>>>()
        .and_then(|values| values.into_iter().min());
    projected.duration_us = timed
        .iter()
        .map(|stream| {
            stream
                .start_time_us
                .zip(stream.duration_us.filter(|duration| *duration > 0))
                .and_then(|(start, duration)| start.checked_add(duration))
        })
        .collect::<Option<Vec<_>>>()
        .and_then(|ends| ends.into_iter().max())
        .zip(projected.start_time_us)
        .and_then(|(end, start)| end.checked_sub(start))
        .filter(|duration| *duration > 0);
    Ok(Cow::Owned(projected))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_selection_projects_order_without_reusing_removed_track_duration() {
        let info:MediaInfo=serde_json::from_value(serde_json::json!({"source_identity":"tracks","container":"matroska","duration_us":6000000,"start_time_us":0,"metadata":[],"chapters":[],"staged":false,"streams":[
            {"id":"video","index":0,"container_id":0,"kind":"Video","codec_id":crate::ffmpeg::sys::AV_CODEC_ID_H264,"codec":"h264","decoder_available":true,"metadata":[],"disposition":0,"video":{"width":320,"height":180,"pixel_format":"yuv420p","bit_depth":8,"attached_picture":false}},
            {"id":"short","index":1,"container_id":0,"kind":"Audio","codec_id":crate::ffmpeg::sys::AV_CODEC_ID_PCM_S16LE,"codec":"pcm_s16le","decoder_available":true,"metadata":[],"disposition":0},
            {"id":"long","index":2,"container_id":0,"kind":"Audio","codec_id":crate::ffmpeg::sys::AV_CODEC_ID_PCM_S16LE,"codec":"pcm_s16le","decoder_available":true,"metadata":[],"disposition":0}
        ]})).unwrap();
        let mut config =
            super::super::default_config(Operation::VideoConverter, &info, "tracks.mkv");
        assert_eq!(indices(&info, &config).unwrap(), vec![0, 1, 2]);
        let mut tracks = defaults(&info);
        tracks.reverse();
        config.video_audio_tracks = Some(tracks);
        assert_eq!(indices(&info, &config).unwrap(), vec![0, 2, 1]);
        let projection = project(&info, &config).unwrap();
        assert!(projection.duration_us.is_none());
        assert_eq!(info.duration_us, Some(6000000));
        config.video_audio_tracks = Some(Vec::new());
        assert_eq!(indices(&info, &config).unwrap(), vec![0]);
        let formats = super::super::choices(&info, &config).available_formats;
        assert!(formats
            .iter()
            .any(|format| format.format == super::super::OutputFormat::Mp4));
        config.operation = Operation::AudioConverter;
        assert!(indices(&info, &config).is_err());
    }
}
