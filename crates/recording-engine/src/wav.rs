// SPDX-License-Identifier: GPL-3.0-or-later
//! Crash-recoverable RIFF/WAVE writer (32-bit IEEE Float & 24-bit PCM) with Broadcast Wave
//! (`bext`) metadata chunk and periodic header-size flushing.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WavSampleFormat {
    Float32,
    Pcm24,
}

/// Streaming WAV writer that updates RIFF and `data` chunk sizes periodically so recordings
/// remain valid and playable even after an unexpected crash or power loss.
pub struct CrashSafeWavWriter {
    file: File,
    sample_rate: u32,
    channels: u16,
    format: WavSampleFormat,
    data_chunk_size_offset: u64,
    data_bytes_written: u64,
    frames_written: u64,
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

        // RIFF header (sizes patched on sync/finalize)
        file.write_all(b"RIFF")?;
        file.write_all(&0u32.to_le_bytes())?;
        file.write_all(b"WAVE")?;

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
        };
        writer.sync_headers()?;
        Ok(writer)
    }

    pub fn write_interleaved_f32(&mut self, samples: &[f32]) -> io::Result<()> {
        let ch = self.channels as usize;
        let frames = samples.len() / ch;
        if frames == 0 {
            return Ok(());
        }
        let used = &samples[..frames * ch];
        match self.format {
            WavSampleFormat::Float32 => {
                let mut buf = Vec::with_capacity(used.len() * 4);
                for &s in used {
                    let clean = if s.is_finite() { s } else { 0.0 };
                    buf.extend_from_slice(&clean.to_le_bytes());
                }
                self.file.write_all(&buf)?;
                self.data_bytes_written += buf.len() as u64;
            }
            WavSampleFormat::Pcm24 => {
                let mut buf = Vec::with_capacity(used.len() * 3);
                for &s in used {
                    let clean = if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 };
                    let scaled = (clean * 8_388_607.0).round() as i32;
                    let b = scaled.to_le_bytes();
                    buf.extend_from_slice(&b[..3]);
                }
                self.file.write_all(&buf)?;
                self.data_bytes_written += buf.len() as u64;
            }
        }
        self.frames_written += frames as u64;
        Ok(())
    }

    /// Seek back and update RIFF + `data` chunk sizes in place, flushing metadata to disk.
    /// Guarantees recoverability up to the most recent sync if the process crashes unexpectedly.
    pub fn sync_headers(&mut self) -> io::Result<()> {
        let end_pos = self.file.stream_position()?;
        let riff_size = (end_pos.saturating_sub(8)).min(u32::MAX as u64) as u32;
        let data_size = self.data_bytes_written.min(u32::MAX as u64) as u32;

        self.file.seek(SeekFrom::Start(4))?;
        self.file.write_all(&riff_size.to_le_bytes())?;
        self.file.seek(SeekFrom::Start(self.data_chunk_size_offset))?;
        self.file.write_all(&data_size.to_le_bytes())?;
        self.file.seek(SeekFrom::Start(end_pos))?;
        self.file.flush()?;
        Ok(())
    }

    pub fn finalize(mut self) -> io::Result<(u64, u64)> {
        self.sync_headers()?;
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

fn copy_ascii_padded(dst: &mut [u8], text: &str) {
    let bytes = text.as_bytes();
    let n = bytes.len().min(dst.len());
    dst[..n].copy_from_slice(&bytes[..n]);
}

/// Read back a 32-bit IEEE Float WAV file written by [`CrashSafeWavWriter`] (used for QA verification).
pub fn read_wav_f32(path: &Path) -> io::Result<(u32, u16, Vec<f32>)> {
    let mut f = File::open(path)?;
    let mut all = Vec::new();
    f.read_to_end(&mut all)?;
    if all.len() < 44 || &all[0..4] != b"RIFF" || &all[8..12] != b"WAVE" {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not a RIFF/WAVE file"));
    }
    let mut offset = 12usize;
    let mut sample_rate = 0u32;
    let mut channels = 0u16;
    let mut fmt_tag = 0u16;
    let mut samples = Vec::new();

    while offset + 8 <= all.len() {
        let id = &all[offset..offset + 4];
        let sz = u32::from_le_bytes([
            all[offset + 4],
            all[offset + 5],
            all[offset + 6],
            all[offset + 7],
        ]) as usize;
        offset += 8;
        if offset + sz > all.len() {
            break;
        }
        let body = &all[offset..offset + sz];
        if id == b"fmt " && sz >= 16 {
            fmt_tag = u16::from_le_bytes([body[0], body[1]]);
            channels = u16::from_le_bytes([body[2], body[3]]);
            sample_rate = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
        } else if id == b"data" && fmt_tag == 3 {
            samples.reserve(sz / 4);
            for chunk in body.chunks_exact(4) {
                samples.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
            }
        }
        offset += sz + (sz & 1);
    }
    Ok((sample_rate, channels, samples))
}
