//! One direct-library execution owner. Corrective work is bounded and never
//! replaces a valid first result until the alternative has passed validation.
use super::{compression, convert, verify_output, Plan, ProcessingProgress};
use crate::{
    media::{self, input::Input},
    CancellationToken, EngineError, MediaInfo, MediaProvider,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

fn storage(error: impl std::fmt::Display) -> EngineError {
    EngineError::Storage {
        detail: error.to_string(),
    }
}

fn canceled(token: &CancellationToken) -> Result<(), EngineError> {
    if token.is_cancelled() {
        Err(EngineError::Cancelled)
    } else {
        Ok(())
    }
}

struct CorrectiveDirectory(PathBuf);
impl CorrectiveDirectory {
    fn create(path: &Path) -> Result<Self, EngineError> {
        let parent = path
            .parent()
            .ok_or_else(|| storage("The working output has no private parent directory."))?;
        let directory = parent.join(format!("corrective-{}", uuid::Uuid::new_v4()));
        // An exclusive directory proves ownership even if the encoder fails
        // before creating its output. Never delete an occupied unknown path.
        fs::create_dir(&directory).map_err(storage)?;
        Ok(Self(directory))
    }
}
impl Drop for CorrectiveDirectory {
    fn drop(&mut self) {
        // All FFmpeg/input owners return before this guard is dropped, including
        // cancellation and error paths. The outer job retains its first result.
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn composition_measurement(
    provider: Arc<dyn MediaProvider>,
    locator: &str,
    source: &MediaInfo,
    plan: &Plan,
    token: Arc<CancellationToken>,
    mut progress: impl FnMut(i64) -> Result<(), EngineError>,
) -> Result<crate::media::timing::Report, EngineError> {
    let indices: Vec<_> = plan.streams.iter().map(|stream| stream.index).collect();
    let open = || -> Result<Input, EngineError> {
        canceled(&token)?;
        let opened = provider.open_source(locator.into())?;
        let input = Input::open(opened, provider.clone(), token.clone())?;
        if input.source_identity()? != source.source_identity {
            return Err(EngineError::SourceAccess {
                detail: "The source changed before retained-track timing analysis.".into(),
            });
        }
        Ok(input)
    };
    let origin = super::common_origin(source).unwrap_or(0);
    let mut report =
        crate::media::timing::scan(open()?, source, &indices, token.clone(), |position| {
            let elapsed =
                position
                    .checked_sub(origin)
                    .ok_or_else(|| EngineError::InvalidMedia {
                        detail: "The retained-track analysis progress timeline overflowed.".into(),
                    })?;
            progress(elapsed.max(0))
        })?;
    if report.required(source, &indices).is_err() {
        crate::media::timing::decode_missing(
            open()?,
            source,
            &indices,
            &mut report,
            token.clone(),
        )?;
    }
    report.required(source, &indices)?;
    Ok(report)
}
fn output_measurement(
    path: &Path,
    info: &MediaInfo,
    token: Arc<CancellationToken>,
) -> Result<crate::media::timing::Report, EngineError> {
    let indices: Vec<_> = info.streams.iter().map(|stream| stream.index).collect();
    let mut report = crate::media::timing::scan(
        Input::open_file(path, token.clone())?,
        info,
        &indices,
        token.clone(),
        |_| Ok(()),
    )?;
    if report.required(info, &indices).is_err() {
        crate::media::timing::decode_missing(
            Input::open_file(path, token.clone())?,
            info,
            &indices,
            &mut report,
            token.clone(),
        )?;
    }
    report.required(info, &indices)?;
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn run(
    provider: Arc<dyn MediaProvider>,
    locator: &str,
    source: &MediaInfo,
    actual_plan: &Plan,
    canonical: &Plan,
    path: &Path,
    token: Arc<CancellationToken>,
    progress: &mut impl FnMut(ProcessingProgress) -> Result<(), EngineError>,
) -> Result<MediaInfo, EngineError> {
    canceled(&token)?;
    if actual_plan.deferred_target_allocation {
        return Err(EngineError::Configuration {
            detail:
                "The target bitrate has not been allocated from actual processed audio duration."
                    .into(),
        });
    }
    let opened = provider.open_source(locator.into())?;
    let input = Input::open(opened, provider.clone(), token.clone())?;
    if input.source_identity()? != source.source_identity {
        return Err(EngineError::SourceAccess {
            detail:
                "The original source changed after inspection. Select it again before processing."
                    .into(),
        });
    }
    canceled(&token)?;
    // Native access and source verification are preparation, including when
    // reopening the source for a corrective attempt.
    if !actual_plan.streams.iter().any(|stream| {
        stream
            .audio_filters
            .as_ref()
            .is_some_and(|filters| filters.reverses())
    }) {
        progress(ProcessingProgress::Started)?;
    }
    let observed = convert(
        input,
        source,
        actual_plan,
        path,
        token.clone(),
        &mut *progress,
    )?;
    canceled(&token)?;
    progress(ProcessingProgress::Validating)?;
    let info = media::inspect_file(path, token.clone())?;
    // A corrective bitrate must preserve every accepted media requirement.
    // Size attainment is a separate Jobs decision, never a validity shortcut.
    let mut verified = canonical.clone();
    if canonical.config.video_audio_tracks.is_some() {
        let indices: Vec<_> = canonical
            .streams
            .iter()
            .map(|stream| stream.index)
            .collect();
        let mut measured = observed.ok_or_else(|| EngineError::Internal {
            detail: "Explicit composition produced no timing evidence.".into(),
        })?;
        if measured.required(source, &indices).is_err() {
            if let Some(accepted) = &canonical.composition_timing {
                measured = accepted.clone();
            } else {
                measured = composition_measurement(
                    provider.clone(),
                    locator,
                    source,
                    canonical,
                    token.clone(),
                    |_| Ok(()),
                )?;
            }
        }
        verified.composition_timing = Some(measured);
        verified.output_timing = Some(output_measurement(path, &info, token.clone())?);
    }
    verify_output(&info, source, &verified)?;
    canceled(&token)?;
    Ok(info)
}

/// Execute at most two real encodes: the accepted plan and, only after measuring
/// a valid target miss, one applicable bitrate correction. No native route is
/// attempted here; native processing integration remains a separate work unit.
pub(crate) fn execute_conversion(
    provider: Arc<dyn MediaProvider>,
    locator: &str,
    source: &MediaInfo,
    plan: &Plan,
    path: &Path,
    token: Arc<CancellationToken>,
    mut progress: impl FnMut(ProcessingProgress) -> Result<(), EngineError>,
) -> Result<MediaInfo, EngineError> {
    // Coded duration includes lossy priming/padding, and WSOLA boundaries are
    // content-dependent. Analyze the accepted graph before an EOF fade or
    // normalization, checking actual decoded timing and measurable finite audio.
    // This never encodes intermediate samples.
    // This execution-local plan never rewrites the persisted accepted request.
    let mut composition_plan = None;
    if plan.config.video_audio_tracks.is_some() && plan.target_size_bytes.is_some() {
        let mut measured = plan.clone();
        measured.composition_timing = Some(composition_measurement(
            provider.clone(),
            locator,
            source,
            plan,
            token.clone(),
            |position| progress(ProcessingProgress::AnalysisTimestamp(position)),
        )?);
        compression::rebudget_measured_target(source, &mut measured)?;
        composition_plan = Some(measured);
    }
    let plan = composition_plan.as_ref().unwrap_or(plan);
    let measured_plan = if plan.streams.iter().any(|stream| {
        stream
            .audio_filters
            .as_ref()
            .is_some_and(|filters| filters.needs_measurement())
    }) {
        canceled(&token)?;
        let opened = provider.open_source(locator.into())?;
        let input = Input::open(opened, provider.clone(), token.clone())?;
        if input.source_identity()? != source.source_identity {
            return Err(EngineError::SourceAccess {
                detail:
                    "The original source changed before audio timing analysis. Select it again."
                        .into(),
            });
        }
        let counts = super::transcode::measure_audio_duration(
            input,
            source,
            plan,
            path.parent()
                .ok_or_else(|| storage("The working output has no private scratch directory."))?,
            token.clone(),
            |position| progress(ProcessingProgress::AnalysisTimestamp(position)),
        )?;
        // The count pass owns and drops its first input before run() reopens.
        let mut measured_plan = plan.clone();
        for (index, samples, rate) in counts {
            measured_plan
                .streams
                .iter_mut()
                .find(|stream| stream.index == index)
                .and_then(|stream| stream.audio_filters.as_mut())
                .ok_or_else(|| EngineError::Internal {
                    detail: "Measured audio track is absent from the accepted plan.".into(),
                })?
                .apply_measurement(samples, rate)?;
        }
        if measured_plan.target_size_bytes.is_some() {
            compression::rebudget_measured_target(source, &mut measured_plan)?;
        }
        Some(measured_plan)
    } else {
        None
    };
    let plan = measured_plan.as_ref().unwrap_or(plan);
    let first = run(
        provider.clone(),
        locator,
        source,
        plan,
        plan,
        path,
        token.clone(),
        &mut progress,
    )?;
    let first_size = fs::symlink_metadata(path).map_err(storage)?;
    if !first_size.is_file() || first_size.len() == 0 {
        return Err(EngineError::InvalidMedia {
            detail: "The finalized working output is not a nonempty owned file.".into(),
        });
    }
    let Some(corrected) = compression::corrective_plan(source, plan, first_size.len())? else {
        return Ok(first);
    };
    canceled(&token)?;
    let scratch = CorrectiveDirectory::create(path)?;
    let alternative = scratch
        .0
        .join(format!("output.{}", plan.output()?.extension));
    progress(ProcessingProgress::Restarted)?;
    let candidate = run(
        provider,
        locator,
        source,
        &corrected,
        plan,
        &alternative,
        token.clone(),
        &mut progress,
    );
    let candidate = match candidate {
        Ok(candidate) => candidate,
        Err(
            error @ (EngineError::Cancelled
            | EngineError::SourceAccess { .. }
            | EngineError::Storage { .. }
            | EngineError::InvalidStorageRoot
            | EngineError::Recovery { .. }
            | EngineError::Platform { .. }
            | EngineError::Internal { .. }),
        ) => return Err(error),
        // An inapplicable/failed corrective encode cannot invalidate the valid
        // first result. It remains a truthful Target Not Met candidate, never a
        // successful target-size conversion. There is no additional retry loop.
        Err(_) => return Ok(first),
    };
    canceled(&token)?;
    let candidate_size = fs::symlink_metadata(&alternative).map_err(storage)?;
    if !candidate_size.is_file() || candidate_size.len() == 0 {
        return Err(EngineError::InvalidMedia {
            detail: "The corrective output is not a nonempty owned file.".into(),
        });
    }
    if candidate_size.len() >= first_size.len() {
        return Ok(first);
    }
    // convert() exclusively created the first path and committed both files.
    // Both paths belong to this worker's private job directory. Rename never
    // targets a user original or published destination.
    fs::rename(&alternative, path).map_err(storage)?;
    fs::File::open(path.parent().unwrap())
        .and_then(|directory| directory.sync_all())
        .map_err(storage)?;
    canceled(&token)?;
    Ok(candidate)
}
