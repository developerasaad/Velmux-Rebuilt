//! Fresh explicit-composition validation uses actual retained and finalized
//! presentation spans. Retained verified bytes reuse that prior duration proof.
use super::Plan;
use crate::{
    configuration::{composition, invalid, FrameRate, OutputFormat},
    EngineError, MediaInfo, StreamKind,
};
fn tick(stream: &crate::StreamInfo) -> u64 {
    stream
        .time_base
        .as_ref()
        .filter(|base| base.numerator > 0 && base.denominator > 0)
        .map_or(0, |base| {
            (base.numerator as u64 * 1000000).div_ceil(base.denominator as u64)
        })
}
fn padding(stream: &crate::StreamInfo) -> u64 {
    let frames = match stream.codec.as_str() {
        "aac" => 2048,
        "mp3" => 2304,
        "opus" => 5760,
        "ac3" | "eac3" => 3072,
        _ => 0,
    };
    stream
        .audio
        .as_ref()
        .and_then(|audio| audio.sample_rate)
        .filter(|rate| *rate > 0)
        .map_or(0, |rate| (frames * 1000000u64).div_ceil(u64::from(rate)))
}
fn metadata<'a>(stream: &'a crate::StreamInfo, key: &str) -> Option<&'a str> {
    stream
        .metadata
        .iter()
        .find(|entry| entry.key.eq_ignore_ascii_case(key))
        .map(|entry| entry.value.as_str())
}
pub(super) fn validate(
    info: &MediaInfo,
    source: &MediaInfo,
    plan: &Plan,
    retained_verified: bool,
) -> Result<(), EngineError> {
    let required = composition::indices(source, &plan.config)?;
    if plan
        .streams
        .iter()
        .map(|stream| stream.index)
        .collect::<Vec<_>>()
        != required
    {
        return Err(invalid(
            "The accepted output stream order disagrees with its stable track decisions.",
        ));
    }
    for (actual, expected) in info.streams.iter().zip(&plan.streams) {
        let original = source
            .streams
            .get(expected.index as usize)
            .ok_or_else(|| invalid("An accepted source stream is missing."))?;
        if actual.kind != original.kind {
            return Err(invalid(
                "The finalized output changed a retained stream type.",
            ));
        }
        if original.kind == StreamKind::Audio && plan.output()?.format == OutputFormat::Matroska {
            for key in ["language", "title"] {
                if metadata(actual, key) != metadata(original, key) {
                    return Err(invalid(format!(
                        "The finalized audio track did not preserve its {key}."
                    )));
                }
            }
            if actual.disposition != original.disposition {
                return Err(invalid(
                    "The finalized audio track did not preserve its dispositions.",
                ));
            }
        }
    }
    if retained_verified {
        if info.duration_us.is_none_or(|duration| duration <= 0) {
            return Err(invalid(
                "The retained verified composition has no positive media duration.",
            ));
        }
        return Ok(());
    }
    let before = plan
        .composition_timing
        .as_ref()
        .ok_or_else(|| EngineError::Internal {
            detail: "Fresh composition validation requires measured retained-track timing.".into(),
        })?;
    let after = plan
        .output_timing
        .as_ref()
        .ok_or_else(|| EngineError::Internal {
            detail: "Fresh composition validation requires actual finalized-track timing.".into(),
        })?;
    before.required(source, &required)?;
    let outputs: Vec<_> = (0..plan.streams.len() as u32).collect();
    after.required(info, &outputs)?;
    let video_position = plan
        .streams
        .iter()
        .position(|stream| {
            crate::configuration::primary_video(&source.streams[stream.index as usize])
        })
        .ok_or_else(|| invalid("The retained primary video is missing."))?;
    let video_index = plan.streams[video_position].index as usize;
    let shift = after.spans[video_position]
        .first_us
        .unwrap()
        .checked_sub(before.spans[video_index].first_us.unwrap())
        .ok_or_else(|| invalid("The output composition timeline overflowed."))?;
    let mut overall_tolerance = 0;
    for (output, expected) in plan.streams.iter().enumerate() {
        if !crate::media::timing::timed(source, expected.index as usize) {
            continue;
        }
        let original = &source.streams[expected.index as usize];
        let actual = &info.streams[output];
        let mut tolerance = tick(original)
            .saturating_add(tick(actual))
            .saturating_add(padding(original).max(padding(actual)));
        if original.kind == StreamKind::Video && plan.config.frame_rate != FrameRate::Original {
            if let Some(rate) = actual
                .video
                .as_ref()
                .and_then(|video| video.average_frame_rate.as_ref())
                .filter(|rate| rate.numerator > 0 && rate.denominator > 0)
            {
                tolerance = tolerance.saturating_add(
                    (rate.denominator as u64 * 1000000).div_ceil(rate.numerator as u64),
                );
            }
        }
        overall_tolerance = overall_tolerance.max(tolerance);
        let old = &before.spans[expected.index as usize];
        let new = &after.spans[output];
        for (old, new) in [
            (old.first_us.unwrap(), new.first_us.unwrap()),
            (old.end_us.unwrap(), new.end_us.unwrap()),
        ] {
            let required = old
                .checked_add(shift)
                .ok_or_else(|| invalid("The retained timeline overflowed."))?;
            if new.abs_diff(required) > tolerance {
                return Err(invalid(format!("Finalized track {output} timing differs from the retained source composition; no original-container duration was substituted.")));
            }
        }
    }
    let (first, end) = after.extent(info, &outputs)?;
    let expected = end
        .checked_sub(first)
        .filter(|duration| *duration > 0)
        .ok_or_else(|| invalid("The finalized composition interval is invalid."))?;
    let actual = info
        .duration_us
        .filter(|duration| *duration > 0)
        .ok_or_else(|| invalid("The finalized composition has no positive duration."))?;
    if actual.abs_diff(expected) > overall_tolerance {
        return Err(invalid("The finalized container duration disagrees with its actual retained-track presentation spans."));
    }
    Ok(())
}
