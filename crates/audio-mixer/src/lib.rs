// SPDX-License-Identifier: GPL-3.0-or-later
//! Dedicated 32-bit floating-point Stereo Master Mixer Engine (Section 6).
//!
//! Combines DJ 1 (local host) and DJ 2 (remote peer) — extensible to N channels — into a
//! single 48 kHz stereo master bus with lock-free atomic controls, zipper-free per-sample
//! gain smoothing, solo/mute logic, per-channel & master stereo metering, clipping indication,
//! and an opt-in shadow-primed transparent lookahead brickwall limiter (clickless toggle).

pub mod limiter;

use b2b_audio_engine::StereoMeter;
use b2b_audio_protocol::{db_to_linear, StereoMeterSnapshot, INTERNAL_SAMPLE_RATE};
use limiter::LookaheadLimiter;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

/// Lock-free atomic parameters for a single mixer input channel (e.g. DJ 1 or DJ 2).
pub struct ChannelControls {
    pub id: String,
    gain_lin_bits: AtomicU32,
    gain_db_bits: AtomicU32,
    pan_bits: AtomicU32, // -1.0 (full L) .. 0.0 (center) .. +1.0 (full R)
    muted: AtomicBool,
    solo: AtomicBool,
}

impl ChannelControls {
    pub fn new(id: impl Into<String>, initial_gain_db: f32) -> Arc<Self> {
        let clamped_db = initial_gain_db.clamp(-96.0, 12.0);
        let lin = db_to_linear(clamped_db);
        Arc::new(Self {
            id: id.into(),
            gain_lin_bits: AtomicU32::new(lin.to_bits()),
            gain_db_bits: AtomicU32::new(clamped_db.to_bits()),
            pan_bits: AtomicU32::new(0.0f32.to_bits()),
            muted: AtomicBool::new(false),
            solo: AtomicBool::new(false),
        })
    }

    pub fn set_gain_db(&self, db: f32) {
        let clamped = if db.is_finite() {
            db.clamp(-96.0, 12.0)
        } else {
            -96.0
        };
        let lin = db_to_linear(clamped);
        self.gain_db_bits.store(clamped.to_bits(), Ordering::Relaxed);
        self.gain_lin_bits.store(lin.to_bits(), Ordering::Relaxed);
    }

    pub fn gain_db(&self) -> f32 {
        f32::from_bits(self.gain_db_bits.load(Ordering::Relaxed))
    }

    pub fn gain_linear(&self) -> f32 {
        f32::from_bits(self.gain_lin_bits.load(Ordering::Relaxed))
    }

    pub fn set_pan(&self, pan: f32) {
        let clamped = if pan.is_finite() {
            pan.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        self.pan_bits.store(clamped.to_bits(), Ordering::Relaxed);
    }

    pub fn pan(&self) -> f32 {
        f32::from_bits(self.pan_bits.load(Ordering::Relaxed))
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    pub fn set_solo(&self, solo: bool) {
        self.solo.store(solo, Ordering::Relaxed);
    }

    pub fn is_solo(&self) -> bool {
        self.solo.load(Ordering::Relaxed)
    }
}

/// Lock-free atomic parameters for the Master Bus and opt-in limiter.
pub struct MasterControls {
    gain_lin_bits: AtomicU32,
    gain_db_bits: AtomicU32,
    muted: AtomicBool,
    limiter_enabled: AtomicBool,
    limiter_gr_db_bits: AtomicU32,
}

impl MasterControls {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            gain_lin_bits: AtomicU32::new(1.0f32.to_bits()),
            gain_db_bits: AtomicU32::new(0.0f32.to_bits()),
            muted: AtomicBool::new(false),
            limiter_enabled: AtomicBool::new(false),
            limiter_gr_db_bits: AtomicU32::new(0.0f32.to_bits()),
        })
    }

    pub fn set_gain_db(&self, db: f32) {
        let clamped = if db.is_finite() {
            db.clamp(-96.0, 12.0)
        } else {
            -96.0
        };
        self.gain_db_bits.store(clamped.to_bits(), Ordering::Relaxed);
        self.gain_lin_bits
            .store(db_to_linear(clamped).to_bits(), Ordering::Relaxed);
    }

    pub fn gain_db(&self) -> f32 {
        f32::from_bits(self.gain_db_bits.load(Ordering::Relaxed))
    }

    pub fn gain_linear(&self) -> f32 {
        f32::from_bits(self.gain_lin_bits.load(Ordering::Relaxed))
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    pub fn set_limiter_enabled(&self, enabled: bool) {
        self.limiter_enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn is_limiter_enabled(&self) -> bool {
        self.limiter_enabled.load(Ordering::Relaxed)
    }

    pub fn limiter_gain_reduction_db(&self) -> f32 {
        f32::from_bits(self.limiter_gr_db_bits.load(Ordering::Relaxed))
    }

    fn store_limiter_gr_db(&self, gr_db: f32) {
        self.limiter_gr_db_bits
            .store(gr_db.to_bits(), Ordering::Relaxed);
    }
}

/// Complete real-time snapshot of all channel & master meters and controls for UI / telemetry.
#[derive(Debug, Clone)]
pub struct MixerMeterSnapshot {
    pub channels: Vec<(String, StereoMeterSnapshot)>,
    pub master: StereoMeterSnapshot,
    pub limiter_enabled: bool,
    pub limiter_gain_reduction_db: f32,
}

struct ChannelState {
    controls: Arc<ChannelControls>,
    meter: StereoMeter,
    smoothed_gain_l: f32,
    smoothed_gain_r: f32,
}

/// Callback-safe 32-bit floating-point Stereo Master Mixer.
///
/// Zero heap allocations occur inside [`Self::process_block`].
pub struct MasterMixer {
    channels: Vec<ChannelState>,
    master_controls: Arc<MasterControls>,
    master_meter: StereoMeter,
    smoothed_master_gain: f32,
    smooth_coeff: f32,
    limiter: LookaheadLimiter,
    limiter_wet_mix: f32,
    limiter_xfade_step: f32,
}

impl MasterMixer {
    /// Create a Master Mixer initialized for N named DJ channels (default 2: `["dj1", "dj2"]`).
    pub fn new(channel_ids: &[&str]) -> Self {
        let channels = channel_ids
            .iter()
            .map(|&id| ChannelControls::new(id, 0.0))
            .collect();
        Self::with_controls(channels, MasterControls::new())
    }

    /// Create a Master Mixer bound to pre-existing shared atomic controls (enables lock-free
    /// UI control binding before and across session lifecycle transitions).
    pub fn with_controls(
        channel_controls: Vec<Arc<ChannelControls>>,
        master_controls: Arc<MasterControls>,
    ) -> Self {
        let smooth_coeff = 1.0 - (-1.0 / (0.005 * INTERNAL_SAMPLE_RATE as f32)).exp();
        let channels = channel_controls
            .into_iter()
            .map(|controls| {
                let initial_lin = if controls.is_muted() {
                    0.0
                } else {
                    controls.gain_linear()
                };
                ChannelState {
                    controls,
                    meter: StereoMeter::new(),
                    smoothed_gain_l: initial_lin,
                    smoothed_gain_r: initial_lin,
                }
            })
            .collect();
        let initial_master = if master_controls.is_muted() {
            0.0
        } else {
            master_controls.gain_linear()
        };
        let initial_wet = if master_controls.is_limiter_enabled() {
            1.0
        } else {
            0.0
        };
        let limiter = LookaheadLimiter::new(-0.3, 2.0, 60.0);
        let xfade_frames = limiter.lookahead_frames().max(1) as f32;
        Self {
            channels,
            master_controls,
            master_meter: StereoMeter::new(),
            smoothed_master_gain: initial_master,
            smooth_coeff,
            limiter,
            limiter_wet_mix: initial_wet,
            limiter_xfade_step: 1.0 / xfade_frames,
        }
    }

    pub fn new_two_dj() -> Self {
        Self::new(&["dj1", "dj2"])
    }

    pub fn channel_controls(&self, idx: usize) -> Option<Arc<ChannelControls>> {
        self.channels.get(idx).map(|c| Arc::clone(&c.controls))
    }

    pub fn master_controls(&self) -> Arc<MasterControls> {
        Arc::clone(&self.master_controls)
    }

    pub fn channel_count(&self) -> usize {
        self.channels.len()
    }

    pub fn clear_all_clip_indicators(&self) {
        for ch in &self.channels {
            ch.meter.clear_clip_indicators();
        }
        self.master_meter.clear_clip_indicators();
    }

    pub fn meter_snapshot(&self) -> MixerMeterSnapshot {
        MixerMeterSnapshot {
            channels: self
                .channels
                .iter()
                .map(|c| (c.controls.id.clone(), c.meter.snapshot()))
                .collect(),
            master: self.master_meter.snapshot(),
            limiter_enabled: self.master_controls.is_limiter_enabled(),
            limiter_gain_reduction_db: self.master_controls.limiter_gain_reduction_db(),
        }
    }

    /// Mix `channel_inputs` (each slice is interleaved stereo `f32` of identical length) into
    /// `master_out` (same length). Runs in unbounded 32-bit float headroom, updates all meters,
    /// continuously shadow-primes the lookahead limiter, and crossfades clicklessly on toggle.
    ///
    /// Strictly zero heap allocations and zero locks.
    pub fn process_block(&mut self, channel_inputs: &[&[f32]], master_out: &mut [f32]) {
        self.process_block_internal(channel_inputs, None, master_out, true);
    }

    /// Mix `channel_inputs` into `master_out` with an optional post-fader stereo overlay (such as
    /// the idle `-12 dBFS` OBS L -> R check pulse), updating `master_meter` strictly once per tick.
    ///
    /// Strictly zero heap allocations and zero locks.
    pub fn process_block_with_overlay(
        &mut self,
        channel_inputs: &[&[f32]],
        master_overlay: Option<&[f32]>,
        master_out: &mut [f32],
    ) {
        self.process_block_internal(channel_inputs, master_overlay, master_out, true);
    }

    /// Same as [`Self::process_block_with_overlay`], but defers `master_meter` update so callers
    /// that apply broadcast auto-ducking and On-Air voice injection can call
    /// [`Self::finalize_master_meter`] once on the final broadcast buffer.
    pub fn process_block_pre_broadcast(
        &mut self,
        channel_inputs: &[&[f32]],
        master_overlay: Option<&[f32]>,
        master_out: &mut [f32],
    ) {
        self.process_block_internal(channel_inputs, master_overlay, master_out, false);
    }

    /// Finalize master stereo VU / peak / clip metering on the finished broadcast output buffer
    /// (called strictly once per audio tick after [`Self::process_block_pre_broadcast`]).
    pub fn finalize_master_meter(&mut self, master_out: &[f32]) {
        self.master_meter.process_stereo(master_out);
    }

    fn process_block_internal(
        &mut self,
        channel_inputs: &[&[f32]],
        master_overlay: Option<&[f32]>,
        master_out: &mut [f32],
        meter_master: bool,
    ) {
        let frames = master_out.len() / 2;
        if frames == 0 {
            return;
        }
        master_out.fill(0.0);

        let any_solo = self.channels.iter().any(|c| c.controls.is_solo());
        let smooth = self.smooth_coeff;

        for (idx, ch) in self.channels.iter_mut().enumerate() {
            let input = match channel_inputs.get(idx) {
                Some(slice) if slice.len() >= frames * 2 => *slice,
                _ => continue,
            };

            // Pre-fader input metering so DJs always see incoming signal even when muted
            ch.meter.process_stereo(&input[..frames * 2]);

            let active = if any_solo {
                ch.controls.is_solo()
            } else {
                !ch.controls.is_muted()
            };
            let base_gain = if active { ch.controls.gain_linear() } else { 0.0 };
            let pan = ch.controls.pan();
            // Constant-balance stereo attenuation
            let target_l = base_gain * (1.0 - pan.max(0.0));
            let target_r = base_gain * (1.0 + pan.min(0.0));

            for f in 0..frames {
                ch.smoothed_gain_l += smooth * (target_l - ch.smoothed_gain_l);
                ch.smoothed_gain_r += smooth * (target_r - ch.smoothed_gain_r);
                let l = input[f * 2];
                let r = input[f * 2 + 1];
                if l.is_finite() {
                    master_out[f * 2] += l * ch.smoothed_gain_l;
                }
                if r.is_finite() {
                    master_out[f * 2 + 1] += r * ch.smoothed_gain_r;
                }
            }
        }

        // Apply smoothed master fader & master mute
        let target_master = if self.master_controls.is_muted() {
            0.0
        } else {
            self.master_controls.gain_linear()
        };
        let limiter_on = self.master_controls.is_limiter_enabled();
        let ceiling = self.limiter.ceiling_linear();
        let mut min_gr = 1.0f32;

        for f in 0..frames {
            self.smoothed_master_gain += smooth * (target_master - self.smoothed_master_gain);
            let dry_l = master_out[f * 2] * self.smoothed_master_gain;
            let dry_r = master_out[f * 2 + 1] * self.smoothed_master_gain;

            // Continuously shadow-prime the lookahead limiter so toggling ON never emits a silence hole
            let (wet_l, wet_r, gr) = self.limiter.process_frame(dry_l, dry_r);

            if limiter_on {
                self.limiter_wet_mix = (self.limiter_wet_mix + self.limiter_xfade_step).min(1.0);
                if gr < min_gr {
                    min_gr = gr;
                }
            } else {
                self.limiter_wet_mix = (self.limiter_wet_mix - self.limiter_xfade_step).max(0.0);
            }

            if self.limiter_wet_mix <= 0.0 {
                // Limiter OFF: exact 0-latency sample-for-sample dry sum
                master_out[f * 2] = dry_l;
                master_out[f * 2 + 1] = dry_r;
            } else if self.limiter_wet_mix >= 1.0 {
                master_out[f * 2] = wet_l;
                master_out[f * 2 + 1] = wet_r;
            } else {
                // Clickless 2 ms crossfade; when turning ON, bound dry contribution to ceiling
                // so hot mixes never exceed ceiling even on sample 0 of the transition.
                let (blend_dry_l, blend_dry_r) = if limiter_on {
                    let peak = dry_l.abs().max(dry_r.abs());
                    if peak > ceiling {
                        let s = ceiling / peak;
                        (dry_l * s, dry_r * s)
                    } else {
                        (dry_l, dry_r)
                    }
                } else {
                    (dry_l, dry_r)
                };
                let w = self.limiter_wet_mix;
                let d = 1.0 - w;
                master_out[f * 2] = blend_dry_l * d + wet_l * w;
                master_out[f * 2 + 1] = blend_dry_r * d + wet_r * w;
            }
        }

        if let Some(overlay) = master_overlay {
            let n = (frames * 2).min(overlay.len());
            for i in 0..n {
                let s = overlay[i];
                if s.is_finite() {
                    master_out[i] = (master_out[i] + s).clamp(-1.0, 1.0);
                }
            }
        }

        if limiter_on {
            self.limiter.record_block_min_gr(min_gr);
            self.master_controls
                .store_limiter_gr_db(self.limiter.gain_reduction_db());
        } else {
            self.master_controls.store_limiter_gr_db(0.0);
        }

        // Post-fader / post-limiter / post-overlay master stereo metering & clip detection (strictly once/tick)
        if meter_master {
            self.master_meter.process_stereo(&master_out[..frames * 2]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_two_djs_accurately_and_respects_mute_and_solo() {
        let mut mixer = MasterMixer::new_two_dj();
        let dj1 = vec![0.4f32; 4096];
        let dj2 = vec![0.3f32; 4096];
        let mut master = vec![0.0f32; 4096];

        // Normal sum: 0.4 + 0.3 = 0.7
        mixer.process_block(&[&dj1, &dj2], &mut master);
        assert!((master[4000] - 0.7).abs() < 1e-4);

        // Mute DJ 2 -> smoothly ramps to 0.4 without clicks
        mixer.channel_controls(1).unwrap().set_muted(true);
        mixer.process_block(&[&dj1, &dj2], &mut master);
        assert!((master[4000] - 0.4).abs() < 1e-3);

        // Solo DJ 2 (overrides mute on soloed channel and silences DJ 1) -> 0.3
        mixer.channel_controls(1).unwrap().set_solo(true);
        mixer.process_block(&[&dj1, &dj2], &mut master);
        assert!((master[4000] - 0.3).abs() < 1e-3);
    }

    #[test]
    fn opt_in_limiter_prevents_clipping_clicklessly_and_handles_nan() {
        let mut mixer = MasterMixer::new_two_dj();
        let dj1 = vec![0.8f32; 2048];
        let dj2 = vec![0.8f32; 2048]; // sum = 1.6 (+4.08 dBFS)
        let mut master = vec![0.0f32; 2048];

        // Limiter OFF: unclipped 32-bit float sum = 1.6, clip indicator MUST trigger!
        mixer.process_block(&[&dj1, &dj2], &mut master);
        assert!((master[2000] - 1.6).abs() < 1e-4);
        assert!(mixer.meter_snapshot().master.clip_left);

        // Enable opt-in limiter (-0.3 dBFS ≈ 0.96605 linear)
        mixer.clear_all_clip_indicators();
        mixer.master_controls().set_limiter_enabled(true);
        mixer.process_block(&[&dj1, &dj2], &mut master);
        // Shadow-primed limiter must NOT output a zero silence hole on sample 0
        assert!(
            master[0].abs() > 0.5,
            "shadow-primed limiter toggle dropped to silence on sample 0: {}",
            master[0]
        );
        let max_sample = master.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
        assert!(
            max_sample <= 0.97,
            "limiter failed to clamp hot dual-DJ sum: max={}",
            max_sample
        );
        let snap = mixer.meter_snapshot();
        assert!(!snap.master.clip_left);
        assert!(snap.limiter_gain_reduction_db < -3.0);

        // Feed NaN/Inf burst -> output and limiter state must stay finite!
        let bad = vec![f32::NAN; 512];
        let mut out_bad = vec![0.0f32; 512];
        mixer.process_block(&[&bad, &bad], &mut out_bad);
        assert!(out_bad.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn with_controls_binds_shared_atomic_controls() {
        let c0 = ChannelControls::new("dj1", -6.0206);
        let c1 = ChannelControls::new("dj2", 0.0);
        let m = MasterControls::new();
        let mut mixer = MasterMixer::with_controls(vec![Arc::clone(&c0), Arc::clone(&c1)], Arc::clone(&m));
        let a = vec![0.6f32; 512];
        let b = vec![0.2f32; 512];
        let mut out = vec![0.0f32; 512];
        mixer.process_block(&[&a, &b], &mut out);
        assert!((out[500] - 0.5).abs() < 1e-2);
    }

    #[test]
    fn process_block_with_overlay_sums_and_meters_in_single_pass() {
        let mut mixer = MasterMixer::new_two_dj();
        let silence = vec![0.0f32; 512];
        let mut overlay = vec![0.0f32; 512];
        for f in 0..256 {
            overlay[f * 2] = 0.25; // Left-only -12 dBFS pulse
            overlay[f * 2 + 1] = 0.0;
        }
        let mut out = vec![0.0f32; 512];
        mixer.process_block_with_overlay(&[&silence, &silence], Some(&overlay), &mut out);
        assert!((out[100] - 0.25).abs() < 1e-5);
        assert!(out[101].abs() < 1e-6);
        let snap = mixer.meter_snapshot();
        assert!(!snap.master.silent);
        assert!(snap.master.peak_left_db > -13.0 && snap.master.peak_left_db < -11.0);
        assert!(snap.master.peak_right_db < -60.0);
    }
}
