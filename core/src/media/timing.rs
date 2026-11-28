//! Measured presentation extents for explicit track composition. No container
//! duration is substituted for a missing track endpoint.
use super::{input::Input, MediaInfo, StreamKind};
use crate::{ffmpeg::sys, CancellationToken, EngineError};
use std::{ffi::CStr, ptr, sync::Arc};
const EOF: i32 = -541478725;
const AGAIN: i32 = -libc::EAGAIN;
#[derive(Clone, Debug, Default)]
pub(crate) struct Span {
    pub first_us: Option<i64>,
    pub end_us: Option<i64>,
    last_us: Option<i64>,
    last_complete: bool,
    missing_pts: bool,
    pub packets: u64,
    pub payload_bytes: u64,
    pub header_bytes: u64,
}
impl Span {
    fn observe(&mut self, start: i64, end: Option<i64>) -> Result<(), EngineError> {
        self.first_us = Some(self.first_us.map_or(start, |old| old.min(start)));
        self.end_us = match (self.end_us, end) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        if self.last_us.is_none_or(|last| start > last) {
            self.last_us = Some(start);
            self.last_complete = end.is_some();
        } else if self.last_us == Some(start) && end.is_some() {
            self.last_complete = true;
        }
        self.packets = self
            .packets
            .checked_add(1)
            .ok_or_else(|| invalid("The measured packet count overflowed."))?;
        Ok(())
    }
    pub(crate) fn complete(&self) -> bool {
        self.last_complete
            && !self.missing_pts
            && self
                .first_us
                .zip(self.end_us)
                .is_some_and(|(first, end)| end > first)
    }
    pub(crate) fn duration_us(&self) -> Option<u64> {
        self.first_us
            .zip(self.end_us)
            .and_then(|(start, end)| end.checked_sub(start))
            .filter(|duration| *duration > 0)
            .map(|duration| duration as u64)
    }
}
#[derive(Clone, Debug)]
pub(crate) struct Report {
    pub spans: Vec<Span>,
}
fn invalid(detail: impl Into<String>) -> EngineError {
    EngineError::InvalidMedia {
        detail: detail.into(),
    }
}
fn check(code: i32) -> Result<(), EngineError> {
    if code >= 0 {
        return Ok(());
    }
    let mut error = [0; 192];
    unsafe {
        sys::av_strerror(code, error.as_mut_ptr(), error.len());
    }
    Err(EngineError::Decoding {
        detail: format!(
            "Cannot measure retained media timing: {}",
            unsafe { CStr::from_ptr(error.as_ptr()) }.to_string_lossy()
        ),
    })
}
fn canceled(token: &CancellationToken) -> Result<(), EngineError> {
    if token.is_cancelled() {
        Err(EngineError::Cancelled)
    } else {
        Ok(())
    }
}
pub(crate) fn timed(info: &MediaInfo, index: usize) -> bool {
    info.streams.get(index).is_some_and(|stream| {
        matches!(
            stream.kind,
            StreamKind::Audio | StreamKind::Video | StreamKind::Subtitle
        ) && !stream
            .video
            .as_ref()
            .is_some_and(|video| video.attached_picture)
    })
}
impl Report {
    pub(crate) fn new(count: usize) -> Self {
        Self {
            spans: vec![Span::default(); count],
        }
    }
    pub(crate) unsafe fn headers(
        &mut self,
        format: *const sys::AVFormatContext,
        info: &MediaInfo,
    ) -> Result<(), EngineError> {
        if format.is_null()
            || (*format).streams.is_null()
            || (*format).nb_streams as usize != info.streams.len()
            || self.spans.len() != info.streams.len()
        {
            return Err(invalid(
                "The source composition changed before measured timing.",
            ));
        }
        for (index, expected) in info.streams.iter().enumerate() {
            let stream = *(*format).streams.add(index);
            if stream.is_null()
                || (*stream).codecpar.is_null()
                || (*stream).index != index as i32
                || expected.index as usize != index
                || (*(*stream).codecpar).codec_id as i32 != expected.codec_id
            {
                return Err(EngineError::SourceAccess {
                    detail:
                        "The opened retained stream no longer matches its immutable inspection."
                            .into(),
                });
            }
            self.spans[index].header_bytes = u64::try_from((*(*stream).codecpar).extradata_size)
                .map_err(|_| invalid("A retained stream has an invalid codec header extent."))?;
        }
        Ok(())
    }
    pub(crate) unsafe fn packet(
        &mut self,
        packet: *const sys::AVPacket,
        stream: *const sys::AVStream,
    ) -> Result<(), EngineError> {
        let index = usize::try_from((*packet).stream_index)
            .map_err(|_| invalid("A timing packet has an invalid stream index."))?;
        let span = self
            .spans
            .get_mut(index)
            .ok_or_else(|| invalid("A timing packet refers to an unknown source stream."))?;
        span.payload_bytes = span
            .payload_bytes
            .checked_add(
                u64::try_from((*packet).size)
                    .map_err(|_| invalid("A retained packet has an invalid payload size."))?,
            )
            .ok_or_else(|| invalid("The retained payload size overflowed."))?;
        let kind = (*(*stream).codecpar).codec_type;
        if !matches!(
            kind,
            sys::AVMEDIA_TYPE_AUDIO | sys::AVMEDIA_TYPE_VIDEO | sys::AVMEDIA_TYPE_SUBTITLE
        ) || (*stream).disposition & sys::AV_DISPOSITION_ATTACHED_PIC as i32 != 0
        {
            return Ok(());
        }
        if (*packet).pts == i64::MIN {
            span.missing_pts = true;
            return Ok(());
        }
        let base = (*stream).time_base;
        if base.num <= 0 || base.den <= 0 {
            return Err(invalid("A retained stream has an invalid timestamp scale."));
        }
        let micros = sys::AVRational {
            num: 1,
            den: 1000000,
        };
        let mut start = sys::av_rescale_q((*packet).pts, base, micros);
        if start == i64::MIN {
            return Err(invalid("The retained stream timeline overflowed."));
        }
        let duration = if (*packet).duration > 0 {
            Some(((*packet).duration, base))
        } else if (*(*stream).codecpar).codec_type == sys::AVMEDIA_TYPE_AUDIO
            && (*(*stream).codecpar).sample_rate > 0
        {
            let samples = sys::av_get_audio_frame_duration2((*stream).codecpar, (*packet).size);
            (samples > 0).then_some((
                i64::from(samples),
                sys::AVRational {
                    num: 1,
                    den: (*(*stream).codecpar).sample_rate,
                },
            ))
        } else {
            None
        };
        let mut end = duration
            .map(|(duration, scale)| {
                let duration = sys::av_rescale_q(duration, scale, micros);
                start
                    .checked_add(duration)
                    .filter(|end| *end > start)
                    .ok_or_else(|| invalid("The retained stream endpoint overflowed."))
            })
            .transpose()?;
        let parameters = &*(*stream).codecpar;
        if parameters.codec_type == sys::AVMEDIA_TYPE_AUDIO && parameters.sample_rate > 0 {
            let mut size = 0usize;
            let side =
                sys::av_packet_get_side_data(packet, sys::AV_PKT_DATA_SKIP_SAMPLES, &mut size);
            if !side.is_null() {
                if size < 10 {
                    return Err(invalid(
                        "The retained audio padding declaration is incomplete.",
                    ));
                }
                let bytes = std::slice::from_raw_parts(side, 10);
                let skipped = u32::from_le_bytes(bytes[..4].try_into().unwrap());
                let discarded = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
                let sample_base = sys::AVRational {
                    num: 1,
                    den: parameters.sample_rate,
                };
                start = start
                    .checked_add(sys::av_rescale_q(i64::from(skipped), sample_base, micros))
                    .ok_or_else(|| invalid("The audio padding timeline overflowed."))?;
                end = end
                    .map(|end| {
                        end.checked_sub(sys::av_rescale_q(
                            i64::from(discarded),
                            sample_base,
                            micros,
                        ))
                        .ok_or_else(|| invalid("The audio padding timeline overflowed."))
                    })
                    .transpose()?;
                if end.is_some_and(|end| end <= start) {
                    return Ok(());
                }
            }
        }
        span.observe(start, end)
    }
    pub(crate) fn required(&self, info: &MediaInfo, indices: &[u32]) -> Result<(), EngineError> {
        for index in indices {
            if timed(info, *index as usize)
                && !self.spans.get(*index as usize).is_some_and(Span::complete)
            {
                return Err(invalid("A retained track has no verifiable final presentation endpoint. Its container duration was not substituted; choose a source with explicit packet or decoded frame timing."));
            }
        }
        Ok(())
    }
    pub(crate) fn extent(
        &self,
        info: &MediaInfo,
        indices: &[u32],
    ) -> Result<(i64, i64), EngineError> {
        self.required(info, indices)?;
        let first = indices
            .iter()
            .filter(|index| timed(info, **index as usize))
            .filter_map(|index| self.spans[*index as usize].first_us)
            .min()
            .ok_or_else(|| invalid("The retained composition has no timed media."))?;
        let end = indices
            .iter()
            .filter(|index| timed(info, **index as usize))
            .filter_map(|index| self.spans[*index as usize].end_us)
            .max()
            .ok_or_else(|| invalid("The retained composition has no final endpoint."))?;
        Ok((first, end))
    }
}
struct Packet(*mut sys::AVPacket);
impl Drop for Packet {
    fn drop(&mut self) {
        unsafe { sys::av_packet_free(&mut self.0) }
    }
}
struct Frame(*mut sys::AVFrame);
impl Drop for Frame {
    fn drop(&mut self) {
        unsafe { sys::av_frame_free(&mut self.0) }
    }
}
struct Decoder(*mut sys::AVCodecContext);
impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { sys::avcodec_free_context(&mut self.0) }
    }
}

pub(crate) fn scan(
    input: Input,
    info: &MediaInfo,
    indices: &[u32],
    token: Arc<CancellationToken>,
    mut progress: impl FnMut(i64) -> Result<(), EngineError>,
) -> Result<Report, EngineError> {
    let mut report = Report::new(info.streams.len());
    let packet = Packet(unsafe { sys::av_packet_alloc() });
    if packet.0.is_null() {
        return Err(invalid("Unable to allocate timing packet resources."));
    }
    unsafe {
        let format = input.format();
        report.headers(format, info)?;
        loop {
            input.check_cancelled()?;
            canceled(&token)?;
            let code = sys::av_read_frame(format, packet.0);
            if code == EOF {
                break;
            }
            input.check_result(code, "Unable to read retained track timing")?;
            let index = (*packet.0).stream_index;
            if index < 0 || index as usize >= info.streams.len() {
                return Err(invalid("A timing packet has an unknown stream index."));
            }
            if indices.contains(&(index as u32)) {
                let stream = *(*format).streams.add(index as usize);
                report.packet(packet.0, stream)?;
                if let Some(end) = report.spans[index as usize].end_us {
                    progress(end)?;
                }
            }
            sys::av_packet_unref(packet.0);
        }
    }
    input.check_cancelled()?;
    if input.source_identity()? != info.source_identity {
        return Err(EngineError::SourceAccess {
            detail: "The source changed during retained-track timing analysis.".into(),
        });
    }
    Ok(report)
}

/// Only unresolved streams are decoded, in one additional owned source read.
/// Actual decoded frame/sample duration resolves missing packet ends; there is
/// no frame-rate guess, lossy intermediate, seek loop or media-length buffer.
pub(crate) fn decode_missing(
    input: Input,
    info: &MediaInfo,
    indices: &[u32],
    report: &mut Report,
    token: Arc<CancellationToken>,
) -> Result<(), EngineError> {
    unsafe {
        let format = input.format();
        if report.spans.len() != info.streams.len() {
            return Err(invalid("The measured source stream map is incomplete."));
        }
        report.headers(format, info)?;
        let mut decoders = Vec::with_capacity(info.streams.len());
        let mut decoded = Report::new(info.streams.len());
        for (index, stream) in info.streams.iter().enumerate() {
            if !indices.contains(&(index as u32))
                || !timed(info, index)
                || report.spans[index].complete()
            {
                decoders.push(None);
                continue;
            }
            if stream.kind == StreamKind::Subtitle {
                return Err(invalid("A retained subtitle has no verifiable event end; choose a source with explicit subtitle timing."));
            }
            let src = *(*format).streams.add(index);
            let codec = sys::avcodec_find_decoder((*(*src).codecpar).codec_id);
            if codec.is_null() {
                return Err(invalid(
                    "A retained track needs decoded timing, but its decoder is unavailable.",
                ));
            }
            let decoder = Decoder(sys::avcodec_alloc_context3(codec));
            if decoder.0.is_null() {
                return Err(invalid("Unable to allocate timing decoder resources."));
            }
            check(sys::avcodec_parameters_to_context(
                decoder.0,
                (*src).codecpar,
            ))?;
            (*decoder.0).thread_count = 1;
            (*decoder.0).max_samples = 1024 * 1024;
            (*decoder.0).max_pixels = 64 * 1024 * 1024;
            (*decoder.0).pkt_timebase = (*src).time_base;
            check(sys::avcodec_open2(decoder.0, codec, ptr::null_mut()))?;
            decoders.push(Some(decoder));
        }
        let frame = Frame(sys::av_frame_alloc());
        let packet = Packet(sys::av_packet_alloc());
        if frame.0.is_null() || packet.0.is_null() {
            return Err(invalid("Unable to allocate decoded timing resources."));
        }
        let mut eof = false;
        loop {
            input.check_cancelled()?;
            canceled(&token)?;
            let code = if eof {
                EOF
            } else {
                sys::av_read_frame(format, packet.0)
            };
            if code != EOF {
                input.check_result(code, "Unable to decode missing retained-track timing")?;
            }
            if code == EOF {
                if eof {
                    break;
                }
                eof = true;
            }
            let selected = if eof {
                None
            } else {
                Some(
                    usize::try_from((*packet.0).stream_index)
                        .map_err(|_| invalid("Invalid decoded timing stream index."))?,
                )
            };
            if selected.is_some_and(|index| index >= decoders.len()) {
                return Err(invalid("Unknown decoded timing stream index."));
            }
            for (index, decoder) in decoders.iter().enumerate() {
                let Some(decoder) = decoder else {
                    continue;
                };
                if selected.is_some_and(|selected| selected != index) {
                    continue;
                }
                check(sys::avcodec_send_packet(
                    decoder.0,
                    if eof { ptr::null() } else { packet.0 },
                ))?;
                loop {
                    input.check_cancelled()?;
                    let received = sys::avcodec_receive_frame(decoder.0, frame.0);
                    if received == AGAIN || received == EOF {
                        break;
                    }
                    check(received)?;
                    let base = (**(*format).streams.add(index)).time_base;
                    let pts = (*frame.0).best_effort_timestamp;
                    if pts == i64::MIN {
                        return Err(invalid("Decoded retained media lacks presentation timing."));
                    }
                    let start = sys::av_rescale_q(
                        pts,
                        base,
                        sys::AVRational {
                            num: 1,
                            den: 1000000,
                        },
                    );
                    let duration = if (*decoder.0).codec_type == sys::AVMEDIA_TYPE_AUDIO
                        && (*frame.0).sample_rate > 0
                    {
                        sys::av_rescale_q(
                            i64::from((*frame.0).nb_samples),
                            sys::AVRational {
                                num: 1,
                                den: (*frame.0).sample_rate,
                            },
                            sys::AVRational {
                                num: 1,
                                den: 1000000,
                            },
                        )
                    } else {
                        sys::av_rescale_q(
                            (*frame.0).duration,
                            base,
                            sys::AVRational {
                                num: 1,
                                den: 1000000,
                            },
                        )
                    };
                    decoded.spans[index].observe(
                        start,
                        (duration > 0)
                            .then(|| start.checked_add(duration))
                            .flatten(),
                    )?;
                    sys::av_frame_unref(frame.0);
                }
            }
            sys::av_packet_unref(packet.0);
        }
        for (index, decoder) in decoders.iter().enumerate() {
            if decoder.is_some() {
                let bytes = report.spans[index].payload_bytes;
                let header = report.spans[index].header_bytes;
                report.spans[index] = decoded.spans[index].clone();
                report.spans[index].payload_bytes = bytes;
                report.spans[index].header_bytes = header;
            }
        }
    }
    input.check_cancelled()?;
    if input.source_identity()? != info.source_identity {
        return Err(EngineError::SourceAccess {
            detail: "The source changed while decoding retained-track timing.".into(),
        });
    }
    report.required(info, indices)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pcm_packet_sampling_resolves_missing_duration_without_a_container_guess() {
        unsafe {
            let mut parameters: sys::AVCodecParameters = std::mem::zeroed();
            parameters.codec_type = sys::AVMEDIA_TYPE_AUDIO;
            parameters.codec_id = sys::AV_CODEC_ID_PCM_S16LE;
            parameters.sample_rate = 48000;
            parameters.ch_layout.nb_channels = 1;
            let mut stream: sys::AVStream = std::mem::zeroed();
            stream.codecpar = &mut parameters;
            stream.time_base = sys::AVRational { num: 1, den: 48000 };
            let mut packet: sys::AVPacket = std::mem::zeroed();
            packet.stream_index = 0;
            packet.pts = 0;
            packet.size = 4;
            packet.duration = 0;
            let mut report = Report::new(1);
            report.packet(&packet, &stream).unwrap();
            assert!(report.spans[0].complete());
            assert_eq!(report.spans[0].duration_us(), Some(42));
            assert_eq!(report.spans[0].payload_bytes, 4);
        }
    }
    #[test]
    fn unresolved_last_packet_and_timestamp_are_not_inferred_from_prior_duration() {
        let mut span = Span::default();
        span.observe(0, Some(1000000)).unwrap();
        span.observe(1000000, None).unwrap();
        assert!(!span.complete());
        span.observe(1000000, Some(2000000)).unwrap();
        assert!(span.complete());
        span.missing_pts = true;
        assert!(!span.complete());
    }
    #[test]
    fn missing_packet_ends_are_resolved_by_actual_bounded_frame_decoding() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("build/media-fixtures/audio-tracks.mkv");
        let token = CancellationToken::new();
        let info = super::super::inspect_file(&path, token.clone()).unwrap();
        let indices: Vec<_> = info.streams.iter().map(|stream| stream.index).collect();
        let mut report = Report::new(info.streams.len());
        decode_missing(
            Input::open_file(&path, token.clone()).unwrap(),
            &info,
            &indices,
            &mut report,
            token,
        )
        .unwrap();
        report.required(&info, &indices).unwrap();
        assert!(report.spans[0].duration_us().unwrap().abs_diff(2002000) < 3000);
        assert!(report.spans[1].duration_us().unwrap().abs_diff(750000) < 1000);
        assert!(report.spans[2].duration_us().unwrap().abs_diff(6000000) < 1000);
    }
}
