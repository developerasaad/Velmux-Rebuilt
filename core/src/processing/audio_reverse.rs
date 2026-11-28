//! Worker-owned, disk-backed reversal of opaque decoded sample tuples.
//! No encoded intermediate, floating conversion or media-length memory exists.
use crate::{ffmpeg::sys, CancellationToken, EngineError};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::{fs::OpenOptionsExt, io::AsRawFd},
    path::{Path, PathBuf},
    ptr,
};

pub(super) const BLOCK_BYTES: usize = 1024 * 1024;
fn invalid(detail: &str) -> EngineError {
    EngineError::InvalidMedia {
        detail: detail.into(),
    }
}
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
struct OwnedFrame(*mut sys::AVFrame);
impl Drop for OwnedFrame {
    fn drop(&mut self) {
        unsafe { sys::av_frame_free(&mut self.0) }
    }
}

pub(super) struct ReverseSpool {
    file: Option<File>,
    path: PathBuf,
    layout: sys::AVChannelLayout,
    format: i32,
    rate: i32,
    channels: usize,
    width: usize,
    samples: u64,
    storage_check_remaining: usize,
}
impl Drop for ReverseSpool {
    fn drop(&mut self) {
        // File and native frame owners terminate before their private bytes go.
        drop(self.file.take());
        unsafe { sys::av_channel_layout_uninit(&mut self.layout) }
        let _ = fs::remove_file(&self.path);
    }
}
impl ReverseSpool {
    pub(super) fn create(parent: &Path) -> Result<Self, EngineError> {
        let path = parent.join(format!("reverse-{}.pcm", uuid::Uuid::new_v4()));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(storage)?;
        Ok(Self {
            file: Some(file),
            path,
            layout: unsafe { std::mem::zeroed() },
            format: -1,
            rate: 0,
            channels: 0,
            width: 0,
            samples: 0,
            storage_check_remaining: 0,
        })
    }
    pub(super) unsafe fn push(
        &mut self,
        frame: *const sys::AVFrame,
        token: &CancellationToken,
    ) -> Result<(), EngineError> {
        canceled(token)?;
        if frame.is_null() {
            return Err(invalid("The reverse input frame is missing."));
        }
        let frame = &*frame;
        let count = usize::try_from(frame.nb_samples)
            .map_err(|_| invalid("Invalid reverse sample count."))?;
        let channels = usize::try_from(frame.ch_layout.nb_channels)
            .map_err(|_| invalid("Invalid reverse channel count."))?;
        let width = usize::try_from(sys::av_get_bytes_per_sample(frame.format))
            .map_err(|_| invalid("Unsupported reverse sample representation."))?;
        if count == 0
            || count > 1024 * 1024
            || !(1..=64).contains(&channels)
            || width == 0
            || width > 8
            || !(1..=768000).contains(&frame.sample_rate)
            || frame.extended_data.is_null()
            || sys::av_channel_layout_check(&frame.ch_layout) == 0
        {
            return Err(invalid("The decoded audio cannot be reversed safely."));
        }
        if self.format == -1 {
            if sys::av_channel_layout_copy(&mut self.layout, &frame.ch_layout) < 0 {
                return Err(storage(
                    "Unable to retain the reversed audio channel layout.",
                ));
            }
            self.format = frame.format;
            self.rate = frame.sample_rate;
            self.channels = channels;
            self.width = width;
        } else if self.format != frame.format
            || self.rate != frame.sample_rate
            || self.channels != channels
            || sys::av_channel_layout_compare(&self.layout, &frame.ch_layout) != 0
        {
            return Err(invalid("Audio sampling, precision or channel layout changes during reversal. No samples were discarded."));
        }
        let planar = sys::av_sample_fmt_is_planar(frame.format) != 0;
        let extent = count
            .checked_mul(if planar { 1 } else { channels })
            .and_then(|v| v.checked_mul(width))
            .ok_or_else(|| invalid("Reverse sample extent overflowed."))?;
        if frame.linesize[0] < 0 || extent > frame.linesize[0] as usize {
            return Err(invalid("The reverse input sample buffer is incomplete."));
        }
        for plane in 0..if planar { channels } else { 1 } {
            if (*frame.extended_data.add(plane)).is_null() {
                return Err(invalid("The reverse audio plane is missing."));
            }
        }
        let stride = channels * width;
        let block_samples = (BLOCK_BYTES / stride).max(1);
        let mut bytes = vec![0u8; count.min(block_samples) * stride];
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| storage("The reverse scratch file is closed."))?;
        for start in (0..count).step_by(block_samples) {
            canceled(token)?;
            let amount = (count - start).min(block_samples);
            let bytes = &mut bytes[..amount * stride];
            if planar {
                for sample in 0..amount {
                    for channel in 0..channels {
                        ptr::copy_nonoverlapping(
                            (*frame.extended_data.add(channel)).add((start + sample) * width),
                            bytes
                                .as_mut_ptr()
                                .add((sample * channels + channel) * width),
                            width,
                        );
                    }
                }
            } else {
                ptr::copy_nonoverlapping(
                    (*frame.extended_data).add(start * stride),
                    bytes.as_mut_ptr(),
                    bytes.len(),
                );
            }
            if self.storage_check_remaining < bytes.len() {
                let mut space = std::mem::MaybeUninit::<libc::statvfs>::uninit();
                if libc::fstatvfs(file.as_raw_fd(), space.as_mut_ptr()) != 0 {
                    return Err(storage(std::io::Error::last_os_error()));
                }
                let space = space.assume_init();
                let available =
                    u128::from(space.f_bavail).saturating_mul(u128::from(space.f_frsize));
                if available < 8 * 1024 * 1024 + BLOCK_BYTES as u128 {
                    return Err(storage("There is not enough private storage to reverse this audio. Free space and retry."));
                }
                self.storage_check_remaining = BLOCK_BYTES;
            }
            self.storage_check_remaining -= bytes.len();
            file.write_all(bytes).map_err(storage)?;
        }
        self.samples = self
            .samples
            .checked_add(count as u64)
            .filter(|v| {
                v.checked_mul(stride as u64)
                    .is_some_and(|bytes| bytes <= i64::MAX as u64)
            })
            .ok_or_else(|| invalid("Reversed audio exceeds the supported scratch-file size."))?;
        Ok(())
    }

    pub(super) unsafe fn replay(
        &mut self,
        token: &CancellationToken,
        mut consume: impl FnMut(*mut sys::AVFrame, u64) -> Result<(), EngineError>,
    ) -> Result<(), EngineError> {
        canceled(token)?;
        if self.samples == 0 || self.format < 0 {
            return Err(invalid("The source contains no samples to reverse."));
        }
        let stride = self.channels * self.width;
        let per_block = (BLOCK_BYTES / stride).max(1);
        let mut bytes = vec![0u8; per_block * stride];
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| storage("The reverse scratch file is closed."))?;
        file.flush().map_err(storage)?;
        if file.metadata().map_err(storage)?.len() != self.samples * stride as u64 {
            return Err(invalid("The private reverse sample file is incomplete."));
        }
        let planar = sys::av_sample_fmt_is_planar(self.format) != 0;
        let frame = OwnedFrame(sys::av_frame_alloc());
        if frame.0.is_null() {
            return Err(storage("Unable to allocate a reversed audio frame."));
        }
        let mut remaining = self.samples;
        let mut emitted = 0;
        while remaining > 0 {
            canceled(token)?;
            let count = remaining.min(per_block as u64) as usize;
            let start = remaining - count as u64;
            let bytes = &mut bytes[..count * stride];
            file.seek(SeekFrom::Start(start * stride as u64))
                .map_err(storage)?;
            file.read_exact(bytes).map_err(storage)?;
            (*frame.0).format = self.format;
            (*frame.0).sample_rate = self.rate;
            (*frame.0).nb_samples = count as i32;
            if sys::av_channel_layout_copy(&mut (*frame.0).ch_layout, &self.layout) < 0
                || sys::av_frame_get_buffer(frame.0, 0) < 0
            {
                return Err(storage(
                    "Unable to allocate the reversed audio sample buffer.",
                ));
            }
            for output_sample in 0..count {
                if output_sample % 4096 == 0 {
                    canceled(token)?;
                }
                let input_sample = count - 1 - output_sample;
                for channel in 0..self.channels {
                    let destination = if planar {
                        (*(*frame.0).extended_data.add(channel)).add(output_sample * self.width)
                    } else {
                        (*(*frame.0).extended_data)
                            .add((output_sample * self.channels + channel) * self.width)
                    };
                    ptr::copy_nonoverlapping(
                        bytes
                            .as_ptr()
                            .add((input_sample * self.channels + channel) * self.width),
                        destination,
                        self.width,
                    );
                }
            }
            consume(frame.0, emitted)?;
            sys::av_frame_unref(frame.0);
            emitted += count as u64;
            remaining = start;
        }
        canceled(token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    struct Directory(PathBuf);
    impl Directory {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("velmux-reverse-test-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    unsafe fn frame(format: i32, count: i32) -> OwnedFrame {
        let frame = OwnedFrame(sys::av_frame_alloc());
        assert!(!frame.0.is_null());
        (*frame.0).format = format;
        (*frame.0).sample_rate = 48000;
        (*frame.0).nb_samples = count;
        sys::av_channel_layout_default(&mut (*frame.0).ch_layout, 2);
        assert_eq!(sys::av_frame_get_buffer(frame.0, 0), 0);
        assert_eq!(
            sys::av_samples_set_silence((*frame.0).extended_data, 0, count, 2, format),
            0
        );
        frame
    }
    unsafe fn pointer(frame: *mut sys::AVFrame, sample: usize, channel: usize) -> *mut u64 {
        if sys::av_sample_fmt_is_planar((*frame).format) != 0 {
            (*(*frame).extended_data.add(channel))
                .add(sample * 8)
                .cast()
        } else {
            (*(*frame).extended_data)
                .add((sample * 2 + channel) * 8)
                .cast()
        }
    }
    #[test]
    fn reversed_blocks_preserve_opaque_64_bit_samples_and_channel_order() {
        let directory = Directory::new();
        let token = CancellationToken::new();
        let count = 65539usize; // Cross the 1 MiB boundary without a whole-file index.
        for format in [
            sys::AV_SAMPLE_FMT_S64,
            sys::AV_SAMPLE_FMT_S64P,
            sys::AV_SAMPLE_FMT_DBL,
            sys::AV_SAMPLE_FMT_DBLP,
        ] {
            unsafe {
                let input = frame(format, count as i32);
                for sample in 0..count {
                    for channel in 0..2 {
                        // Values beyond double's exact-integer range and distinct
                        // low bits make an accidental floating conversion visible.
                        ptr::write_unaligned(
                            pointer(input.0, sample, channel),
                            0x3ff0000000000001u64 + (sample * 7 + channel * 3) as u64,
                        );
                    }
                }
                let mut spool = ReverseSpool::create(&directory.0).unwrap();
                assert_eq!(
                    fs::metadata(&spool.path).unwrap().permissions().mode() & 0o777,
                    0o600
                );
                spool.push(input.0, &token).unwrap();
                let mut total = 0;
                spool
                    .replay(&token, |output, emitted| {
                        let amount = (*output).nb_samples as usize;
                        assert!(amount * 16 <= BLOCK_BYTES);
                        assert_eq!(emitted, total);
                        for sample in 0..amount {
                            for channel in 0..2 {
                                let original = count - 1 - (emitted as usize + sample);
                                assert_eq!(
                                    ptr::read_unaligned(pointer(output, sample, channel)),
                                    0x3ff0000000000001u64 + (original * 7 + channel * 3) as u64
                                );
                            }
                        }
                        total += amount as u64;
                        Ok(())
                    })
                    .unwrap();
                assert_eq!(total, count as u64);
                drop(spool);
                assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 0);
            }
        }
    }
    #[test]
    fn cancellation_representation_errors_and_consumer_failures_leave_no_scratch() {
        let directory = Directory::new();
        unsafe {
            let input = frame(sys::AV_SAMPLE_FMT_S64P, 4);
            let token = CancellationToken::new();
            {
                let mut spool = ReverseSpool::create(&directory.0).unwrap();
                token.cancel();
                assert!(matches!(
                    spool.push(input.0, &token),
                    Err(EngineError::Cancelled)
                ));
            }
            let token = CancellationToken::new();
            {
                let mut spool = ReverseSpool::create(&directory.0).unwrap();
                spool.push(input.0, &token).unwrap();
                (*input.0).sample_rate = 44100;
                assert!(spool.push(input.0, &token).is_err());
                (*input.0).sample_rate = 48000;
                assert!(matches!(
                    spool.replay(&token, |_, _| Err(EngineError::Cancelled)),
                    Err(EngineError::Cancelled)
                ));
            }
            assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 0);
        }
    }
}
