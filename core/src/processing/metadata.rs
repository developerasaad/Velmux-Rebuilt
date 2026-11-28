//! Frozen dictionary scopes, mux options and readback expectations for new jobs.
//! Older accepted plans omit this payload and retain their existing behavior.
use super::Plan;
use crate::{
    configuration::{
        invalid, metadata as rules, MetadataChange, MetadataField, Operation, OutputFormat,
    },
    ffmpeg::sys,
    EngineError, MediaInfo, MetadataEntry, StreamKind,
};
use serde::{Deserialize, Serialize};
use std::{ffi::CString, ptr};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum MetadataScope {
    Container,
    Stream { index: u32 },
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct DictionaryMutation {
    pub scope: MetadataScope,
    pub key: String,
    pub value: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct MetadataExpectation {
    pub scope: MetadataScope,
    pub key: String,
    pub value: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct MuxOption {
    pub key: String,
    pub value: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct MetadataPlan {
    pub mutations: Vec<DictionaryMutation>,
    pub mux_options: Vec<MuxOption>,
    pub expectations: Vec<MetadataExpectation>,
    pub reserved_bytes: u64,
}

fn mutate(entries: &mut Vec<MetadataEntry>, key: &str, value: Option<&str>) {
    entries.retain(|entry| !entry.key.eq_ignore_ascii_case(key));
    if let Some(value) = value {
        entries.push(MetadataEntry {
            key: key.into(),
            value: value.into(),
        });
    }
}
fn byte_reserve<'a>(
    mut entries: impl Iterator<Item = &'a MetadataEntry>,
    chapters: usize,
) -> Result<u64, EngineError> {
    entries.try_fold(chapters as u64 * 64, |total, entry| {
        total
            .checked_add(entry.key.len() as u64)
            .and_then(|value| value.checked_add(entry.value.len() as u64))
            .and_then(|value| value.checked_add(64))
            .ok_or_else(|| invalid("The required metadata budget exceeds supported bounds."))
    })
}
fn append(result: &mut MetadataPlan, scope: &MetadataScope, key: &str, value: Option<String>) {
    result.mutations.push(DictionaryMutation {
        scope: scope.clone(),
        key: key.into(),
        value,
    });
}

pub(super) fn freeze(source: &MediaInfo, plan: &Plan) -> Result<MetadataPlan, EngineError> {
    let format = plan.output()?.format;
    let config = &plan.config;
    let mut retained = source.clone();
    retained.streams = plan
        .streams
        .iter()
        .map(|item| {
            source
                .streams
                .iter()
                .find(|stream| stream.index == item.index)
                .cloned()
                .ok_or_else(|| invalid("A retained metadata source is missing."))
        })
        .collect::<Result<_, _>>()?;
    let mut result = MetadataPlan {
        mutations: Vec::new(),
        mux_options: Vec::new(),
        expectations: Vec::new(),
        reserved_bytes: 0,
    };
    if matches!(format, OutputFormat::Aiff | OutputFormat::Aac) {
        result.mux_options.push(MuxOption {
            key: "write_id3v2".into(),
            value: "1".into(),
        });
        if format == OutputFormat::Aiff {
            result.mux_options.push(MuxOption {
                key: "id3v2_version".into(),
                value: "4".into(),
            });
        }
    }
    // Sole-audio source comments can be stored on the stream (Vorbis/Opus).
    // Promote those known media-level tags when the destination stores them at
    // file scope, before explicit edits so Clear cannot resurrect source tags.
    // Never promote arbitrary video-track titles into the file title.
    if config.operation == Operation::AudioConverter {
        let audio: Vec<_> = retained
            .streams
            .iter()
            .filter(|stream| stream.kind == StreamKind::Audio)
            .collect();
        if audio.len() == 1 {
            for key in [
                "comment",
                "description",
                "copyright",
                "album_artist",
                "composer",
                "track",
                "disc",
                "lyrics",
            ] {
                if rules::values(&retained.metadata, &[key]).is_empty() {
                    let values = rules::values(&audio[0].metadata, &[key]);
                    if values.len() > 1 {
                        return Err(invalid("The source has conflicting audio metadata values. Choose another representation or an explicit metadata decision."));
                    }
                    if let Some(value) = values.into_iter().next() {
                        append(&mut result, &MetadataScope::Container, key, Some(value));
                    }
                }
            }
        }
    }
    for field in rules::FIELDS {
        let change = config
            .metadata_edits
            .iter()
            .find(|edit| edit.field == field)
            .map(|edit| &edit.change)
            .unwrap_or(&MetadataChange::Unchanged);
        let policy = match rules::policy(&retained, config.operation, format, field) {
            Ok(policy) => policy,
            Err(reason) => {
                if !matches!(change, MetadataChange::Unchanged) {
                    return Err(invalid(format!("{}: {reason}", field.label())));
                }
                continue;
            }
        };
        if policy.conflicting && matches!(change, MetadataChange::Unchanged) {
            return Err(invalid(format!("{} has different source values in metadata aliases/scopes that this representation combines. Choose Set or Clear explicitly, or another compatible representation; no value was silently selected.", field.label())));
        }
        let scope = match policy.scope {
            rules::Scope::Container => MetadataScope::Container,
            rules::Scope::AudioStream(index) => MetadataScope::Stream {
                index: plan
                    .streams
                    .iter()
                    .position(|item| item.index == index)
                    .ok_or_else(|| invalid("The sole metadata audio track is not retained."))?
                    as u32,
            },
        };
        let value = match change {
            MetadataChange::Unchanged => policy.source_value,
            MetadataChange::Set { value } => Some(value.clone()),
            MetadataChange::Clear => None,
        };
        // Only aliases actually combined by this output representation are
        // removed together. Distinct comment/description slots stay independent.
        if !matches!(change, MetadataChange::Unchanged)
            || (field == MetadataField::Description && rules::combines_description(format))
        {
            for key in policy.aliases {
                append(&mut result, &scope, key, None);
                if *key != policy.key {
                    result.expectations.push(MetadataExpectation {
                        scope: scope.clone(),
                        key: (*key).into(),
                        value: None,
                    });
                }
                if matches!(scope, MetadataScope::Stream { .. }) {
                    append(&mut result, &MetadataScope::Container, key, None);
                }
            }
        }
        if value.is_some() || !matches!(change, MetadataChange::Unchanged) {
            append(&mut result, &scope, policy.key, value.clone());
        }
        result.expectations.push(MetadataExpectation {
            scope,
            key: policy.key.into(),
            value,
        });
    }
    let mut global = retained.metadata.clone();
    let mut streams: Vec<_> = retained
        .streams
        .iter()
        .map(|stream| stream.metadata.clone())
        .collect();
    for mutation in &result.mutations {
        let entries = match mutation.scope {
            MetadataScope::Container => &mut global,
            MetadataScope::Stream { index } => streams
                .get_mut(index as usize)
                .ok_or_else(|| invalid("The frozen metadata stream is missing."))?,
        };
        mutate(entries, &mutation.key, mutation.value.as_deref());
    }
    // Vorbis/ASF have one description/comment representation. Unrelated audio
    // metadata cannot be silently collapsed just because no editor is open.
    if rules::combines_description(format) {
        let mut values = rules::values(&global, &["description", "comment"]);
        if matches!(format, OutputFormat::Ogg | OutputFormat::Opus) {
            for stream in &streams {
                values.extend(rules::values(stream, &["description", "comment"]))
            }
        }
        values.sort();
        values.dedup();
        if values.len() > 1 {
            return Err(invalid("This representation combines different comment and description values. Set or clear Description explicitly where applicable, or choose MP4, Matroska, MP3 or another format with separate fields."));
        }
    }
    if matches!(format, OutputFormat::Matroska | OutputFormat::Webm) {
        for (index, stream) in retained.streams.iter().enumerate() {
            for key in ["title", "language"] {
                let values = rules::values(&stream.metadata, &[key]);
                if values.len() == 1 {
                    result.expectations.push(MetadataExpectation {
                        scope: MetadataScope::Stream {
                            index: index as u32,
                        },
                        key: key.into(),
                        value: values.into_iter().next(),
                    });
                }
            }
        }
    }
    result.reserved_bytes = byte_reserve(
        global.iter().chain(streams.iter().flatten()).chain(
            retained
                .chapters
                .iter()
                .flat_map(|chapter| &chapter.metadata),
        ),
        retained.chapters.len(),
    )?;
    Ok(result)
}

/// The owned output context and its stream array have already been allocated.
/// Strings are copied by av_dict_set; no Rust buffer is borrowed past this call.
pub(super) unsafe fn apply(
    out: *mut sys::AVFormatContext,
    options: &mut *mut sys::AVDictionary,
    metadata: &MetadataPlan,
    format: OutputFormat,
) -> Result<(), EngineError> {
    if out.is_null() {
        return Err(invalid("The metadata output context is missing."));
    }
    for mutation in &metadata.mutations {
        let dictionary = match mutation.scope {
            MetadataScope::Container => &mut (*out).metadata,
            MetadataScope::Stream { index } => {
                if index >= (*out).nb_streams || (*out).streams.is_null() {
                    return Err(invalid("The frozen metadata stream is outside the output."));
                }
                let stream = *(*out).streams.add(index as usize);
                if stream.is_null() {
                    return Err(invalid("The frozen metadata stream is missing."));
                }
                &mut (*stream).metadata
            }
        };
        let key = CString::new(mutation.key.as_str())
            .map_err(|_| invalid("The frozen metadata key contains a null byte."))?;
        let value = mutation
            .value
            .as_ref()
            .map(|value| {
                CString::new(value.as_str())
                    .map_err(|_| invalid("The frozen metadata value contains a null byte."))
            })
            .transpose()?;
        if sys::av_dict_set(
            dictionary,
            key.as_ptr(),
            value.as_ref().map_or(ptr::null(), |value| value.as_ptr()),
            0,
        ) < 0
        {
            return Err(EngineError::Muxing {
                detail: "Unable to allocate the accepted metadata dictionary.".into(),
            });
        }
    }
    for option in &metadata.mux_options {
        let allowed = option.key == "write_id3v2"
            && option.value == "1"
            && matches!(format, OutputFormat::Aiff | OutputFormat::Aac)
            || option.key == "id3v2_version" && option.value == "4" && format == OutputFormat::Aiff;
        if !allowed {
            return Err(invalid("The frozen metadata mux option is unsupported."));
        }
        let key = CString::new(option.key.as_str()).unwrap();
        let value = CString::new(option.value.as_str()).unwrap();
        if sys::av_dict_set(options, key.as_ptr(), value.as_ptr(), 0) < 0 {
            return Err(EngineError::Muxing {
                detail: "Unable to allocate the accepted metadata mux options.".into(),
            });
        }
    }
    Ok(())
}

pub(super) fn verify(info: &MediaInfo, metadata: &MetadataPlan) -> Result<(), EngineError> {
    for expected in &metadata.expectations {
        let entries = match expected.scope {
            MetadataScope::Container => &info.metadata,
            MetadataScope::Stream { index } => {
                &info
                    .streams
                    .get(index as usize)
                    .ok_or_else(|| invalid("The finalized metadata track is missing."))?
                    .metadata
            }
        };
        let actual = rules::values(entries, &[&expected.key]);
        let correct = match &expected.value {
            None => actual.is_empty(),
            Some(value) => {
                (actual.len() == 1 && actual[0] == *value)
                    || (matches!(expected.scope, MetadataScope::Stream { .. })
                        && expected.key.eq_ignore_ascii_case("language")
                        && value == "und"
                        && actual.is_empty())
            }
        };
        if !correct {
            return Err(EngineError::InvalidMedia { detail: format!("Finalized {} metadata does not match its accepted Set, Clear or preservation decision.", expected.key) });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::configuration::{ConversionConfig, MetadataEdit};
    use serde_json::json;

    fn source() -> MediaInfo {
        serde_json::from_value(json!({
            "source_identity":"metadata-scope-fixture", "container":"matroska",
            "metadata":[{"key":"title","value":"File title"},
                {"key":"comment","value":"Independent comment"},
                {"key":"description","value":"Description"}],
            "chapters":[], "staged":false,
            "streams":[{"id":"audio-stable-id", "index":7, "container_id":7,
                "kind":"Audio", "codec_id":0, "codec":"pcm_s16le",
                "decoder_available":true, "disposition":0,
                "metadata":[{"key":"title","value":"Track title"},
                    {"key":"language","value":"eng"}]}]
        }))
        .unwrap()
    }
    fn plan(format: OutputFormat, operation: Operation, edits: Vec<MetadataEdit>) -> Plan {
        let mut config: ConversionConfig = serde_json::from_value(json!({
            "operation":"AudioConverter", "format":"Matroska", "video_codec":"Copy",
            "audio_codec":"Copy", "video_size":"Original", "frame_rate":"Original",
            "quality":23, "file_name":"metadata"
        }))
        .unwrap();
        config.format = format;
        config.operation = operation;
        config.metadata_edits = edits;
        Plan {
            config,
            streams: vec![super::super::StreamPlan {
                index: 7,
                encoder: None,
                expected_codec: "pcm_s16le".into(),
                width: None,
                height: None,
                sample_rate: None,
                channels: None,
                bit_depth: None,
                encoding: None,
                frame_rate: None,
                audio_filters: None,
                video_transform: None,
            }],
            output: None,
            preview_range: None,
            target_size_bytes: None,
            deferred_target_allocation: false,
            metadata: None,
            composition_timing: None,
            output_timing: None,
        }
    }
    fn edit(field: MetadataField, change: MetadataChange) -> MetadataEdit {
        MetadataEdit { field, change }
    }
    fn apply_to_facts(source: &MediaInfo, metadata: &MetadataPlan) -> MediaInfo {
        let mut output = source.clone();
        // Output stream indices need not be the original demuxer indices.
        output.streams[0].index = 0;
        for mutation in &metadata.mutations {
            let entries = match mutation.scope {
                MetadataScope::Container => &mut output.metadata,
                MetadataScope::Stream { index } => &mut output.streams[index as usize].metadata,
            };
            mutate(entries, &mutation.key, mutation.value.as_deref());
        }
        output
    }

    #[test]
    fn file_title_clear_preserves_independent_track_title_and_comment() {
        let input = source();
        let plan = plan(
            OutputFormat::Matroska,
            Operation::VideoConverter,
            vec![
                edit(MetadataField::Title, MetadataChange::Clear),
                edit(MetadataField::Description, MetadataChange::Clear),
            ],
        );
        let frozen = freeze(&input, &plan).unwrap();
        let output = apply_to_facts(&input, &frozen);
        verify(&output, &frozen).unwrap();
        assert!(rules::values(&output.metadata, &["title", "description"]).is_empty());
        assert_eq!(
            rules::values(&output.metadata, &["comment"]),
            ["Independent comment"]
        );
        assert_eq!(
            rules::values(&output.streams[0].metadata, &["title"]),
            ["Track title"]
        );
        assert_eq!(rules::values(&input.metadata, &["title"]), ["File title"]);
        let mut damaged = output;
        damaged.streams[0].metadata.clear();
        assert!(verify(&damaged, &frozen).is_err());
    }

    #[test]
    fn ogg_combined_scope_requires_explicit_decision_and_uses_output_index() {
        let mut input = source();
        // Description and comment are tested separately below.
        input.metadata.retain(|entry| entry.key == "title");
        let mut plan = plan(OutputFormat::Ogg, Operation::AudioConverter, vec![]);
        assert!(freeze(&input, &plan).is_err());
        for change in [
            MetadataChange::Clear,
            MetadataChange::Set {
                value: "Chosen title".into(),
            },
        ] {
            plan.config.metadata_edits = vec![edit(MetadataField::Title, change.clone())];
            let frozen = freeze(&input, &plan).unwrap();
            let output = apply_to_facts(&input, &frozen);
            verify(&output, &frozen).unwrap();
            assert!(rules::values(&output.metadata, &["title"]).is_empty());
            let expected = match change {
                MetadataChange::Set { value } => vec![value],
                _ => vec![],
            };
            assert_eq!(
                rules::values(&output.streams[0].metadata, &["title"]),
                expected
            );
        }
    }

    #[test]
    fn combined_description_conflict_is_resolved_without_reinserting_aliases() {
        let input = source();
        let mut plan = plan(OutputFormat::Mov, Operation::VideoConverter, vec![]);
        assert!(freeze(&input, &plan).is_err());
        for change in [
            MetadataChange::Clear,
            MetadataChange::Set {
                value: "Chosen description".into(),
            },
        ] {
            plan.config.metadata_edits = vec![edit(MetadataField::Description, change)];
            let frozen = freeze(&input, &plan).unwrap();
            let output = apply_to_facts(&input, &frozen);
            verify(&output, &frozen).unwrap();
            assert!(rules::values(&output.metadata, &["description"]).is_empty());
        }
        // Audio metadata has no Description editor; do not silently collapse
        // independent comment/description values just because the field is hidden.
        plan.config.operation = Operation::AudioConverter;
        plan.config.metadata_edits.clear();
        plan.config.format = OutputFormat::Flac;
        assert!(freeze(&input, &plan).is_err());
    }

    #[test]
    fn unspecified_stream_language_may_be_implicit_but_known_languages_remain_exact() {
        let mut input = source();
        input.streams[0].metadata = vec![MetadataEntry {
            key: "language".into(),
            value: "und".into(),
        }];
        let plan = plan(OutputFormat::Matroska, Operation::VideoConverter, vec![]);
        let frozen = freeze(&input, &plan).unwrap();
        let mut output = apply_to_facts(&input, &frozen);
        output.streams[0].metadata.clear();
        verify(&output, &frozen).unwrap();
        for explicit in ["eng", "fra"] {
            input.streams[0].metadata[0].value = explicit.into();
            let frozen = freeze(&input, &plan).unwrap();
            assert!(verify(&output, &frozen).is_err());
        }
        input.streams[0].metadata = vec![MetadataEntry {
            key: "title".into(),
            value: "und".into(),
        }];
        assert!(verify(&output, &freeze(&input, &plan).unwrap()).is_err());
    }

    #[test]
    fn aiff_native_author_and_id3_artist_require_one_explicit_decision() {
        let mut input = source();
        input.container = "aiff".into();
        input.metadata = vec![
            MetadataEntry {
                key: "author".into(),
                value: "Native artist".into(),
            },
            MetadataEntry {
                key: "artist".into(),
                value: "Different ID3 artist".into(),
            },
        ];
        for format in [OutputFormat::Aiff, OutputFormat::Mp3] {
            let mut plan = plan(format, Operation::AudioConverter, vec![]);
            assert!(freeze(&input, &plan).is_err());
            for change in [
                MetadataChange::Clear,
                MetadataChange::Set {
                    value: "Accepted artist".into(),
                },
            ] {
                plan.config.metadata_edits = vec![edit(MetadataField::Artist, change.clone())];
                let frozen = freeze(&input, &plan).unwrap();
                let output = apply_to_facts(&input, &frozen);
                verify(&output, &frozen).unwrap();
                assert!(rules::values(&output.metadata, &["author"]).is_empty());
                let expected = match change {
                    MetadataChange::Set { value } => vec![value],
                    _ => vec![],
                };
                assert_eq!(rules::values(&output.metadata, &["artist"]), expected);
                let mut stale_author = output;
                stale_author.metadata.push(MetadataEntry {
                    key: "author".into(),
                    value: "Native artist".into(),
                });
                assert!(verify(&stale_author, &frozen).is_err());
            }
        }
    }

    #[test]
    fn id3_options_and_metadata_proof_survive_serialization() {
        let input = source();
        for format in [OutputFormat::Aiff, OutputFormat::Aac] {
            let plan = plan(
                format,
                Operation::AudioConverter,
                vec![edit(
                    MetadataField::Title,
                    MetadataChange::Set {
                        value: "Encoded title".into(),
                    },
                )],
            );
            let frozen = freeze(&input, &plan).unwrap();
            assert!(frozen
                .mux_options
                .iter()
                .any(|option| option.key == "write_id3v2" && option.value == "1"));
            assert_eq!(
                frozen
                    .mux_options
                    .iter()
                    .any(|option| option.key == "id3v2_version"),
                format == OutputFormat::Aiff
            );
            let reloaded: MetadataPlan =
                serde_json::from_slice(&serde_json::to_vec(&frozen).unwrap()).unwrap();
            verify(&apply_to_facts(&input, &reloaded), &reloaded).unwrap();
            assert!(reloaded.reserved_bytes > 0);
        }
    }
}
