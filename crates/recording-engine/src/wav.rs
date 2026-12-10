// SPDX-License-Identifier: GPL-3.0-or-later
//! Crash-recoverable RIFF/WAVE & EBU Tech 3306 RF64 writer (32-bit IEEE Float & 24-bit PCM)
//! with Broadcast Wave (`bext`) metadata chunk, automatic >4 GiB RF64 upgrade, reusable scratch
//! buffer, `Drop` header-sync safety, and periodic flushing.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WavSampleFormat {
    Float32,
    Pcm24,
}

/// Streaming WAV writer that reserves a 28-byte `JUNK` placeholder right after `RIFF/WAVE`
/// so multi-hour DJ recordings exceeding 4 GiB seamlessly upgrade in-place to RF64 (`ds64`),
/// while periodically updating header sizes so recordings survive unexpected crashes.
pub struct CrashSafeWavWriter {
    file: File,
    sample_rate: u32,
    channels: u16,
    format: WavSampleFormat,
    data_chunk_size_offset: u64,
    data_bytes_written: u64,
    frames_written: u64,
    rf64_threshold_bytes: u64,
    is_rf64: bool,
    finalized: bool,
    byte_scratch: Vec<u8>,
}

impl CrashSafeWavWriter {
    pub fn create(
        path: &Path,
        sample_rate: u32,
        channels: u16,
        format: WavSampleFormat,
        description: &str,
        origination_date: &str, // YYYY-MM-DD
        origination_time: &str, // HH:MM:SS
    ) -> io::Result<Self> {
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(path)?;

        // Bytes 0..12: RIFF header (upgraded to "RF64" + 0xFFFFFFFF if > 4 GiB)
        file.write_all(b"RIFF")?;
        file.write_all(&0u32.to_le_bytes())?;
        file.write_all(b"WAVE")?;

        // Bytes 12..48: 28-byte JUNK placeholder (upgraded in-place to EBU RF64 `ds64` chunk > 4 GiB)
        file.write_all(b"JUNK")?;
        file.write_all(&28u32.to_le_bytes())?;
        file.write_all(&[0u8; 28])?;

        // Broadcast Wave Extension (`bext`) chunk — fixed 602 bytes payload (EBU Tech 3285)
        let mut bext = vec![0u8; 602];
        copy_ascii_padded(&mut bext[0..256], description);
        copy_ascii_padded(&mut bext[256..288], "B2B Connect");
        copy_ascii_padded(&mut bext[288..320], "B2B-CONNECT-REC-V1");
        copy_ascii_padded(&mut bext[320..330], origination_date);
        copy_ascii_padded(&mut bext[330..338], origination_time);
        bext[346..348].copy_from_slice(&1u16.to_le_bytes()); // BWF version 1
        file.write_all(b"bext")?;
        file.write_all(&(bext.len() as u32).to_le_bytes())?;
        file.write_all(&bext)?;

        // `fmt ` chunk
        let (fmt_tag, bits_per_sample): (u16, u16) = match format {
            WavSampleFormat::Float32 => (3, 32), // WAVE_FORMAT_IEEE_FLOAT
            WavSampleFormat::Pcm24 => (1, 24),   // WAVE_FORMAT_PCM
        };
        let block_align = channels * (bits_per_sample / 8);
        let byte_rate = sample_rate * (block_align as u32);
        file.write_all(b"fmt ")?;
        file.write_all(&16u32.to_le_bytes())?;
        file.write_all(&fmt_tag.to_le_bytes())?;
        file.write_all(&channels.to_le_bytes())?;
        file.write_all(&sample_rate.to_le_bytes())?;
        file.write_all(&byte_rate.to_le_bytes())?;
        file.write_all(&block_align.to_le_bytes())?;
        file.write_all(&bits_per_sample.to_le_bytes())?;

        // `data` chunk header
        file.write_all(b"data")?;
        let data_chunk_size_offset = file.stream_position()?;
        file.write_all(&0u32.to_le_bytes())?;

        let mut writer = Self {
            file,
            sample_rate,
            channels,
            format,
            data_chunk_size_offset,
            data_bytes_written: 0,
            frames_written: 0,
            rf64_threshold_bytes: u32::MAX as u64,
            is_rf64: false,
            finalized: false,
            byte_scratch: Vec::with_capacity(32_768),
        };
        writer.sync_headers()?;
        Ok(writer)
    }

    /// Override the RF64 upgrade byte threshold (used in automated QA tests without writing 4 GiB).
    #[doc(hidden)]
    pub fn set_rf64_threshold_for_test(&mut self, bytes: u64) {
        self.rf64_threshold_bytes = bytes;
    }

    pub fn is_rf64(&self) -> bool {
        self.is_rf64
    }

    pub fn write_interleaved_f32(&mut self, samples: &[f32]) -> io::Result<()> {
        let ch = self.channels as usize;
        let frames = samples.len() / ch;
        if frames == 0 {
            return Ok(());
        }
        let used = &samples[..frames * ch];
        self.byte_scratch.clear();
        match self.format {
            WavSampleFormat::Float32 => {
                self.byte_scratch.reserve(used.len() * 4);
                for &s in used {
                    let clean = if s.is_finite() { s } else { 0.0 };
                    self.byte_scratch.extend_from_slice(&clean.to_le_bytes());
                }
            }
            WavSampleFormat::Pcm24 => {
                self.byte_scratch.reserve(used.len() * 3);
                for &s in used {
                    let clean = if s.is_finite() {
                        s.clamp(-1.0, 1.0)
                    } else {
                        0.0
                    };
                    let scaled = (clean * 8_388_607.0).round() as i32;
                    let b = scaled.to_le_bytes();
                    self.byte_scratch.extend_from_slice(&b[..3]);
                }
            }
        }
        self.file.write_all(&self.byte_scratch)?;
        self.data_bytes_written = self
            .data_bytes_written
            .saturating_add(self.byte_scratch.len() as u64);
        self.frames_written = self.frames_written.saturating_add(frames as u64);
        Ok(())
    }

    /// Seek back and update RIFF (or RF64 `ds64`) + `data` chunk sizes in place, flushing to disk.
    /// Guarantees recoverability up to the most recent sync if the process crashes unexpectedly.
    pub fn sync_headers(&mut self) -> io::Result<()> {
        let end_pos = self.file.stream_position()?;
        let riff_size_64 = end_pos.saturating_sub(8);
        let need_rf64 = self.is_rf64
            || riff_size_64 > self.rf64_threshold_bytes
            || self.data_bytes_written > self.rf64_threshold_bytes;

        if need_rf64 {
            self.is_rf64 = true;
            // Upgrade RIFF -> RF64 and JUNK -> ds64 in place (EBU Tech 3306)
            self.file.seek(SeekFrom::Start(0))?;
            self.file.write_all(b"RF64")?;
            self.file.write_all(&u32::MAX.to_le_bytes())?;
            self.file.write_all(b"WAVE")?;
            self.file.write_all(b"ds64")?;
            self.file.write_all(&28u32.to_le_bytes())?;
            self.file.write_all(&riff_size_64.to_le_bytes())?;
            self.file.write_all(&self.data_bytes_written.to_le_bytes())?;
            self.file.write_all(&self.frames_written.to_le_bytes())?;
            self.file.write_all(&0u32.to_le_bytes())?; // tableLength = 0

            self.file.seek(SeekFrom::Start(self.data_chunk_size_offset))?;
            self.file.write_all(&u32::MAX.to_le_bytes())?;
        } else {
            let riff_size = riff_size_64 as u32;
            let data_size = self.data_bytes_written as u32;
            self.file.seek(SeekFrom::Start(4))?;
            self.file.write_all(&riff_size.to_le_bytes())?;
            self.file.seek(SeekFrom::Start(self.data_chunk_size_offset))?;
            self.file.write_all(&data_size.to_le_bytes())?;
        }

        self.file.seek(SeekFrom::Start(end_pos))?;
        self.file.flush()?;
        Ok(())
    }

    pub fn finalize(mut self) -> io::Result<(u64, u64)> {
        self.sync_headers()?;
        self.finalized = true;
        let total_bytes = self.file.stream_position()?;
        Ok((self.frames_written, total_bytes))
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn frames_written(&self) -> u64 {
        self.frames_written
    }
}

impl Drop for CrashSafeWavWriter {
    fn drop(&mut self) {
        if !self.finalized {
            let _ = self.sync_headers();
            self.finalized = true;
        }
    }
}

fn copy_ascii_padded(dst: &mut [u8], text: &str) {
    let bytes = text.as_bytes();
    let n = bytes.len().min(dst.len());
    dst[..n].copy_from_slice(&bytes[..n]);
}

/// Read back a 32-bit IEEE Float RIFF/WAVE or RF64/WAVE file written by [`CrashSafeWavWriter`].
pub fn read_wav_f32(path: &Path) -> io::Result<(u32, u16, Vec<f32>)> {
    let mut f = File::open(path)?;
    let mut all = Vec::new();
    f.read_to_end(&mut all)?;
    if all.len() < 44 || (&all[0..4] != b"RIFF" && &all[0..4] != b"RF64") || &all[8..12] != b"WAVE"
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a RIFF/RF64 WAVE file",
        ));
    }
    let mut offset = 12usize;
    let mut sample_rate = 0u32;
    let mut channels = 0u16;
    let mut fmt_tag = 0u16;
    let mut ds64_data_size: Option<u64> = None;
    let mut samples = Vec::new();

    while offset + 8 <= all.len() {
        let id = &all[offset..offset + 4];
        let raw_sz = u32::from_le_bytes([
            all[offset + 4],
            all[offset + 5],
            all[offset + 6],
            all[offset + 7],
        ]);
        offset += 8;
        let sz = if id == b"data" && raw_sz == u32::MAX {
            ds64_data_size.unwrap_or((all.len() - offset) as u64) as usize
        } else {
            raw_sz as usize
        };
        if offset + sz > all.len() {
            break;
        }
        let body = &all[offset..offset + sz];
        if id == b"ds64" && sz >= 28 {
            ds64_data_size = Some(u64::from_le_bytes([
                body[8], body[9], body[10], body[11], body[12], body[13], body[14], body[15],
            ]));
        } else if id == b"fmt " && sz >= 16 {
            fmt_tag = u16::from_le_bytes([body[0], body[1]]);
            channels = u16::from_le_bytes([body[2], body[3]]);
            sample_rate = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
        } else if id == b"data" && fmt_tag == 3 {
            samples.reserve(sz / 4);
            for chunk in body.chunks_exact(4) {
                samples.push(f32::from_le_bytes([
                    chunk[0], chunk[1], chunk[2], chunk[3],
                ]));
            }
        }
        offset += sz + (sz & 1);
    }
    Ok((sample_rate, channels, samples))
}
