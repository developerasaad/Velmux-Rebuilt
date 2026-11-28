use super::{encoding::EncodingSettings, Plan, StreamPlan};
use crate::{configuration::*, EngineError, MediaInfo};

fn audio_codec(profile: &EncodingSettings) -> Result<AudioCodec, EngineError> {
    if profile.codec.starts_with("pcm_") {
        return Ok(AudioCodec::Pcm);
    }
    if profile.encoder == "libfdk_aac"
        && profile
            .options
            .iter()
            .any(|option| option.key == "profile" && option.value == "aac_he")
    {
        return Ok(AudioCodec::HeAac);
    }
    [
        AudioCodec::Aac,
        AudioCodec::Mp3,
        AudioCodec::Opus,
        AudioCodec::Vorbis,
        AudioCodec::Flac,
        AudioCodec::Alac,
        AudioCodec::Ac3,
        AudioCodec::Eac3,
        AudioCodec::Wavpack,
        AudioCodec::Wma,
        AudioCodec::AmrNb,
        AudioCodec::AmrWb,
    ]
    .into_iter()
    .find(|codec| codec.codec_name() == Some(profile.codec.as_str()))
    .ok_or_else(|| invalid("Choose an implemented audio encoder for compression."))
}

fn media(item: &StreamPlan, profile: &EncodingSettings) -> Result<CompressionMedia, EngineError> {
    if let Some(rate) = item.sample_rate {
        Ok(CompressionMedia::Audio {
            codec: audio_codec(profile)?,
            sample_rate: rate,
            channels: item
                .channels
                .ok_or_else(|| invalid("The accepted channel count is unknown."))?,
        })
    } else {
        Ok(CompressionMedia::Video {
            codec: video_codec(&profile.codec)?,
        })
    }
}

fn lossy(item: &StreamPlan) -> bool {
    item.encoding.as_ref().is_some_and(|profile| {
        !profile.codec.starts_with("pcm_")
            && !matches!(profile.codec.as_str(), "ffv1" | "flac" | "alac" | "wavpack")
    })
}

fn receiver(plan: &Plan) -> Option<usize> {
    plan.streams
        .iter()
        .position(|item| item.width.is_some() && lossy(item))
        .or_else(|| {
            plan.streams
                .iter()
                .position(|item| item.sample_rate.is_some() && lossy(item))
        })
}

pub(super) fn apply_to_plan(source: &MediaInfo, plan: &mut Plan) -> Result<(), EngineError> {
    let Some(settings) = plan.config.compression.clone() else {
        return Ok(());
    };
    let target = if settings.reduce_file_size && settings.mode == CompressionMode::TargetSize {
        settings.target
    } else {
        None
    };
    plan.target_size_bytes = target.map(TargetSize::bytes).transpose()?;
    let receiver = receiver(plan);
    for (position, item) in plan.streams.iter_mut().enumerate() {
        let Some(profile) = item.encoding.as_ref() else {
            continue;
        };
        let kind = media(item, profile)?;
        let mut ordinary = settings.clone();
        if target.is_some() {
            ordinary.mode = CompressionMode::HighQuality;
            ordinary.target = None;
            // Reserve every non-receiver lossy audio track at an actual ABR.
            // A Vorbis/MP3 quality number is not an estimated fixed bitrate.
            if Some(position) != receiver {
                if let CompressionMedia::Audio {
                    codec,
                    sample_rate,
                    channels,
                } = kind
                {
                    if lossy(item) {
                        let bitrate =
                            super::encoding::lossy_bitrate(codec, sample_rate, channels, None)?;
                        ordinary.mode = CompressionMode::Custom;
                        ordinary.custom_audio = Some(AudioRateControl::AverageBitrate {
                            bits_per_second: u32::try_from(bitrate)
                                .map_err(|_| invalid("The required audio bitrate is too large."))?,
                        });
                    }
                }
            }
        }
        item.encoding = Some(apply_compression(profile, kind, &ordinary, None)?.encoding);
    }
    let Some(target) = target else {
        return Ok(());
    };
    let Some(receiver) = receiver else {
        if plan.streams.iter().any(|item| item.encoding.is_some()) {
            return Err(invalid("A strict target cannot be guaranteed by newly encoding only PCM or lossless streams. Choose a suitable lossy codec or another compression mode."));
        }
        if plan.config.video_audio_tracks.is_some() {
            validate_deferred_reserves(source, plan, usize::MAX, target)?;
            plan.deferred_target_allocation = true;
            return Ok(());
        }
        let bytes = source.byte_size.ok_or_else(|| {
            invalid("A target for unchanged streams requires a known source size.")
        })?;
        if bytes > target.bytes()? {
            return Err(invalid("This target cannot contain the unchanged source streams. Choose a suitable lossy codec or increase the target."));
        }
        // Actual remux bytes remain subject to the final Target Not Met gate.
        return Ok(());
    };
    if (plan.config.video_audio_tracks.is_some() && plan.composition_timing.is_none())
        || plan.streams.iter().any(|stream| {
            stream
                .audio_filters
                .as_ref()
                .is_some_and(|filters| filters.removes_silence() && filters.needs_measurement())
        })
    {
        // Required codec/layout/target syntax and fixed-stream policies have
        // been validated. Content-dependent duration cannot justify allocation
        // until the bounded decoded count pass has completed.
        validate_deferred_reserves(source, plan, receiver, target)?;
        plan.deferred_target_allocation = true;
        return Ok(());
    }
    let budget = budget(source, plan, receiver, target)?;
    let item = &mut plan.streams[receiver];
    let profile = item.encoding.as_ref().unwrap();
    let kind = media(item, profile)?;
    let bitrate = applicable_target_bitrate(kind, budget.average_bitrate)?;
    item.encoding = Some(apply_compression(profile, kind, &settings, Some(bitrate))?.encoding);
    plan.deferred_target_allocation = false;
    Ok(())
}

fn container_overhead(plan: &Plan, target_bytes: u64) -> Result<u64, EngineError> {
    // Conservative allowances, never promises about finalized mux bytes.
    Ok(match plan.output()?.format {
        OutputFormat::MpegTs => target_bytes.div_ceil(20).max(4096),
        OutputFormat::Avi | OutputFormat::Asf | OutputFormat::Wma => {
            target_bytes.div_ceil(50).max(8192)
        }
        _ => target_bytes.div_ceil(100).max(4096),
    })
}

fn validate_deferred_reserves(
    source: &MediaInfo,
    plan: &Plan,
    receiver: usize,
    target: TargetSize,
) -> Result<(), EngineError> {
    let target_bytes = target.bytes()?;
    let mut reserved = metadata_bytes(source, plan)?
        .checked_add(container_overhead(plan, target_bytes)?)
        .ok_or_else(|| invalid("The required fixed target budget exceeds supported bounds."))?;
    for (index, item) in plan.streams.iter().enumerate() {
        if index == receiver {
            continue;
        }
        if plan.config.video_audio_tracks.is_some() {
            // Timed/copied payload is measured before allocation, never priced
            // as zero or bounded by unrelated removed-source bytes here.
            continue;
        }
        let original = source
            .streams
            .iter()
            .find(|stream| stream.index == item.index)
            .ok_or_else(|| invalid("The accepted auxiliary source is missing."))?;
        // Independent silence edits currently accept only one timed track and
        // static artwork. Do not assign imaginary duration/zero payload to any
        // future composition that needs a shared edit map or measured budget.
        if item.encoding.is_some()
            || !original
                .video
                .as_ref()
                .is_some_and(|video| video.attached_picture)
        {
            return Err(invalid("Silence removal target allocation requires an explicit shared timeline for additional tracks."));
        }
        reserved = reserved
            .checked_add(source.byte_size.ok_or_else(|| {
                invalid("Retained artwork has no reliable cached payload bound for this target.")
            })?)
            .ok_or_else(|| invalid("The required fixed target budget exceeds supported bounds."))?;
    }
    if reserved >= target_bytes {
        return Err(invalid("The requested target cannot contain required artwork, metadata and container data. Increase the target."));
    }
    Ok(())
}

fn metadata_bytes(source: &MediaInfo, plan: &Plan) -> Result<u64, EngineError> {
    if let Some(metadata) = &plan.metadata {
        return Ok(metadata.reserved_bytes);
    }
    let mut total = 0u64;
    let entries = source
        .metadata
        .iter()
        .chain(
            source
                .streams
                .iter()
                .filter(|stream| {
                    plan.streams
                        .iter()
                        .any(|selected| selected.index == stream.index)
                })
                .flat_map(|stream| &stream.metadata),
        )
        .chain(source.chapters.iter().flat_map(|chapter| &chapter.metadata));
    for entry in entries {
        total = total
            .checked_add(entry.key.len() as u64)
            .and_then(|value| value.checked_add(entry.value.len() as u64))
            .and_then(|value| value.checked_add(64))
            .ok_or_else(|| invalid("The required metadata budget exceeds supported bounds."))?;
    }
    total
        .checked_add(source.chapters.len() as u64 * 64)
        .ok_or_else(|| invalid("The required chapter budget exceeds supported bounds."))
}

/// A timing measurement changes only the variable target allocation. Accepted
/// codec-specific presets and all other streams remain frozen as submitted.
pub(super) fn rebudget_measured_target(
    source: &MediaInfo,
    plan: &mut Plan,
) -> Result<(), EngineError> {
    let Some(settings) = plan.config.compression.clone() else {
        return Ok(());
    };
    let Some(target) = settings
        .target
        .filter(|_| settings.reduce_file_size && settings.mode == CompressionMode::TargetSize)
    else {
        return Ok(());
    };
    if plan.target_size_bytes != Some(target.bytes()?) {
        return Err(invalid(
            "The accepted target size and compression settings disagree.",
        ));
    }
    let Some(receiver) = receiver(plan) else {
        if plan.config.video_audio_tracks.is_some() {
            let timing = plan.composition_timing.as_ref().ok_or_else(|| {
                invalid("A retained-stream target requires actual timing and payload measurement.")
            })?;
            timing.required(
                source,
                &plan
                    .streams
                    .iter()
                    .map(|stream| stream.index)
                    .collect::<Vec<_>>(),
            )?;
            let mut reserved = metadata_bytes(source, plan)?
                .checked_add(container_overhead(plan, target.bytes()?)?)
                .ok_or_else(|| invalid("The retained-stream target budget overflowed."))?;
            for stream in &plan.streams {
                reserved = reserved
                    .checked_add(
                        timing.spans[stream.index as usize]
                            .payload_bytes
                            .checked_add(timing.spans[stream.index as usize].header_bytes)
                            .ok_or_else(|| invalid("The retained header budget overflowed."))?,
                    )
                    .ok_or_else(|| invalid("The retained-stream target budget overflowed."))?;
            }
            if reserved > target.bytes()? {
                return Err(invalid("The target cannot contain the measured unchanged tracks and required container data. Increase it or explicitly choose encoding."));
            }
            plan.deferred_target_allocation = false;
        }
        return Ok(());
    };
    if plan.config.video_audio_tracks.is_some() && plan.composition_timing.is_none() {
        return Err(invalid(
            "Target allocation requires measured retained-track timing.",
        ));
    }
    if plan.streams.iter().any(|stream| {
        stream
            .audio_filters
            .as_ref()
            .is_some_and(|filters| filters.needs_measurement())
    }) {
        return Err(invalid(
            "Target allocation requires the actual completed audio measurement.",
        ));
    }
    let allocation = budget(source, plan, receiver, target)?;
    let item = &mut plan.streams[receiver];
    let profile = item
        .encoding
        .as_ref()
        .ok_or_else(|| invalid("The accepted target encoder is missing."))?;
    let kind = media(item, profile)?;
    let bitrate = applicable_target_bitrate(kind, allocation.average_bitrate)?;
    item.encoding = Some(apply_compression(profile, kind, &settings, Some(bitrate))?.encoding);
    plan.deferred_target_allocation = false;
    Ok(())
}

fn stream_output_duration(
    source: &MediaInfo,
    item: &StreamPlan,
    plan: &Plan,
) -> Result<u64, EngineError> {
    if plan.config.video_audio_tracks.is_some() {
        return plan
            .composition_timing
            .as_ref()
            .and_then(|timing| timing.spans.get(item.index as usize))
            .and_then(|span| span.duration_us())
            .ok_or_else(|| {
                invalid("A retained track has no measured positive duration for this target.")
            });
    }
    let stream = source
        .streams
        .iter()
        .find(|stream| stream.index == item.index)
        .ok_or_else(|| invalid("The accepted stream source is missing."))?;
    if let Some(timing) = item
        .audio_filters
        .as_ref()
        .and_then(|filters| filters.timing())
    {
        return timing
            .output_duration_us
            .filter(|duration| *duration > 0)
            .ok_or_else(|| {
                invalid("Target File Size requires a verifiable transformed track duration.")
            });
    }
    // Preserve saved nominal-speed target allocation. New speed plans freeze
    // their own checked track durations above, including measurement overrides.
    stream
        .duration_us
        .filter(|duration| *duration > 0)
        .or(source.duration_us.filter(|duration| *duration > 0))
        .map(|duration| duration as u64)
        .ok_or_else(|| invalid("Target File Size requires a verifiable positive duration."))
}

fn budget(
    source: &MediaInfo,
    plan: &Plan,
    receiver: usize,
    target: TargetSize,
) -> Result<TargetBudget, EngineError> {
    let duration = if plan.config.video_audio_tracks.is_some()
        || plan.streams[receiver]
            .audio_filters
            .as_ref()
            .and_then(|filters| filters.timing())
            .is_some()
    {
        stream_output_duration(source, &plan.streams[receiver], plan)?
    } else {
        source
            .duration_us
            .filter(|duration| *duration > 0)
            .map(|duration| duration as u64)
            .ok_or_else(|| invalid("Target File Size requires a verifiable positive duration."))?
    };
    let duration_ms = duration.div_ceil(1_000);
    let target_bytes = target.bytes()?;
    let mut input = TargetBudgetInput {
        duration_ms,
        retained_streams: Vec::new(),
        other_encoded_streams: Vec::new(),
        artwork_bytes: 0,
        subtitle_bytes: 0,
        metadata_bytes: metadata_bytes(source, plan)?,
        container_overhead_bytes: container_overhead(plan, target_bytes)?,
        minimum_bitrate: 1,
    };
    for (position, item) in plan.streams.iter().enumerate() {
        if position == receiver {
            continue;
        }
        let original = source
            .streams
            .iter()
            .find(|stream| stream.index == item.index)
            .ok_or_else(|| invalid("The accepted stream source is missing."))?;
        if let Some(profile) = &item.encoding {
            let bitrate = profile.bit_rate.filter(|rate| *rate > 0).or_else(|| {
                if profile.codec.starts_with("pcm_") {
                    item.sample_rate.zip(item.channels).zip(profile.bit_depth)
                        .map(|((rate, channels), depth)| u64::from(rate) * u64::from(channels) * u64::from(depth))
                } else { None }
            }).ok_or_else(|| invalid("A required lossless or constant-quality auxiliary stream has no reliable target-size budget. Choose an applicable bitrate/codec or another compression mode."))?;
            input.other_encoded_streams.push(RetainedPayload::Bitrate {
                bits_per_second: bitrate,
                duration_ms: if plan.config.video_audio_tracks.is_some()
                    || item
                        .audio_filters
                        .as_ref()
                        .and_then(|filters| filters.timing())
                        .is_some()
                {
                    stream_output_duration(source, item, plan)?.div_ceil(1_000)
                } else {
                    stream_output_duration(source, item, plan)?
                        .div_ceil(1_000)
                        .min(duration_ms)
                },
            });
        } else {
            // Unknown subtitle/artwork or copied payload is never counted as
            // zero. The complete known input is a conservative upper bound;
            // this deliberately refuses targets that cannot be justified yet.
            let payload = if plan.config.video_audio_tracks.is_some() {
                RetainedPayload::Bytes(
                    plan.composition_timing
                        .as_ref()
                        .and_then(|timing| timing.spans.get(item.index as usize))
                        .and_then(|span| span.payload_bytes.checked_add(span.header_bytes))
                        .filter(|bytes| *bytes > 0)
                        .ok_or_else(|| {
                            invalid("A retained stream has no measured payload for this target.")
                        })?,
                )
            } else if let Some(bitrate) = original.bit_rate.filter(|rate| *rate > 0) {
                RetainedPayload::Bitrate {
                    bits_per_second: bitrate,
                    duration_ms: if plan.config.video_audio_tracks.is_some()
                        || item
                            .audio_filters
                            .as_ref()
                            .and_then(|filters| filters.timing())
                            .is_some()
                    {
                        stream_output_duration(source, item, plan)?.div_ceil(1_000)
                    } else {
                        stream_output_duration(source, item, plan)?
                            .div_ceil(1_000)
                            .min(duration_ms)
                    },
                }
            } else {
                RetainedPayload::Bytes(source.byte_size.ok_or_else(|| {
                    invalid("A retained stream has no reliable payload bound for this target.")
                })?)
            };
            input.retained_streams.push(payload);
        }
    }
    target_budget(target, &input)
}

fn applicable_target_bitrate(kind: CompressionMedia, ceiling: u64) -> Result<u64, EngineError> {
    let CompressionMedia::Audio {
        codec,
        sample_rate,
        channels,
    } = kind
    else {
        return if ceiling > 0 {
            Ok(ceiling.min(1_000_000_000))
        } else {
            Err(invalid("The target leaves no usable video bitrate."))
        };
    };
    let ceiling = ceiling.min(u64::from(u32::MAX)) as u32;
    let valid =
        |rate| super::encoding::lossy_bitrate(codec, sample_rate, channels, Some(rate)).is_ok();
    if valid(ceiling) {
        return Ok(u64::from(ceiling));
    }
    if matches!(
        codec,
        AudioCodec::Mp3 | AudioCodec::Ac3 | AudioCodec::AmrNb | AudioCodec::AmrWb
    ) {
        // Candidates are revalidated by the single encoding authority. Custom
        // bitrate controls remain exact; only a target ceiling is rounded down.
        return [
            640_000, 576_000, 512_000, 448_000, 384_000, 320_000, 256_000, 224_000, 192_000,
            160_000, 144_000, 128_000, 112_000, 96_000, 80_000, 64_000, 56_000, 48_000, 40_000,
            32_000, 24_000, 23_850, 23_050, 19_850, 18_250, 16_000, 15_850, 14_250, 12_650, 12_200,
            10_200, 8_850, 8_000, 7_950, 7_400, 6_700, 6_600, 5_900, 5_150, 4_750,
        ]
        .into_iter()
        .find(|rate| *rate <= ceiling && valid(*rate))
        .map(u64::from)
        .ok_or_else(|| {
            invalid("The target budget is below this codec's minimum applicable bitrate.")
        });
    }
    let step = if codec == AudioCodec::Eac3 { 1_000 } else { 1 };
    let ceiling = ceiling / step;
    let baseline = u32::try_from(super::encoding::lossy_bitrate(
        codec,
        sample_rate,
        channels,
        None,
    )?)
    .map_err(|_| invalid("The audio bitrate exceeds supported bounds."))?
        / step;
    if ceiling < baseline {
        if valid(ceiling * step) {
            return Ok(u64::from(ceiling * step));
        }
        return Err(invalid(
            "The target budget is below this codec's minimum applicable bitrate.",
        ));
    }
    let (mut low, mut high) = (baseline, ceiling);
    // At most 32 cheap integer validations, never an encoder-open experiment.
    while low < high {
        let middle = low + (high - low).div_ceil(2);
        if valid(middle * step) {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    Ok(u64::from(low * step))
}

pub(super) fn corrective_plan(
    source: &MediaInfo,
    plan: &Plan,
    actual_bytes: u64,
) -> Result<Option<Plan>, EngineError> {
    let Some(target_bytes) = plan.target_size_bytes else {
        return Ok(None);
    };
    if actual_bytes <= target_bytes || target_bytes == 0 {
        return Ok(None);
    }
    let Some(settings) = plan.config.compression.as_ref() else {
        return Ok(None);
    };
    let Some(target) = settings.target else {
        return Ok(None);
    };
    let Some(receiver) = receiver(plan) else {
        return Ok(None);
    };
    let allocation = budget(source, plan, receiver, target)?;
    if allocation.target_bytes != target_bytes {
        return Err(EngineError::Recovery { detail: "The saved target limit and immutable compression configuration disagree. The valid first output has been preserved.".into() });
    }
    let item = &plan.streams[receiver];
    let profile = item.encoding.as_ref().unwrap();
    let Some(old) = profile.bit_rate.filter(|rate| *rate > 0) else {
        return Ok(None);
    };
    let actual_variable = actual_bytes
        .saturating_sub(allocation.reserved_bytes)
        .max(1);
    // One measured correction leaves a 5% margin on variable payload. Required
    // retained content and accepted geometry/sampling/codec remain unchanged.
    let ceiling = u128::from(old) * u128::from(allocation.encoded_budget_bytes) * 95
        / (u128::from(actual_variable) * 100);
    let kind = media(item, profile)?;
    let Ok(rate) = applicable_target_bitrate(kind, u64::try_from(ceiling).unwrap_or(u64::MAX))
    else {
        return Ok(None);
    };
    if rate >= old {
        return Ok(None);
    }
    let mut corrected = plan.clone();
    corrected.streams[receiver].encoding =
        Some(apply_compression(profile, kind, settings, Some(rate))?.encoding);
    Ok(Some(corrected))
}
