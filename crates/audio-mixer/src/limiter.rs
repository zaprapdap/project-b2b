// SPDX-License-Identifier: GPL-3.0-or-later
//! Transparent lookahead brickwall true-peak limiter for optional Master Bus clip protection.
//!
//! Only engages when explicitly enabled by the user (Section 6.2: never apply aggressive
//! automatic compression without user consent). Operates with zero heap allocations after init
//! and sanitizes non-finite input samples so NaN/Inf can never poison the gain envelope.

use b2b_audio_protocol::{db_to_linear, INTERNAL_SAMPLE_RATE};

pub struct LookaheadLimiter {
    ceiling_lin: f32,
    delay_frames: usize,
    delay_l: Vec<f32>,
    delay_r: Vec<f32>,
    write_idx: usize,
    gain_reduction: f32,
    attack_coeff: f32,
    release_coeff: f32,
    last_gr_db: f32,
}

impl LookaheadLimiter {
    /// Construct a transparent brickwall lookahead limiter.
    /// Default DJ master settings: `-0.3 dBFS` ceiling, `2.0 ms` lookahead, `60.0 ms` release.
    pub fn new(ceiling_db: f32, lookahead_ms: f32, release_ms: f32) -> Self {
        let ceiling_lin = db_to_linear(ceiling_db.clamp(-12.0, -0.05));
        let delay_frames = ((lookahead_ms * 0.001 * INTERNAL_SAMPLE_RATE as f32).round() as usize)
            .clamp(1, 512);
        let attack_frames = (delay_frames as f32).max(1.0);
        let release_frames = (release_ms * 0.001 * INTERNAL_SAMPLE_RATE as f32).max(1.0);
        Self {
            ceiling_lin,
            delay_frames,
            delay_l: vec![0.0; delay_frames],
            delay_r: vec![0.0; delay_frames],
            write_idx: 0,
            gain_reduction: 1.0,
            attack_coeff: 1.0 - (-2.2 / attack_frames).exp(),
            release_coeff: 1.0 - (-1.0 / release_frames).exp(),
            last_gr_db: 0.0,
        }
    }

    pub fn ceiling_linear(&self) -> f32 {
        self.ceiling_lin
    }

    pub fn lookahead_frames(&self) -> usize {
        self.delay_frames
    }

    /// Last measured gain reduction in dB (`<= 0.0`, `0.0` means completely transparent / untouched).
    pub fn gain_reduction_db(&self) -> f32 {
        self.last_gr_db
    }

    pub fn reset(&mut self) {
        self.delay_l.fill(0.0);
        self.delay_r.fill(0.0);
        self.write_idx = 0;
        self.gain_reduction = 1.0;
        self.last_gr_db = 0.0;
    }

    /// Process a single stereo frame through the lookahead delay & brickwall gain computer.
    /// Returns `(wet_l, wet_r, applied_gain_reduction_linear)`. Zero heap allocations.
    #[inline]
    pub fn process_frame(&mut self, raw_l: f32, raw_r: f32) -> (f32, f32, f32) {
        let in_l = if raw_l.is_finite() { raw_l } else { 0.0 };
        let in_r = if raw_r.is_finite() { raw_r } else { 0.0 };

        let peak = in_l.abs().max(in_r.abs());
        let target_gr = if peak > self.ceiling_lin {
            self.ceiling_lin / peak
        } else {
            1.0
        };

        if !self.gain_reduction.is_finite() || self.gain_reduction <= 0.0 {
            self.gain_reduction = 1.0;
        }
        if target_gr < self.gain_reduction {
            self.gain_reduction += self.attack_coeff * (target_gr - self.gain_reduction);
        } else {
            self.gain_reduction += self.release_coeff * (target_gr - self.gain_reduction);
        }

        let out_l = self.delay_l[self.write_idx];
        let out_r = self.delay_r[self.write_idx];
        self.delay_l[self.write_idx] = in_l;
        self.delay_r[self.write_idx] = in_r;
        self.write_idx = (self.write_idx + 1) % self.delay_frames;

        // Brickwall safety guard guarantees strictly `|sample| <= ceiling_lin` even on step impulses
        let mut y_l = out_l * self.gain_reduction;
        let mut y_r = out_r * self.gain_reduction;
        let post_peak = y_l.abs().max(y_r.abs());
        if post_peak > self.ceiling_lin {
            let clamp_ratio = self.ceiling_lin / post_peak;
            y_l *= clamp_ratio;
            y_r *= clamp_ratio;
            // Effective gain applied to `out` is `gain_reduction * clamp_ratio`
            self.gain_reduction *= clamp_ratio;
        }

        (y_l, y_r, self.gain_reduction)
    }

    /// Update the reported gain-reduction meter from a block's minimum linear gain multiplier.
    #[inline]
    pub fn record_block_min_gr(&mut self, min_gr: f32) {
        self.last_gr_db = if !min_gr.is_finite() || min_gr >= 0.9999 {
            0.0
        } else {
            20.0 * min_gr.max(1e-6).log10()
        };
    }

    /// Process interleaved stereo `f32` audio in-place with zero heap allocations.
    #[inline]
    pub fn process_in_place(&mut self, interleaved: &mut [f32]) {
        let frames = interleaved.len() / 2;
        let mut min_gr = 1.0f32;

        for f in 0..frames {
            let (y_l, y_r, gr) = self.process_frame(interleaved[f * 2], interleaved[f * 2 + 1]);
            if gr < min_gr {
                min_gr = gr;
            }
            interleaved[f * 2] = y_l;
            interleaved[f * 2 + 1] = y_r;
        }

        self.record_block_min_gr(min_gr);
    }
}
