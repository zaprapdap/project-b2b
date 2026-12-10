// SPDX-License-Identifier: GPL-3.0-or-later
//! High-quality windowed-sinc stereo resampler and PI audio-clock drift controller.
//!
//! Handles both integer/rational device rate conversion (44.1 / 48 / 88.2 / 96 kHz -> 48 kHz)
//! and fractional pitch-imperceptible clock-drift compensation (±1500 ppm) between
//! asynchronous remote computers without dropping or repeating raw samples.

use std::f64::consts::PI;

const SINC_HALF_TAPS: usize = 8; // 16-tap Blackman-Harris windowed sinc kernel
const SINC_TOTAL_TAPS: usize = SINC_HALF_TAPS * 2;
const HISTORY_FRAMES: usize = 4096;

/// Real-time stereo windowed-sinc resampler with zero allocations during `process()`.
pub struct StereoResampler {
    base_ratio: f64,  // src_rate / dst_rate
    drift_ratio: f64, // fractional micro-adjustment around 1.0
    history_l: Vec<f32>,
    history_r: Vec<f32>,
    history_len: usize,
    read_pos: f64,
}

impl StereoResampler {
    pub fn new(src_sample_rate: u32, dst_sample_rate: u32) -> Self {
        let base_ratio = (src_sample_rate.max(8_000) as f64) / (dst_sample_rate.max(8_000) as f64);
        let mut history_l = vec![0.0f32; HISTORY_FRAMES];
        let mut history_r = vec![0.0f32; HISTORY_FRAMES];
        // Pre-seed SINC_HALF_TAPS zeros for causal filter warm-up.
        history_l.truncate(SINC_HALF_TAPS);
        history_r.truncate(SINC_HALF_TAPS);
        let mut s = Self {
            base_ratio,
            drift_ratio: 1.0,
            history_l: vec![0.0; HISTORY_FRAMES],
            history_r: vec![0.0; HISTORY_FRAMES],
            history_len: SINC_HALF_TAPS,
            read_pos: SINC_HALF_TAPS as f64,
        };
        s.history_l[..SINC_HALF_TAPS].fill(0.0);
        s.history_r[..SINC_HALF_TAPS].fill(0.0);
        s
    }

    /// Adjust dynamic clock-drift ratio in parts-per-million, clamped safely to ±1500 ppm
    /// (well below human musical pitch JND ~6000 ppm).
    #[inline]
    pub fn set_drift_ppm(&mut self, ppm: f64) {
        let clamped = ppm.clamp(-1500.0, 1500.0);
        self.drift_ratio = 1.0 + clamped * 1e-6;
    }

    #[inline]
    pub fn effective_ratio(&self) -> f64 {
        self.base_ratio * self.drift_ratio
    }

    pub fn is_unity_bypass(&self) -> bool {
        (self.effective_ratio() - 1.0).abs() < 1e-9
    }

    /// Process interleaved stereo input frames into `out_interleaved`.
    /// Returns the number of output stereo frames written (half the float sample count).
    /// Performs zero heap allocations.
    pub fn process(&mut self, in_interleaved: &[f32], out_interleaved: &mut [f32]) -> usize {
        let in_frames = in_interleaved.len() / 2;
        let max_out_frames = out_interleaved.len() / 2;
        if in_frames == 0 || max_out_frames == 0 {
            return 0;
        }

        // Fast exact-bypass path when rates match identically and drift == 0.
        if self.is_unity_bypass() && self.history_len == SINC_HALF_TAPS && (self.read_pos - SINC_HALF_TAPS as f64).abs() < 1e-9 {
            let n = in_frames.min(max_out_frames);
            out_interleaved[..n * 2].copy_from_slice(&in_interleaved[..n * 2]);
            return n;
        }

        let ratio = self.effective_ratio();
        let cutoff = if ratio > 1.0 { 0.92 / ratio } else { 0.95 };

        let mut in_cursor = 0usize;
        let mut out_written = 0usize;

        while in_cursor < in_frames && out_written < max_out_frames {
            // Compact history buffer if nearing capacity
            let consumed_int = (self.read_pos.floor() as usize).saturating_sub(SINC_HALF_TAPS);
            if consumed_int > 0 && self.history_len + (in_frames - in_cursor) > HISTORY_FRAMES {
                let keep = self.history_len - consumed_int;
                self.history_l.copy_within(consumed_int..self.history_len, 0);
                self.history_r.copy_within(consumed_int..self.history_len, 0);
                self.history_len = keep;
                self.read_pos -= consumed_int as f64;
            }

            let space = HISTORY_FRAMES - self.history_len;
            let to_copy = (in_frames - in_cursor).min(space);
            for i in 0..to_copy {
                let idx = (in_cursor + i) * 2;
                self.history_l[self.history_len + i] = in_interleaved[idx];
                self.history_r[self.history_len + i] = in_interleaved[idx + 1];
            }
            self.history_len += to_copy;
            in_cursor += to_copy;

            // Emit resampled stereo frames whenever enough future taps exist.
            while out_written < max_out_frames {
                let center = self.read_pos.floor() as usize;
                if center + SINC_HALF_TAPS >= self.history_len {
                    break;
                }
                let frac = self.read_pos - (center as f64);
                let mut sum_l = 0.0f64;
                let mut sum_r = 0.0f64;
                let mut weight_sum = 0.0f64;

                let start = center + 1 - SINC_HALF_TAPS;
                for tap in 0..SINC_TOTAL_TAPS {
                    let idx = start + tap;
                    let x = (idx as f64) - (center as f64 + frac);
                    let w = blackman_harris_sinc(x, cutoff);
                    sum_l += (self.history_l[idx] as f64) * w;
                    sum_r += (self.history_r[idx] as f64) * w;
                    weight_sum += w;
                }

                let inv_w = if weight_sum.abs() > 1e-12 {
                    1.0 / weight_sum
                } else {
                    1.0
                };
                out_interleaved[out_written * 2] = (sum_l * inv_w) as f32;
                out_interleaved[out_written * 2 + 1] = (sum_r * inv_w) as f32;
                out_written += 1;
                self.read_pos += ratio;
            }

            // Compact processed history
            let drop_frames = (self.read_pos.floor() as usize).saturating_sub(SINC_HALF_TAPS);
            if drop_frames > 0 {
                let keep = self.history_len - drop_frames;
                self.history_l.copy_within(drop_frames..self.history_len, 0);
                self.history_r.copy_within(drop_frames..self.history_len, 0);
                self.history_len = keep;
                self.read_pos -= drop_frames as f64;
            }
        }

        out_written
    }
}

#[inline]
fn blackman_harris_sinc(x: f64, cutoff: f64) -> f64 {
    let half = SINC_HALF_TAPS as f64;
    if x.abs() >= half {
        return 0.0;
    }
    let sinc = if x.abs() < 1e-9 {
        cutoff
    } else {
        let px = PI * x * cutoff;
        px.sin() / (PI * x)
    };
    let u = (x + half) / (2.0 * half); // 0..1
    let window = 0.35875
        - 0.48829 * (2.0 * PI * u).cos()
        + 0.14128 * (4.0 * PI * u).cos()
        - 0.01168 * (6.0 * PI * u).cos();
    sinc * window
}

/// Proportional-Integral (PI) clock drift controller keeping remote buffer fill centered
/// around the target setpoint over multi-hour sessions.
#[derive(Debug, Clone)]
pub struct ClockDriftController {
    kp: f64,
    ki: f64,
    integral: f64,
    smoothed_error_ms: f64,
    current_ppm: f64,
}

impl ClockDriftController {
    pub fn new() -> Self {
        Self {
            kp: 40.0, // ppm per ms of smoothed buffer offset
            ki: 3.5,  // ppm per (ms * second)
            integral: 0.0,
            smoothed_error_ms: 0.0,
            current_ppm: 0.0,
        }
    }

    /// Update controller with observed vs target buffer depth (ms) and elapsed step `dt_sec`.
    /// Positive `ppm` speeds up consumption (drains excess buffer); negative slows consumption.
    pub fn update(&mut self, current_depth_ms: f64, target_depth_ms: f64, dt_sec: f64) -> f64 {
        let error = current_depth_ms - target_depth_ms;
        // Exponential smoothing (tau ~ 2 s) prevents reacting to short-term packet jitter.
        let alpha = (dt_sec / 2.0).clamp(0.001, 0.25);
        self.smoothed_error_ms += alpha * (error - self.smoothed_error_ms);
        self.integral = (self.integral + self.smoothed_error_ms * dt_sec).clamp(-800.0, 800.0);
        self.current_ppm = (self.kp * self.smoothed_error_ms + self.ki * self.integral)
            .clamp(-1200.0, 1200.0);
        self.current_ppm
    }

    pub fn current_ppm(&self) -> f64 {
        self.current_ppm
    }

    pub fn reset(&mut self) {
        self.integral = 0.0;
        self.smoothed_error_ms = 0.0;
        self.current_ppm = 0.0;
    }
}

impl Default for ClockDriftController {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    #[test]
    fn resamples_44100_to_48000_preserving_frequency_and_stereo_separation() {
        let mut rs = StereoResampler::new(44_100, 48_000);
        let in_frames = 4410; // 100 ms at 44.1 kHz
        let mut input = vec![0.0f32; in_frames * 2];
        for i in 0..in_frames {
            let t = i as f64 / 44_100.0;
            input[2 * i] = (0.7 * (TAU * 1000.0 * t).sin()) as f32;
            input[2 * i + 1] = 0.0;
        }
        let mut output = vec![0.0f32; 5200 * 2];
        let out_frames = rs.process(&input, &mut output);
        // Expected ~4800 frames minus filter tail (~8 frames)
        assert!(
            (4770..=4810).contains(&out_frames),
            "unexpected output frame count: {}",
            out_frames
        );

        // Verify zero bleed into right channel and accurate 1000 Hz zero-crossing rate on left
        let mut max_right = 0.0f32;
        let mut zero_crossings = 0usize;
        let start = 100;
        let end = out_frames - 100;
        for i in start..end {
            max_right = max_right.max(output[2 * i + 1].abs());
            if output[2 * (i - 1)] <= 0.0 && output[2 * i] > 0.0 {
                zero_crossings += 1;
            }
        }
        assert!(max_right < 1e-6, "right channel bleed detected: {}", max_right);
        let duration_sec = (end - start) as f64 / 48_000.0;
        let est_freq = zero_crossings as f64 / duration_sec;
        assert!(
            (est_freq - 1000.0).abs() < 15.0,
            "resampled frequency drifted: {:.2} Hz",
            est_freq
        );
    }

    #[test]
    fn drift_controller_converges_without_overflow() {
        let mut ctrl = ClockDriftController::new();
        let mut buffer_ms = 43.0; // +3 ms initial offset
        let target_ms = 40.0;
        // Simulate 240 seconds (12000 frames @ 20 ms) of +100 ppm remote clock drift.
        // Without compensation, +100 ppm over 240 s would drift +24.0 ms to 67.0 ms!
        for _ in 0..12000 {
            let ppm = ctrl.update(buffer_ms, target_ms, 0.02);
            buffer_ms += (100.0 - ppm) * 1e-6 * 20.0;
        }
        assert!(
            (buffer_ms - target_ms).abs() < 1.0,
            "buffer failed to stabilize around target: {:.2} ms (ppm={:.1})",
            buffer_ms,
            ctrl.current_ppm()
        );
        assert!(
            (ctrl.current_ppm() - 100.0).abs() < 15.0,
            "controller failed to track +100 ppm drift: {:.1}",
            ctrl.current_ppm()
        );
    }
}
