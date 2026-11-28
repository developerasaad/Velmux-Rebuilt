//! Cheap text-metadata rules over inspected facts and current intent.
use super::{invalid, original_format, resolve_format, ConversionConfig, Operation, OutputFormat};
use crate::{EngineError, MediaInfo, MetadataEntry, StreamKind};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, uniffi::Enum)]
pub enum MetadataField {
    Title,
    Artist,
    Album,
    Genre,
    RecordedDateTime,
    Description,
    Location,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, uniffi::Enum)]
pub enum MetadataChange {
    Unchanged,
    Set { value: String },
    Clear,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
pub struct MetadataEdit {
    pub field: MetadataField,
    pub change: MetadataChange,
}
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct MetadataFieldOption {
    pub field: MetadataField,
    pub label: String,
    pub source_value: Option<String>,
    pub hint: String,
    pub available: bool,
    pub unavailable_reason: Option<String>,
}

pub(crate) const FIELDS: [MetadataField; 7] = [
    MetadataField::Title,
    MetadataField::Artist,
    MetadataField::Album,
    MetadataField::Genre,
    MetadataField::RecordedDateTime,
    MetadataField::Description,
    MetadataField::Location,
];
impl MetadataField {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Title => "Title",
            Self::Artist => "Artist",
            Self::Album => "Album",
            Self::Genre => "Genre",
            Self::RecordedDateTime => "Recorded date/time",
            Self::Description => "Description",
            Self::Location => "Location",
        }
    }
    fn key(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Artist => "artist",
            Self::Album => "album",
            Self::Genre => "genre",
            Self::RecordedDateTime => "date",
            Self::Description => "description",
            Self::Location => "location",
        }
    }
    fn applicable(self, operation: Operation) -> bool {
        match operation {
            Operation::VideoConverter => matches!(
                self,
                Self::Title | Self::RecordedDateTime | Self::Description | Self::Location
            ),
            Operation::AudioConverter => matches!(
                self,
                Self::Title | Self::Artist | Self::Album | Self::Genre | Self::RecordedDateTime
            ),
        }
    }
}

pub(crate) fn validate_fields(config: &ConversionConfig) -> Result<(), EngineError> {
    if config.metadata_edits.len() > FIELDS.len() {
        return Err(invalid("Each metadata field may be specified only once."));
    }
    let mut seen = HashSet::new();
    for edit in &config.metadata_edits {
        if !seen.insert(edit.field) {
            return Err(invalid("Each metadata field may be specified only once."));
        }
        let MetadataChange::Set { value } = &edit.change else {
            continue;
        };
        let bound = match edit.field {
            MetadataField::Description => 8192,
            MetadataField::RecordedDateTime => 64,
            MetadataField::Location => 128,
            _ => 512,
        };
        if value.trim().is_empty()
            || value.len() > bound
            || value.chars().any(|c| {
                c.is_control()
                    && !(edit.field == MetadataField::Description
                        && matches!(c, '\n' | '\r' | '\t'))
            })
        {
            return Err(invalid(format!("{} must contain 1–{bound} UTF-8 bytes without unsupported control characters. Choose Clear to remove it.", edit.field.label())));
        }
        if edit.field == MetadataField::RecordedDateTime && !valid_date(value) {
            return Err(invalid("Use YYYY-MM-DD or an RFC3339 recorded date/time with an explicit time-zone offset. Other embedded creation times and filesystem timestamps are separate."));
        }
    }
    Ok(())
}

fn valid_date(value: &str) -> bool {
    let b = value.as_bytes();
    let number = |range: std::ops::Range<usize>| -> Option<u32> {
        let bytes = b.get(range)?;
        bytes
            .iter()
            .all(u8::is_ascii_digit)
            .then(|| std::str::from_utf8(bytes).ok()?.parse().ok())
            .flatten()
    };
    if b.len() < 10 || b.get(4) != Some(&b'-') || b.get(7) != Some(&b'-') {
        return false;
    }
    let (Some(year), Some(month), Some(day)) = (number(0..4), number(5..7), number(8..10)) else {
        return false;
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        _ => return false,
    };
    if year == 0 || day == 0 || day > days {
        return false;
    }
    if b.len() == 10 {
        return true;
    }
    if b.len() < 20
        || b.get(10) != Some(&b'T')
        || b.get(13) != Some(&b':')
        || b.get(16) != Some(&b':')
    {
        return false;
    }
    if !number(11..13).is_some_and(|v| v < 24)
        || !number(14..16).is_some_and(|v| v < 60)
        || !number(17..19).is_some_and(|v| v < 60)
    {
        return false;
    }
    let mut at = 19;
    if b.get(at) == Some(&b'.') {
        at += 1;
        let start = at;
        while b.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1
        }
        if at == start || at - start > 9 {
            return false;
        }
    }
    if b.get(at..) == Some(b"Z") {
        return true;
    }
    matches!(b.get(at), Some(b'+') | Some(b'-'))
        && b.len() == at + 6
        && b[at + 3] == b':'
        && number(at + 1..at + 3).is_some_and(|v| v < 24)
        && number(at + 4..at + 6).is_some_and(|v| v < 60)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    Container,
    AudioStream(u32),
}
#[derive(Clone, Debug)]
pub(crate) struct FieldPolicy {
    pub scope: Scope,
    pub key: &'static str,
    pub aliases: &'static [&'static str],
    pub source_value: Option<String>,
    pub conflicting: bool,
    pub hint: String,
}

pub(crate) fn values(entries: &[MetadataEntry], keys: &[&str]) -> Vec<String> {
    let mut values = Vec::new();
    for entry in entries
        .iter()
        .filter(|entry| keys.iter().any(|key| entry.key.eq_ignore_ascii_case(key)))
    {
        if !values.contains(&entry.value) {
            values.push(entry.value.clone())
        }
    }
    values
}
fn combined_description(format: OutputFormat) -> bool {
    matches!(
        format,
        OutputFormat::Mov
            | OutputFormat::Avi
            | OutputFormat::Asf
            | OutputFormat::Wma
            | OutputFormat::Flac
            | OutputFormat::Ogg
            | OutputFormat::Opus
    )
}
pub(crate) fn combines_description(format: OutputFormat) -> bool {
    combined_description(format)
}

pub(crate) fn policy(
    info: &MediaInfo,
    operation: Operation,
    format: OutputFormat,
    field: MetadataField,
) -> Result<FieldPolicy, String> {
    if !field.applicable(operation) {
        return Err("This field is not part of the selected converter.".into());
    }
    if field == MetadataField::Location {
        return Err("Location editing requires a verified representation-specific reader and precision policy; existing metadata is retained where compatible.".into());
    }
    if matches!(format, OutputFormat::ThreeGp) {
        return Err("3GP text metadata needs independent atom readback before editing can be verified. Choose MP4, MOV or Matroska.".into());
    }
    if matches!(
        format,
        OutputFormat::MpegTs | OutputFormat::Amr | OutputFormat::Original
    ) {
        return Err("This representation has no implemented verified text-metadata editing route. Choose a compatible format.".into());
    }
    let (key, aliases): (&str, &[&str]) = match field {
        MetadataField::Title => ("title", &["title"]),
        MetadataField::Artist if original_format(info, operation) == Some(OutputFormat::Aiff) => {
            // AIFF AUTH is the native artist representation. ID3 may add an
            // artist tag, so both must agree or receive an explicit decision.
            ("artist", &["artist", "author"])
        }
        MetadataField::Artist => ("artist", &["artist"]),
        MetadataField::Album => ("album", &["album"]),
        MetadataField::Genre => ("genre", &["genre"]),
        MetadataField::RecordedDateTime => ("date", &["date"]),
        MetadataField::Description if combined_description(format) => {
            ("comment", &["comment", "description"])
        }
        MetadataField::Description => ("description", &["description"]),
        MetadataField::Location => unreachable!(),
    };
    let audio: Vec<_> = info
        .streams
        .iter()
        .filter(|s| s.kind == StreamKind::Audio)
        .collect();
    let scope = if matches!(format, OutputFormat::Ogg | OutputFormat::Opus) {
        if operation != Operation::AudioConverter || audio.len() != 1 {
            return Err("Ogg metadata editing requires exactly one selected audio track. Choose a format that keeps independent tracks.".into());
        }
        Scope::AudioStream(audio[0].index)
    } else {
        Scope::Container
    };
    let source_description_is_comment =
        original_format(info, operation).is_some_and(combined_description);
    let source_keys = if field == MetadataField::Description
        && key == "description"
        && source_description_is_comment
        && values(&info.metadata, &["description"]).is_empty()
    {
        &["comment"][..]
    } else {
        aliases
    };
    let mut source = values(&info.metadata, source_keys);
    if operation == Operation::AudioConverter && audio.len() == 1 {
        let stream = values(&audio[0].metadata, source_keys);
        if matches!(scope, Scope::AudioStream(_)) || source.is_empty() {
            source.extend(stream)
        }
    }
    source.sort();
    source.dedup();
    let conflicting = source.len() > 1;
    let mut hint = if field == MetadataField::RecordedDateTime {
        "Embedded date tag: YYYY-MM-DD or RFC3339. Other embedded creation times and filesystem timestamps are preserved.".into()
    } else if matches!(scope, Scope::AudioStream(_)) {
        "Stored on the sole output audio track. Set or Clear applies to this field in that track and the file-level metadata merged into it.".into()
    } else {
        "Stored in file-level metadata; independent track titles are preserved.".into()
    };
    if field == MetadataField::Description && combined_description(format) {
        hint += " This representation combines description and comment into one field; Set or Clear replaces both aliases.";
    }
    if field == MetadataField::Artist && aliases.contains(&"author") {
        hint += " The source AIFF author and ID3 artist tags represent the same artist; Set or Clear replaces both aliases.";
    }
    if conflicting {
        hint += " The source has different values in these combined aliases/scopes. Choose Set or Clear explicitly, or a representation that preserves them separately."
    }
    Ok(FieldPolicy {
        scope,
        key,
        aliases,
        source_value: (!conflicting).then(|| source.into_iter().next()).flatten(),
        conflicting,
        hint,
    })
}

pub(crate) fn options(info: &MediaInfo, config: &ConversionConfig) -> Vec<MetadataFieldOption> {
    let format = resolve_format(info, config).ok();
    FIELDS
        .into_iter()
        .map(|field| {
            let policy = format
                .ok_or_else(|| "Choose a compatible output format first.".to_string())
                .and_then(|format| policy(info, config.operation, format, field));
            let (source_value, hint, unavailable_reason) = match policy {
                Ok(policy) => (policy.source_value, policy.hint, None),
                Err(reason) => (
                    values(&info.metadata, &[field.key()]).into_iter().next(),
                    String::new(),
                    Some(reason),
                ),
            };
            MetadataFieldOption {
                field,
                label: field.label().into(),
                source_value,
                hint,
                available: unavailable_reason.is_none(),
                unavailable_reason,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn config(edits: Vec<MetadataEdit>) -> ConversionConfig {
        let mut config: ConversionConfig = serde_json::from_value(serde_json::json!({
            "operation":"AudioConverter", "format":"Mp3", "video_codec":"Copy",
            "audio_codec":"Copy", "video_size":"Original", "frame_rate":"Original",
            "quality":23, "file_name":"metadata"
        }))
        .unwrap();
        config.metadata_edits = edits;
        config
    }

    #[test]
    fn field_validation_rejects_ambiguous_or_unrepresentable_intent() {
        let title = |value: &str| MetadataEdit {
            field: MetadataField::Title,
            change: MetadataChange::Set {
                value: value.into(),
            },
        };
        for value in ["", "  ", "has\0null", "has\nnewline", &"é".repeat(257)] {
            assert!(validate_fields(&config(vec![title(value)])).is_err());
        }
        assert!(validate_fields(&config(vec![title("One"), title("Two")])).is_err());
        assert!(validate_fields(&config(vec![title("é")])).is_ok());
        let mut description = MetadataEdit {
            field: MetadataField::Description,
            change: MetadataChange::Set {
                value: "First line\nSecond line\tDetail".into(),
            },
        };
        assert!(validate_fields(&config(vec![description.clone()])).is_ok());
        description.change = MetadataChange::Clear;
        assert!(validate_fields(&config(vec![description])).is_ok());
    }

    #[test]
    fn date_validation_preserves_date_precision_without_inventing_a_zone() {
        for value in [
            "2024-02-29",
            "2024-02-29T12:34:56Z",
            "2024-02-29T12:34:56.123456+05:30",
        ] {
            assert!(valid_date(value), "{value}")
        }
        for value in [
            "2023-02-29",
            "2024-04-31",
            "0000-01-01",
            "2024-02-29T25:34:56Z",
            "2024-02-29T12:34:56",
            "now",
        ] {
            assert!(!valid_date(value), "{value}")
        }
    }
}
