// SPDX-License-Identifier: GPL-3.0-or-later
//! Real-time, zero-allocation DJ Booth Talkback & On-Air Broadcast Mic DSP and lock-free controls.
//!
//! Strictly isolated from DJ music channels:
//! - DJ stereo music is NEVER passed through voice filtering, noise gates, or AGC.
//! - The optional Booth Mic channel receives smart mono downmix (so 1-ch XLR Ch-1 interfaces
//!   don't lose 6 dB), an 80 Hz bass-cut high-pass filter, an optional 3-preset smooth RMS
//!   noise gate (bypassed when holding Push-to-Talk), 5 ms click-free gain smoothing, and a
//!   gentle -1 dBFS safety peak ceiling.
//! - [`MusicAutoDucker`] smoothly dips the Master Broadcast music bed by -6 dB only while an
//!   On-Air mic is actively speaking, restoring full music level smoothly when speech ends.

use b2b_audio_protocol::{INTERNAL_SAMPLE_RATE, METER_FLOOR_DBFS};
use std::f32::consts::TAU;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::Arc;

#[inline]
fn db_to_linear(db: f32) -> f32 {
    if db <= -90.0 {
        0.0
    } else {
        10.0f32.powf(db / 20.0)
    }
}

#[inline]
fn linear_to_db(lin: f32) -> f32 {
    if lin <= 1e-5 {
        METER_FLOOR_DBFS
    } else {
        (20.0 * lin.log10()).max(METER_FLOOR_DBFS)
    }
}

/// Microphone activation mode (always resets to `Muted` on launch & session connect!).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum TalkbackMode {
    /// Mic completely closed; zero voice packets transmitted.
    Muted = 0,
    /// Transmits only while Push-to-Talk button or focus-safe hotkey is held.
    PushToTalk = 1,
    /// Hands-free talking gated by the 3-preset smooth RMS noise gate.
    OpenMic = 2,
}

impl TalkbackMode {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::PushToTalk,
            2 => Self::OpenMic,
            _ => Self::Muted,
        }
    }

    pub fn from_str_name(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "muted" | "off" => Some(Self::Muted),
            "push_to_talk" | "ptt" => Some(Self::PushToTalk),
            "open_mic" | "open" => Some(Self::OpenMic),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Muted => "muted",
            Self::PushToTalk => "push_to_talk",
            Self::OpenMic => "open_mic",
        }
    }
}

/// Simple DJ-friendly 3-preset noise gate threshold for Open Mic mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum NoiseGatePreset {
    /// Quiet home studio (-52 dBFS)
    QuietRoom = 0,
    /// Typical DJ booth (-42 dBFS — default)
    Booth = 1,
    /// Loud club / speakers nearby (-32 dBFS)
    LoudClub = 2,
}

impl NoiseGatePreset {
    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::QuietRoom,
            2 => Self::LoudClub,
            _ => Self::Booth,
        }
    }

    pub fn from_str_name(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "quiet_room" | "quiet" => Some(Self::QuietRoom),
            "booth" | "default" => Some(Self::Booth),
            "loud_club" | "loud" => Some(Self::LoudClub),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::QuietRoom => "quiet_room",
            Self::Booth => "booth",
            Self::LoudClub => "loud_club",
        }
    }

    pub const fn threshold_db(self) -> f32 {
        match self {
            Self::QuietRoom => -52.0,
            Self::Booth => -42.0,
            Self::LoudClub => -32.0,
        }
    }
}

/// Lock-free atomic control & live telemetry state for DJ Booth Talkback and On-Air Broadcast Mic.
pub struct TalkbackControls {
    mode: AtomicU8,
    ptt_active: AtomicBool,
    on_air: AtomicBool,
    allow_partner_on_air: AtomicBool,
    ducking_enabled: AtomicBool,
    gate_preset: AtomicU8,
    mic_gain_db_bits: AtomicU32,
    partner_voice_gain_db_bits: AtomicU32,
    partner_voice_muted: AtomicBool,
    same_device_blocked: AtomicBool,

    // Live real-time telemetry (updated on audio thread, read lock-free by UI snapshot)
    local_speaking: AtomicBool,
    local_level_db_bits: AtomicU32,
    partner_speaking: AtomicBool,
    partner_on_air_active: AtomicBool,
    partner_level_db_bits: AtomicU32,
    ducking_gr_db_bits: AtomicU32,
}

impl TalkbackControls {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            mode: AtomicU8::new(TalkbackMode::Muted as u8),
            ptt_active: AtomicBool::new(false),
            on_air: AtomicBool::new(false),
            // Host safety default: partner mic stays Booth Intercom Only until Host enables On-Air
            allow_partner_on_air: AtomicBool::new(false),
            ducking_enabled: AtomicBool::new(true),
            gate_preset: AtomicU8::new(NoiseGatePreset::Booth as u8),
            mic_gain_db_bits: AtomicU32::new(0.0f32.to_bits()),
            partner_voice_gain_db_bits: AtomicU32::new(0.0f32.to_bits()),
            partner_voice_muted: AtomicBool::new(false),
            same_device_blocked: AtomicBool::new(false),
            local_speaking: AtomicBool::new(false),
            local_level_db_bits: AtomicU32::new(METER_FLOOR_DBFS.to_bits()),
            partner_speaking: AtomicBool::new(false),
            partner_on_air_active: AtomicBool::new(false),
            partner_level_db_bits: AtomicU32::new(METER_FLOOR_DBFS.to_bits()),
            ducking_gr_db_bits: AtomicU32::new(0.0f32.to_bits()),
        })
    }

    /// Safety reset applied on launch, session start, disconnect, and USB mic unplug.
    pub fn reset_live_safety(&self) {
        self.mode.store(TalkbackMode::Muted as u8, Ordering::Release);
        self.ptt_active.store(false, Ordering::Release);
        self.on_air.store(false, Ordering::Release);
        self.local_speaking.store(false, Ordering::Release);
    }

    /// 1-click panic mute (e.g. clicking the red ON AIR topbar pill).
    pub fn panic_mute(&self) {
        self.reset_live_safety();
    }

    pub fn mode(&self) -> TalkbackMode {
        TalkbackMode::from_u8(self.mode.load(Ordering::Relaxed))
    }

    pub fn set_mode(&self, mode: TalkbackMode) {
        self.mode.store(mode as u8, Ordering::Release);
        // Always clear PTT on every mode transition so a stale press can never auto-key the mic
        self.ptt_active.store(false, Ordering::Release);
    }

    pub fn is_ptt_active(&self) -> bool {
        self.ptt_active.load(Ordering::Relaxed)
    }

    pub fn set_ptt_active(&self, active: bool) {
        if active && self.mode() != TalkbackMode::PushToTalk {
            self.ptt_active.store(false, Ordering::Release);
        } else {
            self.ptt_active.store(active, Ordering::Release);
        }
    }

    pub fn is_on_air(&self) -> bool {
        self.on_air.load(Ordering::Relaxed)
    }

    pub fn set_on_air(&self, on_air: bool) {
        self.on_air.store(on_air, Ordering::Release);
    }

    pub fn is_allow_partner_on_air(&self) -> bool {
        self.allow_partner_on_air.load(Ordering::Relaxed)
    }

    pub fn set_allow_partner_on_air(&self, allow: bool) {
        self.allow_partner_on_air.store(allow, Ordering::Release);
    }

    pub fn is_ducking_enabled(&self) -> bool {
        self.ducking_enabled.load(Ordering::Relaxed)
    }

    pub fn set_ducking_enabled(&self, enabled: bool) {
        self.ducking_enabled.store(enabled, Ordering::Release);
    }

    pub fn gate_preset(&self) -> NoiseGatePreset {
        NoiseGatePreset::from_u8(self.gate_preset.load(Ordering::Relaxed))
    }

    pub fn set_gate_preset(&self, preset: NoiseGatePreset) {
        self.gate_preset.store(preset as u8, Ordering::Release);
    }

    pub fn mic_gain_db(&self) -> f32 {
        f32::from_bits(self.mic_gain_db_bits.load(Ordering::Relaxed))
    }

    pub fn mic_gain_linear(&self) -> f32 {
        db_to_linear(self.mic_gain_db())
    }

    pub fn set_mic_gain_db(&self, db: f32) {
        let clamped = if db.is_finite() {
            db.clamp(-24.0, 18.0)
        } else {
            0.0
        };
        self.mic_gain_db_bits
            .store(clamped.to_bits(), Ordering::Relaxed);
    }

    pub fn partner_voice_gain_db(&self) -> f32 {
        f32::from_bits(self.partner_voice_gain_db_bits.load(Ordering::Relaxed))
    }

    pub fn partner_voice_gain_linear(&self) -> f32 {
        if self.is_partner_voice_muted() {
            0.0
        } else {
            db_to_linear(self.partner_voice_gain_db())
        }
    }

    pub fn set_partner_voice_gain_db(&self, db: f32) {
        let clamped = if db.is_finite() {
            db.clamp(-60.0, 12.0)
        } else {
            0.0
        };
        self.partner_voice_gain_db_bits
            .store(clamped.to_bits(), Ordering::Relaxed);
    }

    pub fn is_partner_voice_muted(&self) -> bool {
        self.partner_voice_muted.load(Ordering::Relaxed)
    }

    pub fn set_partner_voice_muted(&self, muted: bool) {
        self.partner_voice_muted.store(muted, Ordering::Release);
    }

    pub fn is_same_device_blocked(&self) -> bool {
        self.same_device_blocked.load(Ordering::Relaxed)
    }

    pub fn set_same_device_blocked(&self, blocked: bool) {
        self.same_device_blocked.store(blocked, Ordering::Release);
    }

    /// Returns `true` when the local mic is armed and allowed to pass audio (not muted, not blocked).
    pub fn is_local_mic_open(&self) -> bool {
        if self.is_same_device_blocked() {
            return false;
        }
        match self.mode() {
            TalkbackMode::Muted => false,
            TalkbackMode::PushToTalk => self.is_ptt_active(),
            TalkbackMode::OpenMic => true,
        }
    }

    pub fn is_local_speaking(&self) -> bool {
        self.local_speaking.load(Ordering::Relaxed)
    }

    pub fn set_local_telemetry(&self, speaking: bool, level_db: f32) {
        self.local_speaking.store(speaking, Ordering::Relaxed);
        self.local_level_db_bits
            .store(level_db.to_bits(), Ordering::Relaxed);
    }

    pub fn local_level_db(&self) -> f32 {
        f32::from_bits(self.local_level_db_bits.load(Ordering::Relaxed))
    }

    pub fn is_partner_speaking(&self) -> bool {
        self.partner_speaking.load(Ordering::Relaxed)
    }

    pub fn is_partner_on_air_active(&self) -> bool {
        self.partner_on_air_active.load(Ordering::Relaxed)
    }

    pub fn partner_level_db(&self) -> f32 {
        f32::from_bits(self.partner_level_db_bits.load(Ordering::Relaxed))
    }

    pub fn set_partner_telemetry(&self, speaking: bool, on_air: bool, level_db: f32) {
        self.partner_speaking.store(speaking, Ordering::Relaxed);
        self.partner_on_air_active.store(on_air, Ordering::Relaxed);
        self.partner_level_db_bits
            .store(level_db.to_bits(), Ordering::Relaxed);
    }

    pub fn ducking_gain_reduction_db(&self) -> f32 {
        f32::from_bits(self.ducking_gr_db_bits.load(Ordering::Relaxed))
    }

    pub fn set_ducking_gain_reduction_db(&self, gr_db: f32) {
        self.ducking_gr_db_bits
            .store(gr_db.to_bits(), Ordering::Relaxed);
    }
}

/// Soft-knee broadcast safety limiter for post-mixer On-Air voice + music summing.
/// Keeps signals below `-0.9 dBFS` (`0.90`) bit-transparent and smoothly compresses peaks
/// toward `±0.99` so simultaneous On-Air speech over loud tracks never produces harsh hard-clipping.
#[inline]
pub fn soft_limit_broadcast_sample(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    const KNEE: f32 = 0.90;
    const CEIL: f32 = 0.99;
    let ax = x.abs();
    if ax <= KNEE {
        x
    } else {
        let excess = ax - KNEE;
        let headroom = CEIL - KNEE;
        let shaped = KNEE + headroom * (excess / (excess + headroom));
        x.signum() * shaped.min(CEIL)
    }
}

/// Zero-allocation real-time microphone conditioning chain strictly for the Booth Mic channel:
/// 1. Smoothed smart stereo-to-mono fold (handles 1-channel XLR Ch-1 interfaces without -6 dB loss
///    or mid-word step clicks).
/// 2. 1st-order 80 Hz high-pass rumble filter (removes booth subwoofer & mic stand thumps).
/// 3. Smooth RMS noise gate (active in `OpenMic` mode, held closed while `Muted` so switching to
///    `OpenMic` never blasts room bleed, bypassed when `PushToTalk` is held).
/// 4. 5 ms click-free gain ramp + soft -1 dBFS safety peak limiter.
pub struct VoiceConditioner {
    hpf_alpha: f32,
    hpf_prev_x: f32,
    hpf_prev_y: f32,
    gate_gain: f32,
    gate_hold_samples: usize,
    gate_attack_coeff: f32,
    gate_release_coeff: f32,
    gain_smooth_coeff: f32,
    fold_smooth_coeff: f32,
    cur_w_l: f32,
    cur_w_r: f32,
    cur_gain: f32,
    cur_open_gain: f32,
}

impl VoiceConditioner {
    pub fn new() -> Self {
        let sr = INTERNAL_SAMPLE_RATE as f32;
        // 1st-order RC high-pass at 80 Hz: alpha = 1 / (1 + 2*pi*fc/fs)
        let rc_dt = 1.0 / (TAU * 80.0 / sr + 1.0);
        Self {
            hpf_alpha: rc_dt,
            hpf_prev_x: 0.0,
            hpf_prev_y: 0.0,
            gate_gain: 0.0,
            gate_hold_samples: 0,
            gate_attack_coeff: 1.0 - (-1.0 / (0.004 * sr)).exp(),
            gate_release_coeff: 1.0 - (-1.0 / (0.140 * sr)).exp(),
            gain_smooth_coeff: 1.0 - (-1.0 / (0.005 * sr)).exp(),
            fold_smooth_coeff: 1.0 - (-1.0 / (0.025 * sr)).exp(),
            cur_w_l: 0.5,
            cur_w_r: 0.5,
            cur_gain: 1.0,
            cur_open_gain: 0.0,
        }
    }

    /// Clear transient filter, noise-gate, and ramp envelopes (call on mic unplug or idle↔session swap).
    pub fn reset(&mut self) {
        self.hpf_prev_x = 0.0;
        self.hpf_prev_y = 0.0;
        self.gate_gain = 0.0;
        self.gate_hold_samples = 0;
        self.cur_w_l = 0.5;
        self.cur_w_r = 0.5;
        self.cur_open_gain = 0.0;
    }

    /// Process interleaved stereo capture `in_stereo` (length `2 * out_mono.len()`) into conditioned
    /// 48 kHz mono `out_mono`. Returns `(voice_active, level_db)` and updates zero heap memory.
    pub fn process_stereo_to_mono(
        &mut self,
        in_stereo: &[f32],
        out_mono: &mut [f32],
        controls: &TalkbackControls,
    ) -> (bool, f32) {
        let frames = out_mono.len().min(in_stereo.len() / 2);
        if frames == 0 {
            return (false, METER_FLOOR_DBFS);
        }

        // Smart mono fold with smooth per-sample weight ramping: if right channel is effectively
        // silent (1-ch XLR Ch-1 interface), smoothly ramp toward Left; if Left is silent, ramp
        // toward Right; otherwise smoothly blend 0.5*(L+R) without step clicks.
        let mut l_sq = 0.0f32;
        let mut r_sq = 0.0f32;
        for f in 0..frames {
            let l = in_stereo[f * 2];
            let r = in_stereo[f * 2 + 1];
            if l.is_finite() {
                l_sq += l * l;
            }
            if r.is_finite() {
                r_sq += r * r;
            }
        }
        let inv_n = 1.0 / (frames as f32);
        let l_rms = (l_sq * inv_n).sqrt();
        let r_rms = (r_sq * inv_n).sqrt();
        let (target_w_l, target_w_r) = if l_rms > 1e-4 && r_rms < l_rms * 0.02 {
            (1.0f32, 0.0f32)
        } else if r_rms > 1e-4 && l_rms < r_rms * 0.02 {
            (0.0f32, 1.0f32)
        } else if l_rms <= 1e-4 && r_rms <= 1e-4 {
            // Hold current fold weights during silence so noise floor doesn't flap weights
            (self.cur_w_l, self.cur_w_r)
        } else {
            (0.5f32, 0.5f32)
        };

        let is_open = controls.is_local_mic_open();
        let mode = controls.mode();
        let target_gain = controls.mic_gain_linear();
        let gate_thresh_lin = db_to_linear(controls.gate_preset().threshold_db());
        let gate_close_lin = gate_thresh_lin * 0.65; // ~3.7 dB hysteresis prevents chatter
        let hold_len = (INTERNAL_SAMPLE_RATE as usize) / 5; // 200 ms hold

        // Measure post-HPF block RMS so noise gate ignores sub-80 Hz rumble!
        let mut post_hpf_sq = 0.0f32;
        for f in 0..frames {
            self.cur_w_l += self.fold_smooth_coeff * (target_w_l - self.cur_w_l);
            self.cur_w_r += self.fold_smooth_coeff * (target_w_r - self.cur_w_r);
            let l = in_stereo[f * 2];
            let r = in_stereo[f * 2 + 1];
            let raw = (if l.is_finite() { l } else { 0.0 }) * self.cur_w_l
                + (if r.is_finite() { r } else { 0.0 }) * self.cur_w_r;
            let y = self.hpf_alpha * (self.hpf_prev_y + raw - self.hpf_prev_x);
            self.hpf_prev_x = raw;
            self.hpf_prev_y = y;
            out_mono[f] = y;
            post_hpf_sq += y * y;
        }
        let hpf_rms = (post_hpf_sq * inv_n).sqrt();

        // Noise gate target:
        // - `Muted`: hold gate closed (0.0) so switching Muted -> OpenMic never blasts ~0.5 s of room noise!
        // - `PushToTalk`: bypass gate (1.0) so the very first syllable when holding PTT never clips.
        // - `OpenMic`: smooth threshold + hold + hysteresis.
        let gate_should_open = match mode {
            TalkbackMode::Muted => {
                self.gate_hold_samples = 0;
                false
            }
            TalkbackMode::PushToTalk => true,
            TalkbackMode::OpenMic => {
                if hpf_rms >= gate_thresh_lin {
                    self.gate_hold_samples = hold_len;
                    true
                } else if self.gate_hold_samples > 0 {
                    self.gate_hold_samples = self.gate_hold_samples.saturating_sub(frames);
                    true
                } else {
                    hpf_rms >= gate_close_lin && self.gate_gain > 0.5
                }
            }
        };
        let target_gate = if gate_should_open { 1.0f32 } else { 0.0f32 };
        let target_open = if is_open { 1.0f32 } else { 0.0f32 };

        let mut out_sq = 0.0f32;
        let ceiling = 0.891_25f32; // -1.0 dBFS safety ceiling for clean broadcast speech
        for s in out_mono.iter_mut().take(frames) {
            let g_coeff = if target_gate > self.gate_gain {
                self.gate_attack_coeff
            } else {
                self.gate_release_coeff
            };
            self.gate_gain += g_coeff * (target_gate - self.gate_gain);
            self.cur_gain += self.gain_smooth_coeff * (target_gain - self.cur_gain);
            self.cur_open_gain += self.gain_smooth_coeff * (target_open - self.cur_open_gain);

            let mut v = *s * self.cur_gain * self.gate_gain * self.cur_open_gain;
            // Smooth soft-knee ceiling above -1 dBFS
            let av = v.abs();
            if av > ceiling {
                let excess = av - ceiling;
                let shaped = ceiling + (1.0 - ceiling) * (excess / (excess + (1.0 - ceiling)));
                v = v.signum() * shaped.min(0.99);
            }
            *s = v;
            out_sq += v * v;
        }

        let out_rms = (out_sq * inv_n).sqrt();
        // When safely Muted or PTT-released, report post-HPF input level so DJs can silently
        // soundcheck their mic before unmuting; when live, report post-gate output level.
        let meter_rms = if is_open {
            out_rms
        } else {
            hpf_rms * target_gain
        };
        let level_db = linear_to_db(meter_rms);
        let active = (is_open || self.cur_open_gain > 1e-3)
            && (mode == TalkbackMode::PushToTalk || self.gate_gain > 0.02)
            && out_rms > 1e-5;
        (active, level_db)
    }
}

impl Default for VoiceConditioner {
    fn default() -> Self {
        Self::new()
    }
}

/// Smooth musical broadcast auto-ducker: dips music by `-6.0 dB` (`~0.501x`) while any On-Air
/// voice is actively speaking, with ~40 ms smooth attack, ~300 ms speech hold, and ~350 ms release.
pub struct MusicAutoDucker {
    cur_gain: f32,
    hold_samples: usize,
    attack_coeff: f32,
    release_coeff: f32,
    duck_target_linear: f32,
}

impl MusicAutoDucker {
    pub fn new() -> Self {
        let sr = INTERNAL_SAMPLE_RATE as f32;
        Self {
            cur_gain: 1.0,
            hold_samples: 0,
            attack_coeff: 1.0 - (-1.0 / (0.040 * sr)).exp(),
            release_coeff: 1.0 - (-1.0 / (0.350 * sr)).exp(),
            duck_target_linear: db_to_linear(-6.0),
        }
    }

    /// Apply smooth gain ducking in-place to interleaved stereo `music_stereo`.
    /// Returns current gain reduction in dB (`<= 0.0`, e.g. `-6.0` at full duck).
    pub fn process_stereo_in_place(
        &mut self,
        music_stereo: &mut [f32],
        duck_active: bool,
    ) -> f32 {
        let frames = music_stereo.len() / 2;
        if frames == 0 {
            return 0.0;
        }
        let hold_len = (INTERNAL_SAMPLE_RATE as usize) * 3 / 10; // 300 ms hold
        let engaged = if duck_active {
            self.hold_samples = hold_len;
            true
        } else if self.hold_samples > 0 {
            self.hold_samples = self.hold_samples.saturating_sub(frames);
            true
        } else {
            false
        };
        let target = if engaged { self.duck_target_linear } else { 1.0 };
        let coeff = if target < self.cur_gain {
            self.attack_coeff
        } else {
            self.release_coeff
        };
        for f in 0..frames {
            self.cur_gain += coeff * (target - self.cur_gain);
            music_stereo[f * 2] *= self.cur_gain;
            music_stereo[f * 2 + 1] *= self.cur_gain;
        }
        if self.cur_gain >= 0.999 {
            0.0
        } else {
            20.0 * self.cur_gain.max(1e-4).log10()
        }
    }
}

impl Default for MusicAutoDucker {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_conditioner_cuts_sub_rumble_and_respects_ptt_and_xlr_ch1_fold() {
        let ctrl = TalkbackControls::new();
        // Default must ALWAYS be Muted + Private Booth Intercom!
        assert_eq!(ctrl.mode(), TalkbackMode::Muted);
        assert!(!ctrl.is_on_air());
        assert!(!ctrl.is_allow_partner_on_air());

        // Stale PTT presses while Muted must be ignored, and switching modes clears PTT
        ctrl.set_ptt_active(true);
        assert!(!ctrl.is_ptt_active());

        let mut cond = VoiceConditioner::new();
        let mut out = vec![0.0f32; 960];

        // 1. Muted: outputs strict silence even with loud mic input
        let mut loud_ch1 = vec![0.0f32; 960 * 2];
        for f in 0..960 {
            let t = f as f32 / INTERNAL_SAMPLE_RATE as f32;
            loud_ch1[f * 2] = 0.5 * (TAU * 500.0 * t).sin();
            loud_ch1[f * 2 + 1] = 0.0; // Single-channel XLR Ch-1 interface!
        }
        let (active_muted, _) = cond.process_stereo_to_mono(&loud_ch1, &mut out, &ctrl);
        assert!(!active_muted);
        assert!(out.iter().all(|s| s.abs() < 1e-6));

        // 2. Push-to-Talk held: smoothly ramps Ch-1 XLR amplitude (~0.5 peak, no -6 dB loss!)
        ctrl.set_mode(TalkbackMode::PushToTalk);
        assert!(!ctrl.is_ptt_active());
        ctrl.set_ptt_active(true);
        let mut active_ptt = false;
        for _ in 0..6 {
            let (a, _) = cond.process_stereo_to_mono(&loud_ch1, &mut out, &ctrl);
            active_ptt = a;
        }
        assert!(active_ptt);
        let peak_500 = out.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
        assert!(
            peak_500 > 0.42 && peak_500 < 0.55,
            "Ch-1 XLR fold should keep ~0.5 peak without -6 dB loss, got {}",
            peak_500
        );

        // 3. 25 Hz subwoofer rumble is strongly attenuated by 80 Hz HPF
        let mut rumble = vec![0.0f32; 960 * 2];
        for blk in 0..8 {
            for f in 0..960 {
                let t = (blk * 960 + f) as f32 / INTERNAL_SAMPLE_RATE as f32;
                let s = 0.5 * (TAU * 25.0 * t).sin();
                rumble[f * 2] = s;
                rumble[f * 2 + 1] = s;
            }
            let _ = cond.process_stereo_to_mono(&rumble, &mut out, &ctrl);
        }
        let peak_25 = out.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
        assert!(
            peak_25 < 0.20,
            "80 Hz HPF should attenuate 25 Hz booth rumble well below 0.20, got {}",
            peak_25
        );
    }

    #[test]
    fn open_mic_noise_gate_stays_closed_after_muted_period_and_opens_on_speech() {
        let ctrl = TalkbackControls::new();
        ctrl.set_gate_preset(NoiseGatePreset::Booth); // -42 dBFS (~0.0079)

        let mut cond = VoiceConditioner::new();
        let mut out = vec![0.0f32; 960];

        // Quiet room hum (-56 dBFS ≈ 0.0015)
        let mut hum = vec![0.0f32; 960 * 2];
        for f in 0..960 {
            let s = 0.0015 * (TAU * 300.0 * f as f32 / INTERNAL_SAMPLE_RATE as f32).sin();
            hum[f * 2] = s;
            hum[f * 2 + 1] = s;
        }

        // Run several ticks while Muted first (regression test: gate MUST rest closed while Muted!)
        for _ in 0..10 {
            let (active_m, _) = cond.process_stereo_to_mono(&hum, &mut out, &ctrl);
            assert!(!active_m);
        }

        // Now switch Muted -> OpenMic with only room hum: MUST stay strictly gated closed!
        ctrl.set_mode(TalkbackMode::OpenMic);
        let (active_hum, _) = cond.process_stereo_to_mono(&hum, &mut out, &ctrl);
        assert!(
            !active_hum && out.iter().all(|s| s.abs() < 1e-5),
            "Muted -> OpenMic transition must NOT blast room noise!"
        );

        // Speech (-14 dBFS ≈ 0.20) opens gate cleanly
        let mut voice = vec![0.0f32; 960 * 2];
        for f in 0..960 {
            let s = 0.20 * (TAU * 400.0 * f as f32 / INTERNAL_SAMPLE_RATE as f32).sin();
            voice[f * 2] = s;
            voice[f * 2 + 1] = s;
        }
        let (active_voice, db) = cond.process_stereo_to_mono(&voice, &mut out, &ctrl);
        assert!(active_voice && db > -25.0, "Gate must open cleanly on speech");

        // Reset clears internal envelopes cleanly
        cond.reset();
        ctrl.set_mode(TalkbackMode::Muted);
        let (active_after_reset, _) = cond.process_stereo_to_mono(&voice, &mut out, &ctrl);
        assert!(!active_after_reset);
    }

    #[test]
    fn music_auto_ducker_smoothly_dips_6db_and_recovers() {
        let mut ducker = MusicAutoDucker::new();
        let mut buf = vec![0.8f32; 960 * 2];
        let mut gr = 0.0;
        for _ in 0..15 {
            buf.fill(0.8);
            gr = ducker.process_stereo_in_place(&mut buf, true);
        }
        assert!(
            gr < -5.5 && gr > -6.3,
            "Expected ~-6.0 dB ducking reduction, got {:.2} dB",
            gr
        );
        assert!((buf[1900] - 0.401).abs() < 0.03);

        // Release after voice stops -> smoothly recovers back near 0 dB
        for _ in 0..80 {
            buf.fill(0.8);
            gr = ducker.process_stereo_in_place(&mut buf, false);
        }
        assert!(gr > -0.3, "Expected smooth recovery near 0 dB, got {:.2} dB", gr);

        // Broadcast soft-limiter stays bit-exact under knee, smooth above knee, and zero on NaN
        assert_eq!(soft_limit_broadcast_sample(0.5), 0.5);
        assert_eq!(soft_limit_broadcast_sample(f32::NAN), 0.0);
        let hot = soft_limit_broadcast_sample(2.0);
        assert!(hot > 0.90 && hot <= 0.99);
    }
}
