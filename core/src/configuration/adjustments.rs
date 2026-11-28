use super::invalid;
use crate::{EngineError, MediaInfo, StreamInfo, StreamKind};
use serde::{Deserialize, Serialize};

/// Sample-domain adjustments for Audio Converter. Integer hundredths of a
/// decibel avoid non-finite inputs and preserve exact workspace intent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
#[serde(default)]
pub struct AudioAdjustments {
    pub gain_centidb: i32,
    pub fade_in_us: u64,
    pub fade_out_us: u64,
    pub speed_milli: u32,
    pub preserve_pitch: bool,
    pub normalize_loudness: bool,
    pub reverse: bool,
    pub silence_removal: Option<SilenceRemovalSettings>,
}

impl Default for AudioAdjustments {
    fn default() -> Self {
        Self {
            gain_centidb: 0,
            fade_in_us: 0,
            fade_out_us: 0,
            speed_milli: 1000,
            preserve_pitch: true,
            normalize_loudness: false,
            reverse: false,
            silence_removal: None,
        }
    }
}

/// Source-timeline silence detection. Each channel participates before any
/// layout conversion; a quiet left channel cannot discard audible right audio.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
pub struct SilenceRemovalSettings {
    pub threshold_centidb: i32,
    pub pause_us: u64,
}
impl Default for SilenceRemovalSettings {
    fn default() -> Self {
        Self {
            threshold_centidb: -5000,
            pause_us: 300000,
        }
    }
}
impl SilenceRemovalSettings {
    pub(crate) fn validate(&self) -> Result<(), EngineError> {
        if !(-8000..=-2000).contains(&self.threshold_centidb)
            || !(50000..=2000000).contains(&self.pause_us)
        {
            return Err(invalid("Silence detection requires a threshold between -80 and -20 dB and a pause between 0.05 and 2 source seconds."));
        }
        Ok(())
    }
}
#[derive(Clone, Debug, uniffi::Record)]
pub struct SilenceRemovalLimits {
    pub minimum_threshold_centidb: i32,
    pub maximum_threshold_centidb: i32,
    pub minimum_pause_us: u64,
    pub maximum_pause_us: u64,
    pub default_settings: SilenceRemovalSettings,
    pub leading_padding_us: u64,
    pub detection_window_us: u64,
}
impl SilenceRemovalLimits {
    pub(crate) fn available() -> Option<Self> {
        (!unsafe { crate::ffmpeg::sys::avfilter_get_by_name(c"silenceremove".as_ptr()).is_null() })
            .then(|| Self {
                minimum_threshold_centidb: -8000,
                maximum_threshold_centidb: -2000,
                minimum_pause_us: 50000,
                maximum_pause_us: 2000000,
                default_settings: SilenceRemovalSettings::default(),
                leading_padding_us: 20000,
                detection_window_us: 20000,
            })
    }
}

/// Dynamic EBU R128 stage policy, applied before explicit gain and fades.
/// Integer hundredths retain precise accepted settings without non-finite input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
pub struct AudioLoudnessPolicy {
    pub target_centi_lufs: i32,
    pub maximum_true_peak_centidb: i32,
    pub range_centi_lu: u32,
}
impl Default for AudioLoudnessPolicy {
    fn default() -> Self {
        Self {
            target_centi_lufs: -1600,
            maximum_true_peak_centidb: -100,
            range_centi_lu: 1100,
        }
    }
}
impl AudioLoudnessPolicy {
    pub(crate) fn available() -> Option<Self> {
        [c"loudnorm", c"ebur128"]
            .iter()
            .all(|name| !unsafe {
                crate::ffmpeg::sys::avfilter_get_by_name(name.as_ptr()).is_null()
            })
            .then(Self::default)
    }
    pub(crate) fn validate(&self) -> Result<(), EngineError> {
        if !(-7000..=-500).contains(&self.target_centi_lufs)
            || !(-900..=0).contains(&self.maximum_true_peak_centidb)
            || !(100..=5000).contains(&self.range_centi_lu)
        {
            return Err(invalid("The accepted loudness normalization policy is outside the filter's supported range."));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct AudioAdjustmentLimits {
    pub reverse_available: bool,
    pub minimum_gain_centidb: i32,
    pub maximum_gain_centidb: i32,
    pub maximum_fade_us: Option<u64>,
    pub minimum_speed_milli: u32,
    pub maximum_speed_milli: u32,
    pub loudness_normalization: Option<AudioLoudnessPolicy>,
    pub silence_removal: Option<SilenceRemovalLimits>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AudioTiming {
    pub input_start_us: i64,
    pub output_start_us: i64,
    pub input_duration_us: Option<u64>,
    pub output_duration_us: Option<u64>,
}

pub(crate) fn stream_duration(source: &MediaInfo, stream: &StreamInfo) -> Option<u64> {
    if let Some(duration) = stream.duration_us.filter(|value| *value > 0) {
        return Some(duration as u64);
    }
    let timed = source
        .streams
        .iter()
        .filter(|stream| stream.kind == StreamKind::Audio || super::primary_video(stream))
        .count();
    (timed == 1
        && stream
            .start_time_us
            .zip(source.start_time_us)
            .is_some_and(|(left, right)| left == right))
    .then(|| {
        source
            .duration_us
            .filter(|value| *value > 0)
            .map(|value| value as u64)
    })
    .flatten()
}

pub(crate) fn scaled_time(value: i64, speed_milli: u32) -> Result<i64, EngineError> {
    if !(500..=2000).contains(&speed_milli) {
        return Err(invalid(
            "Audio playback speed must be between 0.5 and 2 times.",
        ));
    }
    let numerator = i128::from(value) * 1000;
    let divisor = i128::from(speed_milli);
    let rounded = if numerator >= 0 {
        (numerator + divisor / 2) / divisor
    } else {
        -((-numerator + divisor / 2) / divisor)
    };
    i64::try_from(rounded)
        .map_err(|_| invalid("The transformed audio timeline exceeds supported bounds."))
}

pub(crate) fn timing(
    source: &MediaInfo,
    stream: &StreamInfo,
    settings: Option<&AudioAdjustments>,
) -> Result<AudioTiming, EngineError> {
    let speed = settings.map_or(1000, |settings| settings.speed_milli);
    let origin = crate::processing::common_origin(source).unwrap_or(0);
    let input_start_us = stream
        .start_time_us
        .unwrap_or(origin)
        .checked_sub(origin)
        .ok_or_else(|| invalid("The audio timeline exceeds supported bounds."))?;
    let input_duration_us = stream_duration(source, stream);
    let output_duration_us = input_duration_us
        .map(|duration| {
            let duration = i64::try_from(duration)
                .map_err(|_| invalid("The audio duration exceeds supported bounds."))?;
            u64::try_from(scaled_time(duration, speed)?)
                .map_err(|_| invalid("The transformed audio duration is invalid."))
        })
        .transpose()?;
    Ok(AudioTiming {
        input_start_us,
        output_start_us: scaled_time(input_start_us, speed)?,
        input_duration_us,
        output_duration_us,
    })
}

pub(crate) fn reverse_applicable(source: &MediaInfo) -> bool {
    let mut audio = source
        .streams
        .iter()
        .filter(|stream| stream.kind == StreamKind::Audio);
    let Some(stream) = audio.next() else {
        return false;
    };
    audio.next().is_none()
        && stream.decoder_available
        && stream
            .audio
            .as_ref()
            .and_then(|audio| audio.sample_rate)
            .is_some_and(|rate| (1..=768000).contains(&rate))
        && stream_duration(source, stream).is_some()
        && source.chapters.is_empty()
        && source.streams.iter().all(|stream| {
            stream.kind == StreamKind::Audio
                || stream
                    .video
                    .as_ref()
                    .is_some_and(|video| video.attached_picture)
        })
}

pub(crate) fn limits(
    source: &MediaInfo,
    settings: Option<&AudioAdjustments>,
) -> AudioAdjustmentLimits {
    AudioAdjustmentLimits {
        reverse_available: reverse_applicable(source),
        minimum_gain_centidb: -6000,
        maximum_gain_centidb: 2400,
        maximum_fade_us: source
            .streams
            .iter()
            .find(|stream| stream.kind == StreamKind::Audio)
            .and_then(|stream| timing(source, stream, settings).ok())
            .and_then(|timing| timing.output_duration_us)
            .map(|duration| duration.min(600_000_000)),
        minimum_speed_milli: 500,
        maximum_speed_milli: 2000,
        loudness_normalization: AudioLoudnessPolicy::available(),
        silence_removal: SilenceRemovalLimits::available(),
    }
}

impl AudioAdjustments {
    pub(crate) fn validate(&self) -> Result<(), EngineError> {
        if let Some(settings) = &self.silence_removal {
            settings.validate()?;
        }
        if !(500..=2000).contains(&self.speed_milli) {
            return Err(invalid(
                "Audio playback speed must be between 0.5 and 2 times.",
            ));
        }
        if !(-6_000..=2_400).contains(&self.gain_centidb) {
            return Err(invalid("Audio gain must be between -60 and +24 dB."));
        }
        if self.fade_in_us > 600_000_000 || self.fade_out_us > 600_000_000 {
            return Err(invalid(
                "Each audio fade must be between zero and 600 seconds.",
            ));
        }
        Ok(())
    }

    pub(crate) fn active(&self) -> bool {
        self.gain_centidb != 0
            || self.fade_in_us != 0
            || self.fade_out_us != 0
            || self.speed_milli != 1000
            || self.normalize_loudness
            || self.reverse
            || self.silence_removal.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_adjustments_default_speed_and_pitch_without_rewriting_intent() {
        let saved: AudioAdjustments = serde_json::from_str(
            r#"{"gain_centidb":-300,"fade_in_us":250000,"fade_out_us":500000}"#,
        )
        .unwrap();
        assert_eq!(saved.speed_milli, 1000);
        assert!(saved.preserve_pitch);
        assert!(!saved.normalize_loudness);
        assert!(!saved.reverse);
        assert!(saved.silence_removal.is_none());
        assert_eq!(saved.gain_centidb, -300);
        for (value, speed, required) in [
            (2_000_000, 500, 4_000_000),
            (500_000, 2000, 250_000),
            (-500_000, 2000, -250_000),
            (2_000_000, 1333, 1_500_375),
        ] {
            assert_eq!(scaled_time(value, speed).unwrap(), required);
        }
        assert!(scaled_time(i64::MAX, 500).is_err());
        for speed in [0, 499, 2001, u32::MAX] {
            assert!(scaled_time(1, speed).is_err());
        }
    }

    #[test]
    fn gain_and_fade_inputs_are_bounded_and_defaults_are_inactive() {
        assert!(!AudioAdjustments::default().active());
        for gain in [-6000, 0, 2400] {
            assert!(AudioAdjustments {
                gain_centidb: gain,
                ..Default::default()
            }
            .validate()
            .is_ok());
        }
        for gain in [i32::MIN, -6001, 2401, i32::MAX] {
            assert!(AudioAdjustments {
                gain_centidb: gain,
                ..Default::default()
            }
            .validate()
            .is_err());
        }
        assert!(AudioAdjustments {
            fade_out_us: u64::MAX,
            ..Default::default()
        }
        .validate()
        .is_err());
    }
    #[test]
    fn silence_threshold_and_source_pause_are_precise_bounded_intent() {
        for (threshold_centidb, pause_us) in [(-8000, 50000), (-5000, 300000), (-2000, 2000000)] {
            assert!(SilenceRemovalSettings {
                threshold_centidb,
                pause_us
            }
            .validate()
            .is_ok());
        }
        for (threshold_centidb, pause_us) in [
            (-8001, 50000),
            (-1999, 50000),
            (-5000, 49999),
            (-5000, 2000001),
        ] {
            assert!(SilenceRemovalSettings {
                threshold_centidb,
                pause_us
            }
            .validate()
            .is_err());
        }
        assert!(!AudioAdjustments::default().active());
        assert!(AudioAdjustments {
            silence_removal: Some(SilenceRemovalSettings::default()),
            ..Default::default()
        }
        .active());
    }
}
