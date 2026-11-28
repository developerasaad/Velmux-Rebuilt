//! Whole-source decoded sample statistics. This owns no media output or Jobs
//! record; fixed-bin compaction keeps memory independent of source duration.
use super::{input::Input, MediaInfo, StreamInfo, StreamKind};
use crate::{ffmpeg::sys, CancellationToken, EngineError};
use serde::Serialize;
use std::{ffi::CStr, ptr, sync::Arc};

const EOF: i32 = -541478725;
const AGAIN: i32 = -libc::EAGAIN;
const MAX_BINS: usize = 512;
const MAX_FRAME_SAMPLES: usize = 1024 * 1024;
const MAX_CHANNELS: usize = 64;

#[derive(Clone, Debug, Serialize, uniffi::Record)]
pub struct WaveformBin {
    pub start_us: u64,
    pub duration_us: u64,
    pub peak_amplitude: f64,
    pub rms_amplitude: f64,
}
#[derive(Clone, Debug, Serialize, uniffi::Record)]
pub struct AudioWaveform {
    pub source_id: String,
    pub stream_id: String,
    pub duration_us: u64,
    pub bins: Vec<WaveformBin>,
}
#[derive(Clone, Default)]
struct Statistics {
    frames: u64,
    energy: f64,
    peak: f64,
}
struct Accumulator {
    bins: Vec<Statistics>,
    width: u64,
    total: u64,
    rate: u32,
    channels: u32,
}
fn invalid(detail: impl Into<String>) -> EngineError {
    EngineError::InvalidMedia {
        detail: detail.into(),
    }
}
fn cancelled(token: &CancellationToken) -> Result<(), EngineError> {
    if token.is_cancelled() {
        Err(EngineError::Cancelled)
    } else {
        Ok(())
    }
}
impl Accumulator {
    fn new(rate: u32, channels: u32) -> Result<Self, EngineError> {
        if rate == 0 || rate > 768000 || channels == 0 || channels as usize > MAX_CHANNELS {
            return Err(invalid(
                "The source sampling or channel count cannot be analyzed safely.",
            ));
        }
        // Cached/coded duration is not a decoded sample count. Start with a
        // useful ten-millisecond resolution even if a header overstates hours;
        // pairwise compaction grows bins only when actual presentation requires it.
        let width = u64::from(rate.div_ceil(100)).max(1);
        Ok(Self {
            bins: Vec::with_capacity(MAX_BINS),
            width,
            total: 0,
            rate,
            channels,
        })
    }
    fn room(&mut self) -> Result<&mut Statistics, EngineError> {
        if self.total / self.width >= MAX_BINS as u64 {
            for index in 0..MAX_BINS / 2 {
                let left = &self.bins[index * 2];
                let right = &self.bins[index * 2 + 1];
                self.bins[index] = Statistics {
                    frames: left
                        .frames
                        .checked_add(right.frames)
                        .ok_or_else(|| invalid("The waveform sample count overflowed."))?,
                    energy: left.energy + right.energy,
                    peak: left.peak.max(right.peak),
                };
            }
            self.bins.truncate(MAX_BINS / 2);
            self.width = self
                .width
                .checked_mul(2)
                .ok_or_else(|| invalid("The waveform timeline exceeds supported bounds."))?;
        }
        let index = usize::try_from(self.total / self.width)
            .map_err(|_| invalid("The waveform bin index overflowed."))?;
        if index == self.bins.len() {
            self.bins.push(Statistics::default());
        }
        self.bins
            .get_mut(index)
            .ok_or_else(|| invalid("The waveform bin accounting is invalid."))
    }
    fn silence(&mut self, mut frames: u64) -> Result<(), EngineError> {
        while frames > 0 {
            self.room()?;
            let count = frames.min(self.width - self.total % self.width);
            self.room()?.frames += count;
            self.total = self
                .total
                .checked_add(count)
                .ok_or_else(|| invalid("The waveform sample count overflowed."))?;
            frames -= count;
        }
        Ok(())
    }
    fn sample_frame(&mut self, energy: f64, peak: f64) -> Result<(), EngineError> {
        if !energy.is_finite() || !peak.is_finite() || energy < 0.0 || peak < 0.0 {
            return Err(invalid("The decoded audio contains non-finite samples and cannot form a truthful waveform."));
        }
        let bin = self.room()?;
        bin.frames += 1;
        bin.energy += energy;
        bin.peak = bin.peak.max(peak);
        if !bin.energy.is_finite() {
            return Err(invalid(
                "The decoded audio energy exceeds finite waveform bounds.",
            ));
        }
        self.total = self
            .total
            .checked_add(1)
            .ok_or_else(|| invalid("The waveform sample count overflowed."))?;
        Ok(())
    }
    fn microseconds(&self, frames: u64) -> Result<u64, EngineError> {
        u64::try_from(u128::from(frames) * 1000000 / u128::from(self.rate))
            .map_err(|_| invalid("The waveform duration exceeds supported bounds."))
    }
    fn finish(self, source_id: String, stream_id: String) -> Result<AudioWaveform, EngineError> {
        if self.total == 0 {
            return Err(invalid("The selected audio stream has no decoded samples."));
        }
        let mut bins = Vec::with_capacity(self.bins.len());
        for (index, stats) in self.bins.iter().enumerate() {
            let start = (index as u64)
                .checked_mul(self.width)
                .ok_or_else(|| invalid("The waveform timeline overflowed."))?;
            let end = start
                .checked_add(stats.frames)
                .ok_or_else(|| invalid("The waveform timeline overflowed."))?;
            let rms = (stats.energy / stats.frames as f64 / f64::from(self.channels)).sqrt();
            if stats.frames == 0 || !rms.is_finite() || !stats.peak.is_finite() {
                return Err(invalid(
                    "The decoded waveform contains invalid sample statistics.",
                ));
            }
            bins.push(WaveformBin {
                start_us: self.microseconds(start)?,
                duration_us: self.microseconds(end)? - self.microseconds(start)?,
                peak_amplitude: stats.peak,
                rms_amplitude: rms,
            });
        }
        Ok(AudioWaveform {
            source_id,
            stream_id,
            duration_us: self.microseconds(self.total)?,
            bins,
        })
    }
}
struct Decoder(*mut sys::AVCodecContext);
impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { sys::avcodec_free_context(&mut self.0) }
    }
}
struct Frame(*mut sys::AVFrame);
impl Drop for Frame {
    fn drop(&mut self) {
        unsafe { sys::av_frame_free(&mut self.0) }
    }
}
struct Layout(sys::AVChannelLayout);
impl Drop for Layout {
    fn drop(&mut self) {
        unsafe {
            sys::av_channel_layout_uninit(&mut self.0);
        }
    }
}
struct Packet(*mut sys::AVPacket);
impl Drop for Packet {
    fn drop(&mut self) {
        unsafe { sys::av_packet_free(&mut self.0) }
    }
}
fn decoded(result: i32) -> Result<(), EngineError> {
    if result >= 0 {
        return Ok(());
    }
    let mut text = [0; 192];
    unsafe {
        sys::av_strerror(result, text.as_mut_ptr(), text.len());
    }
    Err(EngineError::Decoding {
        detail: format!(
            "Cannot decode the source waveform: {}",
            unsafe { CStr::from_ptr(text.as_ptr()) }.to_string_lossy()
        ),
    })
}

// All reads refer only to the current FFmpeg-owned frame and are copied into
// scalar statistics before the frame is unreferenced. No sample pointer escapes.
unsafe fn samples(
    frame: &Frame,
    expected_layout: &sys::AVChannelLayout,
    accumulator: &mut Accumulator,
    token: &CancellationToken,
) -> Result<(), EngineError> {
    let current = &*frame.0;
    let count = usize::try_from(current.nb_samples)
        .map_err(|_| invalid("The decoded audio frame has an invalid sample count."))?;
    let channels = usize::try_from(current.ch_layout.nb_channels)
        .map_err(|_| invalid("The decoded audio frame has an invalid channel count."))?;
    if count == 0
        || count
            .checked_mul(channels)
            .is_none_or(|total| total > MAX_FRAME_SAMPLES)
        || channels != accumulator.channels as usize
        || current.sample_rate != accumulator.rate as i32
        || sys::av_channel_layout_compare(&current.ch_layout, expected_layout) != 0
    {
        return Err(invalid("The audio sampling or layout changed during waveform analysis. Select a source with a stable declared representation."));
    }
    let format = current.format;
    let packed = sys::av_get_packed_sample_fmt(format);
    let width = usize::try_from(sys::av_get_bytes_per_sample(format))
        .map_err(|_| invalid("The decoded sample format is unsupported."))?;
    if width == 0 || current.extended_data.is_null() {
        return Err(invalid("The decoded audio has no accessible sample data."));
    }
    let planar = sys::av_sample_fmt_is_planar(format) != 0;
    let extent = count
        .checked_mul(if planar { 1 } else { channels })
        .and_then(|samples| samples.checked_mul(width))
        .ok_or_else(|| invalid("The decoded sample extent overflowed."))?;
    if current.linesize[0] < 0 || extent > current.linesize[0] as usize {
        return Err(invalid("The decoded sample buffer is incomplete."));
    }
    for channel in 0..if planar { channels } else { 1 } {
        if (*current.extended_data.add(channel)).is_null() {
            return Err(invalid("The decoded audio channel has no sample data."));
        }
    }
    for index in 0..count {
        if index % 4096 == 0 {
            cancelled(token)?;
        }
        let mut energy = 0.0;
        let mut peak: f64 = 0.0;
        for channel in 0..channels {
            let (plane, offset) = if planar {
                (channel, index)
            } else {
                (0, index * channels + channel)
            };
            let pointer = (*current.extended_data.add(plane)).add(offset * width);
            let value = match packed {
                sys::AV_SAMPLE_FMT_U8 => (f64::from(*pointer) - 128.0) / 128.0,
                sys::AV_SAMPLE_FMT_S16 => {
                    f64::from(ptr::read_unaligned(pointer.cast::<i16>())) / 32768.0
                }
                sys::AV_SAMPLE_FMT_S32 => {
                    f64::from(ptr::read_unaligned(pointer.cast::<i32>())) / 2147483648.0
                }
                sys::AV_SAMPLE_FMT_S64 => {
                    ptr::read_unaligned(pointer.cast::<i64>()) as f64 / 9223372036854775808.0
                }
                sys::AV_SAMPLE_FMT_FLT => f64::from(ptr::read_unaligned(pointer.cast::<f32>())),
                sys::AV_SAMPLE_FMT_DBL => ptr::read_unaligned(pointer.cast::<f64>()),
                _ => {
                    return Err(invalid(
                        "The decoded sample representation cannot be analyzed safely.",
                    ))
                }
            };
            if !value.is_finite() {
                return Err(invalid(
                    "The decoded audio contains non-finite samples; no waveform was fabricated.",
                ));
            }
            peak = peak.max(value.abs());
            energy += value * value;
        }
        accumulator.sample_frame(energy, peak)?;
    }
    Ok(())
}

pub(crate) fn analyze(
    input: Input,
    info: &MediaInfo,
    source_id: String,
    selected: &StreamInfo,
    token: Arc<CancellationToken>,
) -> Result<AudioWaveform, EngineError> {
    if selected.kind != StreamKind::Audio || !selected.decoder_available {
        return Err(invalid("Select a decodable audio stream for the waveform."));
    }
    let audio = selected
        .audio
        .as_ref()
        .ok_or_else(|| invalid("The selected audio stream has no inspected sampling facts."))?;
    let rate = audio
        .sample_rate
        .ok_or_else(|| invalid("Waveform preparation requires a known source sampling rate."))?;
    let channels = audio
        .channels
        .ok_or_else(|| invalid("Waveform preparation requires a known source channel count."))?;
    let mut accumulator = Accumulator::new(rate, channels)?;
    unsafe {
        let format = input.format();
        if format.is_null() || (*format).streams.is_null() || selected.index >= (*format).nb_streams
        {
            return Err(invalid("The selected source stream is no longer present."));
        }
        let stream = *(*format).streams.add(selected.index as usize);
        if stream.is_null()
            || (*stream).codecpar.is_null()
            || (*stream).index != selected.index as i32
            || (*(*stream).codecpar).codec_id as i32 != selected.codec_id
            || (*stream).time_base.num <= 0
            || (*stream).time_base.den <= 0
        {
            return Err(invalid(
                "The source stream identity or timing changed before waveform decoding.",
            ));
        }
        let codec = sys::avcodec_find_decoder((*(*stream).codecpar).codec_id);
        if codec.is_null() {
            return Err(invalid("The selected audio decoder is unavailable."));
        }
        let decoder = Decoder(sys::avcodec_alloc_context3(codec));
        let frame = Frame(sys::av_frame_alloc());
        let packet = Packet(sys::av_packet_alloc());
        if decoder.0.is_null() || frame.0.is_null() || packet.0.is_null() {
            return Err(EngineError::Internal {
                detail: "Unable to allocate waveform decoder resources.".into(),
            });
        }
        decoded(sys::avcodec_parameters_to_context(
            decoder.0,
            (*stream).codecpar,
        ))?;
        (*decoder.0).thread_count = 1;
        (*decoder.0).max_samples = MAX_FRAME_SAMPLES as i64;
        (*decoder.0).pkt_timebase = (*stream).time_base;
        decoded(sys::avcodec_open2(decoder.0, codec, ptr::null_mut()))?;
        if (*decoder.0).sample_rate != rate as i32
            || (*decoder.0).ch_layout.nb_channels != channels as i32
        {
            return Err(invalid(
                "The reopened audio representation differs from its inspection.",
            ));
        }
        let time_base = (*stream).time_base;
        let sample_base = sys::AVRational {
            num: 1,
            den: rate as i32,
        };
        let tolerance =
            ((i128::from(time_base.num) * i128::from(rate) + i128::from(time_base.den) - 1)
                / i128::from(time_base.den))
            .max(1);
        let tolerance = i64::try_from(tolerance)
            .map_err(|_| invalid("The source timestamp precision exceeds supported bounds."))?;
        let mut first_sample: Option<i64> = None;
        let mut first_layout: Option<Layout> = None;
        let mut eof = false;
        loop {
            input.check_cancelled()?;
            cancelled(&token)?;
            let result = sys::avcodec_receive_frame(decoder.0, frame.0);
            if result >= 0 {
                let pts = (*frame.0).best_effort_timestamp;
                if pts == i64::MIN {
                    return Err(invalid("Decoded audio presentation timestamps are unavailable for a truthful waveform."));
                }
                let position = sys::av_rescale_q(pts, time_base, sample_base);
                if position == i64::MIN {
                    return Err(invalid("The decoded waveform timestamp overflowed."));
                }
                let origin = *first_sample.get_or_insert(position);
                let relative = position
                    .checked_sub(origin)
                    .ok_or_else(|| invalid("The decoded waveform timeline overflowed."))?;
                let expected = i64::try_from(accumulator.total)
                    .map_err(|_| invalid("The decoded waveform timeline overflowed."))?;
                let gap = relative
                    .checked_sub(expected)
                    .ok_or_else(|| invalid("The decoded waveform timeline overflowed."))?;
                if gap < -tolerance {
                    return Err(invalid("The source has overlapping audio timestamps that cannot form an unambiguous waveform."));
                }
                if gap > tolerance {
                    accumulator.silence(gap as u64)?;
                }
                if first_layout.is_none() {
                    let mut owned = Layout(std::mem::zeroed());
                    decoded(sys::av_channel_layout_copy(
                        &mut owned.0,
                        &(*frame.0).ch_layout,
                    ))?;
                    first_layout = Some(owned);
                }
                samples(
                    &frame,
                    &first_layout.as_ref().unwrap().0,
                    &mut accumulator,
                    &token,
                )?;
                sys::av_frame_unref(frame.0);
                continue;
            }
            if result == EOF {
                break;
            }
            if result != AGAIN {
                decoded(result)?;
            }
            if eof {
                return Err(invalid(
                    "The source decoder did not drain its audio waveform.",
                ));
            }
            loop {
                input.check_cancelled()?;
                cancelled(&token)?;
                let read = sys::av_read_frame(format, packet.0);
                if read == EOF {
                    decoded(sys::avcodec_send_packet(decoder.0, ptr::null()))?;
                    eof = true;
                    break;
                }
                input.check_result(read, "Unable to read source samples for the waveform")?;
                if (*packet.0).stream_index == selected.index as i32 {
                    let sent = sys::avcodec_send_packet(decoder.0, packet.0);
                    sys::av_packet_unref(packet.0);
                    decoded(sent)?;
                    break;
                }
                sys::av_packet_unref(packet.0);
            }
        }
    }
    input.check_cancelled()?;
    cancelled(&token)?;
    if input.source_identity()? != info.source_identity {
        return Err(EngineError::SourceAccess {
            detail: "The original source changed during waveform preparation. Select it again."
                .into(),
        });
    }
    accumulator.finish(source_id, selected.id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compaction_preserves_all_channel_energy_timeline_and_partial_final_bin() {
        let mut samples = Accumulator::new(48000, 2).unwrap();
        for _ in 0..48000 {
            samples.sample_frame(0.5, 0.5).unwrap();
        }
        samples.silence(48000 * 3600).unwrap();
        samples.sample_frame(8.0, 2.0).unwrap();
        assert!(samples.bins.len() <= MAX_BINS);
        let energy: f64 = samples.bins.iter().map(|bin| bin.energy).sum();
        assert_eq!(energy, 24008.0);
        let output = samples.finish("source".into(), "stream".into()).unwrap();
        assert_eq!(output.bins.first().unwrap().start_us, 0);
        assert_eq!(
            output.bins.iter().map(|bin| bin.duration_us).sum::<u64>(),
            output.duration_us
        );
        assert_eq!(output.bins.last().unwrap().peak_amplitude, 2.0);
        assert!(output.bins.iter().any(|bin| bin.peak_amplitude == 0.0));
        for adjacent in output.bins.windows(2) {
            assert_eq!(
                adjacent[0].start_us + adjacent[0].duration_us,
                adjacent[1].start_us
            );
        }
    }
    #[test]
    fn silence_and_invalid_numbers_never_become_fabricated_signal() {
        let mut samples = Accumulator::new(48000, 6).unwrap();
        samples.silence(48000).unwrap();
        assert!(samples.sample_frame(f64::INFINITY, 0.0).is_err());
        assert!(samples.sample_frame(0.0, f64::NAN).is_err());
        let result = samples.finish("s".into(), "a".into()).unwrap();
        assert_eq!(result.duration_us, 1000000);
        assert!(result
            .bins
            .iter()
            .all(|bin| bin.peak_amplitude == 0.0 && bin.rms_amplitude == 0.0));
        assert!(Accumulator::new(0, 2).is_err());
        assert!(Accumulator::new(48000, 0).is_err());
    }
    #[test]
    fn actual_sample_span_keeps_useful_resolution_independently_of_header_duration() {
        let mut samples = Accumulator::new(48000, 2).unwrap();
        for _ in 0..96000 {
            samples.sample_frame(0.02, 0.1).unwrap();
        }
        let output = samples
            .finish(
                "source-with-overstated-or-unknown-header-duration".into(),
                "a".into(),
            )
            .unwrap();
        assert_eq!(output.duration_us, 2000000);
        assert_eq!(output.bins.len(), 200);
        assert!(output.bins.iter().all(|bin| bin.duration_us == 10000));
    }
}
