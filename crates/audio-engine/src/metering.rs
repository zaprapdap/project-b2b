// SPDX-License-Identifier: GPL-3.0-or-later
//! Lock-free real-time stereo audio metering (RMS, ballistic peak hold, clipping, silence detection).

use b2b_audio_protocol::{
    linear_to_dbfs, StereoMeterSnapshot, INTERNAL_SAMPLE_RATE, METER_FLOOR_DBFS,
    SILENCE_THRESHOLD_DBFS,
};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// Real-time callback-safe stereo meter.
///
/// The audio thread calls [`Self::process_stereo`] (zero allocations, zero locks);
/// the UI/diagnostics thread reads [`Self::snapshot`] atomically.
pub struct StereoMeter {
    rms_l_bits: AtomicU32,
    rms_r_bits: AtomicU32,
    peak_l_bits: AtomicU32,
    peak_r_bits: AtomicU32,
    clip_l: AtomicBool,
    clip_r: AtomicBool,
    clip_count: AtomicU64,
    silent: AtomicBool,

    // Audio-thread private state (mutated only via &mut or single audio thread wrapper)
    peak_hold_l: f32,
    peak_hold_r: f32,
    peak_decay_per_frame: f32,
    silent_frames: u64,
    silence_threshold_frames: u64,
}

impl StereoMeter {
    pub fn new() -> Self {
        // Ballistic peak decay: ~24 dB/sec
        let decay_per_frame = 10.0_f32.powf((-24.0 / 20.0) / INTERNAL_SAMPLE_RATE as f32);
        Self {
            rms_l_bits: AtomicU32::new(METER_FLOOR_DBFS.to_bits()),
            rms_r_bits: AtomicU32::new(METER_FLOOR_DBFS.to_bits()),
            peak_l_bits: AtomicU32::new(METER_FLOOR_DBFS.to_bits()),
            peak_r_bits: AtomicU32::new(METER_FLOOR_DBFS.to_bits()),
            clip_l: AtomicBool::new(false),
            clip_r: AtomicBool::new(false),
            clip_count: AtomicU64::new(0),
            silent: AtomicBool::new(true),
            peak_hold_l: 0.0,
            peak_hold_r: 0.0,
            peak_decay_per_frame: decay_per_frame,
            silent_frames: INTERNAL_SAMPLE_RATE as u64,
            silence_threshold_frames: (INTERNAL_SAMPLE_RATE as u64) / 2, // 500 ms hysteresis
        }
    }

    /// Analyze an interleaved stereo buffer on the real-time audio thread.
    #[inline]
    pub fn process_stereo(&mut self, interleaved: &[f32]) {
        let frames = interleaved.len() / 2;
        if frames == 0 {
            return;
        }
        let mut sum_sq_l = 0.0f64;
        let mut sum_sq_r = 0.0f64;
        let mut block_peak_l = 0.0f32;
        let mut block_peak_r = 0.0f32;
        let mut clipped_l = false;
        let mut clipped_r = false;
        let mut new_clips = 0u64;

        for f in 0..frames {
            let raw_l = interleaved[f * 2];
            let raw_r = interleaved[f * 2 + 1];
            let l = if raw_l.is_finite() { raw_l.abs() } else { 0.0 };
            let r = if raw_r.is_finite() { raw_r.abs() } else { 0.0 };
            sum_sq_l += (l as f64) * (l as f64);
            sum_sq_r += (r as f64) * (r as f64);
            if l > block_peak_l {
                block_peak_l = l;
            }
            if r > block_peak_r {
                block_peak_r = r;
            }
            if l >= 1.0 {
                clipped_l = true;
                new_clips += 1;
            }
            if r >= 1.0 {
                clipped_r = true;
                new_clips += 1;
            }
        }

        let decay = self.peak_decay_per_frame.powi(frames as i32);
        self.peak_hold_l = (self.peak_hold_l * decay).max(block_peak_l);
        self.peak_hold_r = (self.peak_hold_r * decay).max(block_peak_r);

        let rms_l = (sum_sq_l / frames as f64).sqrt() as f32;
        let rms_r = (sum_sq_r / frames as f64).sqrt() as f32;
        let rms_l_db = linear_to_dbfs(rms_l);
        let rms_r_db = linear_to_dbfs(rms_r);
        let peak_l_db = linear_to_dbfs(self.peak_hold_l);
        let peak_r_db = linear_to_dbfs(self.peak_hold_r);

        if peak_l_db < SILENCE_THRESHOLD_DBFS && peak_r_db < SILENCE_THRESHOLD_DBFS {
            self.silent_frames = self.silent_frames.saturating_add(frames as u64);
        } else {
            self.silent_frames = 0;
        }
        let is_silent = self.silent_frames >= self.silence_threshold_frames;

        self.rms_l_bits.store(rms_l_db.to_bits(), Ordering::Relaxed);
        self.rms_r_bits.store(rms_r_db.to_bits(), Ordering::Relaxed);
        self.peak_l_bits.store(peak_l_db.to_bits(), Ordering::Relaxed);
        self.peak_r_bits.store(peak_r_db.to_bits(), Ordering::Relaxed);
        if clipped_l {
            self.clip_l.store(true, Ordering::Relaxed);
        }
        if clipped_r {
            self.clip_r.store(true, Ordering::Relaxed);
        }
        if new_clips > 0 {
            self.clip_count.fetch_add(new_clips, Ordering::Relaxed);
        }
        self.silent.store(is_silent, Ordering::Relaxed);
    }

    pub fn clear_clip_indicators(&self) {
        self.clip_l.store(false, Ordering::Relaxed);
        self.clip_r.store(false, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> StereoMeterSnapshot {
        StereoMeterSnapshot {
            rms_left_db: f32::from_bits(self.rms_l_bits.load(Ordering::Relaxed)),
            rms_right_db: f32::from_bits(self.rms_r_bits.load(Ordering::Relaxed)),
            peak_left_db: f32::from_bits(self.peak_l_bits.load(Ordering::Relaxed)),
            peak_right_db: f32::from_bits(self.peak_r_bits.load(Ordering::Relaxed)),
            clip_left: self.clip_l.load(Ordering::Relaxed),
            clip_right: self.clip_r.load(Ordering::Relaxed),
            clip_count: self.clip_count.load(Ordering::Relaxed),
            silent: self.silent.load(Ordering::Relaxed),
        }
    }
}

impl Default for StereoMeter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_stereo_levels_clipping_and_silence() {
        let mut meter = StereoMeter::new();
        assert!(meter.snapshot().silent);

        let mut buf = vec![0.0f32; 960 * 2];
        for i in 0..960 {
            buf[2 * i] = 0.5;
            buf[2 * i + 1] = 1.05; // clip on right only
        }
        meter.process_stereo(&buf);
        let snap = meter.snapshot();
        assert!(!snap.silent);
        assert!(!snap.clip_left);
        assert!(snap.clip_right);
        assert_eq!(snap.clip_count, 960);
        assert!((snap.peak_left_db - (-6.02)).abs() < 0.05);
        assert!(snap.peak_right_db > 0.0);

        meter.clear_clip_indicators();
        assert!(!meter.snapshot().clip_right);
    }
}
