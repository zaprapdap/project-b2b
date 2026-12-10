// SPDX-License-Identifier: GPL-3.0-or-later
//! Optional, Audio-Independent Musical Synchronization Engine (Section 10).
//!
//! Includes:
//! 1. NTP-style WAN relative clock-offset & RTT estimator with minimum-RTT outlier rejection
//! 2. Shared musical timeline supporting Master / Follower / Off roles, tempo ramps, stop/restart
//! 3. Real-time onset-flux autocorrelation BPM & beat-phase detector for DJ software without APIs

use b2b_audio_protocol::INTERNAL_SAMPLE_RATE;
use b2b_sync_protocol::{
    PlaybackState, SyncMessage, SyncProvenance, SyncRole, SyncTimelineSnapshot,
};
use std::collections::VecDeque;

#[derive(Debug, Clone, Copy)]
struct ClockSample {
    rtt_us: u64,
    /// `offset_us = remote_time - local_time`
    offset_us: i64,
}

/// Sliding-window minimum-RTT WAN clock offset estimator (rejects asymmetric congestion spikes).
#[derive(Debug, Clone)]
pub struct ClockOffsetEstimator {
    samples: VecDeque<ClockSample>,
    max_window: usize,
    estimated_offset_us: i64,
    min_rtt_us: u64,
    clock_quality: f32,
}

impl ClockOffsetEstimator {
    pub fn new() -> Self {
        Self {
            samples: VecDeque::with_capacity(16),
            max_window: 16,
            estimated_offset_us: 0,
            min_rtt_us: 0,
            clock_quality: 0.0,
        }
    }

    /// Record a completed 4-timestamp NTP exchange `(t1_local_tx, t2_remote_rx, t3_remote_tx, t4_local_rx)`.
    pub fn record_pong(&mut self, t1: u64, t2: u64, t3: u64, t4: u64) {
        let total = t4.saturating_sub(t1);
        let remote_proc = t3.saturating_sub(t2);
        let rtt = total.saturating_sub(remote_proc);
        let offset = ((t2 as i128 - t1 as i128) + (t3 as i128 - t4 as i128)) / 2;

        if self.samples.len() >= self.max_window {
            self.samples.pop_front();
        }
        self.samples.push_back(ClockSample {
            rtt_us: rtt,
            offset_us: offset as i64,
        });
        self.recompute();
    }

    fn recompute(&mut self) {
        if self.samples.is_empty() {
            return;
        }
        let mut sorted: Vec<ClockSample> = self.samples.iter().copied().collect();
        sorted.sort_by_key(|s| s.rtt_us);
        // Take the lowest-RTT quartile (minimum queuing asymmetry) and average its offsets
        let keep = (sorted.len() / 4).max(1);
        let sum_off: i128 = sorted[..keep].iter().map(|s| s.offset_us as i128).sum();
        self.estimated_offset_us = (sum_off / keep as i128) as i64;
        self.min_rtt_us = sorted[0].rtt_us;

        // Compute jitter dispersion among lowest half to score clock lock quality (0..1)
        let half = (sorted.len() / 2).max(1);
        let spread_us = sorted[half - 1].rtt_us.saturating_sub(sorted[0].rtt_us) as f32;
        let sample_factor = (self.samples.len() as f32 / 6.0).min(1.0);
        let jitter_penalty = (spread_us / 40_000.0).min(0.8);
        self.clock_quality = (sample_factor * (1.0 - jitter_penalty)).clamp(0.0, 1.0);
    }

    /// Estimated `remote_time_us - local_time_us`.
    pub fn offset_us(&self) -> i64 {
        self.estimated_offset_us
    }

    pub fn min_rtt_ms(&self) -> f32 {
        self.min_rtt_us as f32 / 1000.0
    }

    pub fn clock_quality(&self) -> f32 {
        self.clock_quality
    }
}

impl Default for ClockOffsetEstimator {
    fn default() -> Self {
        Self::new()
    }
}

/// Main Sync Engine coordinating optional Master/Follower WAN musical timeline synchronization.
#[derive(Debug, Clone)]
pub struct SyncEngine {
    role: SyncRole,
    clock: ClockOffsetEstimator,
    next_ping_seq: u32,
    local_state: SyncTimelineSnapshot,
    remote_state: Option<SyncTimelineSnapshot>,
    followed_bpm: f64,
    follow_tempo_enabled: bool,
}

impl SyncEngine {
    pub fn new(role: SyncRole) -> Self {
        Self {
            role,
            clock: ClockOffsetEstimator::new(),
            next_ping_seq: 1,
            local_state: SyncTimelineSnapshot::default(),
            remote_state: None,
            followed_bpm: 0.0,
            follow_tempo_enabled: false,
        }
    }

    pub fn set_role(&mut self, role: SyncRole) {
        self.role = role;
    }

    pub fn role(&self) -> SyncRole {
        self.role
    }

    pub fn set_tempo_following(&mut self, enabled: bool) {
        self.follow_tempo_enabled = enabled;
    }

    pub fn is_tempo_following(&self) -> bool {
        self.follow_tempo_enabled
    }

    pub fn clock_estimator(&self) -> &ClockOffsetEstimator {
        &self.clock
    }

    /// Update local DJ's musical timeline from an adapter (Mixxx, OS2L, Link, or AudioAnalysis).
    pub fn update_local_timeline(&mut self, mut snapshot: SyncTimelineSnapshot) {
        snapshot.clock_quality = self.clock.clock_quality();
        self.local_state = snapshot;
    }

    /// Create an outbound clock-sync ping (returns `None` when sync is `Off`).
    pub fn create_clock_ping(&mut self, now_local_us: u64) -> Option<SyncMessage> {
        if self.role == SyncRole::Off {
            return None;
        }
        let seq = self.next_ping_seq;
        self.next_ping_seq = self.next_ping_seq.wrapping_add(1);
        Some(SyncMessage::ClockPing {
            seq,
            t1_local_us: now_local_us,
        })
    }

    /// Build an outbound timeline update when acting as Master (or reporting local BPM).
    pub fn create_timeline_update(&self) -> Option<SyncMessage> {
        if self.role == SyncRole::Off {
            return None;
        }
        Some(SyncMessage::Timeline(self.local_state))
    }

    /// Handle an incoming [`SyncMessage`] from the remote peer, returning an optional immediate reply (Pong).
    pub fn handle_incoming(&mut self, msg: SyncMessage, now_local_us: u64) -> Option<SyncMessage> {
        if self.role == SyncRole::Off {
            return None;
        }
        match msg {
            SyncMessage::ClockPing { seq, t1_local_us } => Some(SyncMessage::ClockPong {
                seq,
                t1_local_us,
                t2_remote_rx_us: now_local_us,
                t3_remote_tx_us: now_local_us,
            }),
            SyncMessage::ClockPong {
                t1_local_us,
                t2_remote_rx_us,
                t3_remote_tx_us,
                ..
            } => {
                self.clock
                    .record_pong(t1_local_us, t2_remote_rx_us, t3_remote_tx_us, now_local_us);
                None
            }
            SyncMessage::Timeline(mut snap) => {
                snap.clock_quality = self.clock.clock_quality();
                if self.role == SyncRole::Follower && self.follow_tempo_enabled && snap.bpm > 40.0 {
                    // Smooth tempo following without harsh jumps
                    if self.followed_bpm <= 0.0 || (snap.bpm - self.followed_bpm).abs() > 8.0 {
                        self.followed_bpm = snap.bpm;
                    } else {
                        self.followed_bpm = self.followed_bpm * 0.7 + snap.bpm * 0.3;
                    }
                }
                self.remote_state = Some(snap);
                None
            }
        }
    }

    /// Project the shared musical timeline to `now_local_us`, compensating for relative WAN
    /// clock offset so both DJs see aligned beat phases and bar counts!
    pub fn projected_shared_timeline(&self, now_local_us: u64) -> SyncTimelineSnapshot {
        match self.role {
            SyncRole::Off => SyncTimelineSnapshot::default(),
            SyncRole::Master => advance_timeline(self.local_state, now_local_us, 0),
            SyncRole::Follower => match self.remote_state {
                Some(remote) => {
                    let mut proj = advance_timeline(remote, now_local_us, self.clock.offset_us());
                    proj.clock_quality = self.clock.clock_quality();
                    proj.confidence = (remote.confidence * (0.4 + 0.6 * proj.clock_quality))
                        .clamp(0.0, 1.0);
                    proj
                }
                None => SyncTimelineSnapshot::default(),
            },
        }
    }

    pub fn followed_bpm(&self) -> f64 {
        self.followed_bpm
    }
}

fn advance_timeline(
    base: SyncTimelineSnapshot,
    now_local_us: u64,
    remote_minus_local_us: i64,
) -> SyncTimelineSnapshot {
    if base.playback_state != PlaybackState::Playing || base.bpm <= 20.0 {
        return base;
    }
    let now_in_source_clock = (now_local_us as i128) + (remote_minus_local_us as i128);
    let elapsed_us = now_in_source_clock - (base.source_timestamp_us as i128);
    let elapsed_sec = (elapsed_us as f64) * 1e-6;
    let beats_elapsed = elapsed_sec * (base.bpm / 60.0);

    let new_phase = (base.beat_phase + beats_elapsed).rem_euclid(1.0);
    let new_bar = base.bar_position.map(|bp| {
        let q = (base.quantum.max(1)) as f64;
        (bp + beats_elapsed).rem_euclid(q)
    });

    SyncTimelineSnapshot {
        beat_phase: new_phase,
        bar_position: new_bar,
        source_timestamp_us: now_local_us,
        ..base
    }
}

/// Real-time audio onset-flux autocorrelation BPM & beat-phase estimator (`SyncProvenance::AudioAnalysis`).
///
/// Works universally with ANY DJ software (Rekordbox, Serato, Traktor, VirtualDJ, vinyl/CDJs)
/// by analyzing 10 ms stereo RMS energy flux over a rolling 6-second window.
pub struct AudioBpmDetector {
    hop_frames: usize, // 480 frames = 10 ms @ 48 kHz (100 Hz envelope rate)
    accum_sq: f64,
    accum_count: usize,
    prev_energy: f64,
    flux_ring: VecDeque<f64>,
    max_flux_len: usize,
    estimated_bpm: f64,
    confidence: f32,
    beat_phase: f64,
    total_hops: u64,
}

impl AudioBpmDetector {
    pub fn new() -> Self {
        Self {
            hop_frames: INTERNAL_SAMPLE_RATE as usize / 100, // 480 frames = 10 ms
            accum_sq: 0.0,
            accum_count: 0,
            prev_energy: 0.0,
            flux_ring: VecDeque::with_capacity(600),
            max_flux_len: 600, // 6 seconds at 100 Hz
            estimated_bpm: 0.0,
            confidence: 0.0,
            beat_phase: 0.0,
            total_hops: 0,
        }
    }

    /// Feed interleaved stereo 48 kHz `f32` audio samples.
    pub fn push_stereo(&mut self, interleaved: &[f32]) {
        let frames = interleaved.len() / 2;
        for f in 0..frames {
            let mono = 0.5 * (interleaved[f * 2] as f64 + interleaved[f * 2 + 1] as f64);
            self.accum_sq += mono * mono;
            self.accum_count += 1;
            if self.accum_count >= self.hop_frames {
                let rms = (self.accum_sq / self.accum_count as f64).sqrt();
                let flux = (rms - self.prev_energy).max(0.0);
                self.prev_energy = rms;
                self.accum_sq = 0.0;
                self.accum_count = 0;

                if self.flux_ring.len() >= self.max_flux_len {
                    self.flux_ring.pop_front();
                }
                self.flux_ring.push_back(flux);
                self.total_hops += 1;

                if self.estimated_bpm > 40.0 {
                    let beats_per_hop = (self.estimated_bpm / 60.0) * 0.01;
                    self.beat_phase = (self.beat_phase + beats_per_hop).rem_euclid(1.0);
                }

                // Recompute autocorrelation every 250 ms (25 hops) once >= 3 s collected
                if self.flux_ring.len() >= 300 && (self.total_hops % 25) == 0 {
                    self.recompute_bpm();
                }
            }
        }
    }

    fn recompute_bpm(&mut self) {
        let data: Vec<f64> = self.flux_ring.iter().copied().collect();
        let n = data.len();
        let mean = data.iter().sum::<f64>() / n as f64;
        if mean < 1e-4 {
            self.confidence = 0.0;
            return;
        }

        // Search lags corresponding to 85..=175 BPM at 100 Hz envelope rate:
        // lag = round(6000 / bpm) -> lag 34 (~176 BPM) .. lag 71 (~84.5 BPM)
        let mut best_lag = 0usize;
        let mut best_score = 0.0f64;
        let mut avg_score = 0.0f64;
        let mut count = 0usize;

        for lag in 34..=71 {
            let mut sum = 0.0f64;
            let len = n - lag;
            for i in 0..len {
                sum += (data[i] - mean).max(0.0) * (data[i + lag] - mean).max(0.0);
            }
            let score = sum / len as f64;
            avg_score += score;
            count += 1;
            if score > best_score {
                best_score = score;
                best_lag = lag;
            }
        }

        if best_lag == 0 || count == 0 || best_score <= 1e-9 {
            self.confidence = 0.0;
            return;
        }
        avg_score /= count as f64;
        let peak_ratio = (best_score / avg_score.max(1e-9)).min(6.0);
        let bpm = 6000.0 / (best_lag as f64);
        self.estimated_bpm = bpm;
        self.confidence = ((peak_ratio - 1.2) / 3.5).clamp(0.0, 0.95) as f32;
    }

    pub fn snapshot(&self, now_local_us: u64) -> SyncTimelineSnapshot {
        if self.estimated_bpm <= 40.0 || self.confidence < 0.15 {
            return SyncTimelineSnapshot {
                provenance: SyncProvenance::Unavailable,
                source_timestamp_us: now_local_us,
                ..SyncTimelineSnapshot::default()
            };
        }
        SyncTimelineSnapshot {
            bpm: self.estimated_bpm,
            beat_phase: self.beat_phase,
            bar_position: None,
            quantum: 4,
            playback_state: PlaybackState::Playing,
            source_timestamp_us: now_local_us,
            clock_quality: 1.0,
            confidence: self.confidence,
            provenance: SyncProvenance::AudioAnalysis,
        }
    }
}

impl Default for AudioBpmDetector {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    #[test]
    fn clock_offset_and_projected_beat_phase_converge_across_wan_skew() {
        let mut master = SyncEngine::new(SyncRole::Master);
        let mut follower = SyncEngine::new(SyncRole::Follower);
        follower.set_tempo_following(true);

        // Simulate Master clock ahead of Follower clock by +5,000,000 us (5 seconds)
        // with 30 ms symmetric RTT (15 ms one-way) plus occasional congestion spike
        let clock_skew: i64 = 5_000_000;
        for step in 0..8u64 {
            let t1_follower = 1_000_000 + step * 200_000;
            let ping = follower.create_clock_ping(t1_follower).unwrap();
            let one_way = if step == 3 { 90_000 } else { 15_000 }; // spike on step 3
            let t2_master = ((t1_follower + one_way) as i64 + clock_skew) as u64;
            let pong = master.handle_incoming(ping, t2_master).unwrap();
            let t4_follower = t1_follower + one_way * 2;
            follower.handle_incoming(pong, t4_follower);
        }

        let est = follower.clock_estimator().offset_us();
        assert!(
            (est - clock_skew).abs() < 2_000,
            "clock offset error too high: est={} expected={}",
            est,
            clock_skew
        );
        assert!(follower.clock_estimator().clock_quality() > 0.7);

        // Master is playing at 120.0 BPM (0.5 s per beat) with beat_phase=0.0 at master t=8_000_000
        master.update_local_timeline(SyncTimelineSnapshot {
            bpm: 120.0,
            beat_phase: 0.0,
            bar_position: Some(0.0),
            quantum: 4,
            playback_state: PlaybackState::Playing,
            source_timestamp_us: 8_000_000,
            clock_quality: 1.0,
            confidence: 0.99,
            provenance: SyncProvenance::DirectAppApi,
        });
        let tl_msg = master.create_timeline_update().unwrap();
        follower.handle_incoming(tl_msg, 3_015_000);

        // At follower local time 3_250_000 -> master time 8_250_000 (+250 ms = +0.5 beat at 120 BPM!)
        let proj = follower.projected_shared_timeline(3_250_000);
        assert!((proj.bpm - 120.0).abs() < 1e-6);
        assert!(
            (proj.beat_phase - 0.5).abs() < 0.02,
            "projected beat phase off: {}",
            proj.beat_phase
        );
        assert!((follower.followed_bpm() - 120.0).abs() < 1e-6);
    }

    #[test]
    fn audio_bpm_detector_estimates_125_bpm_four_on_the_floor_kick() {
        let mut det = AudioBpmDetector::new();
        // Synthesize 5 seconds of 125 BPM (0.48 s per beat = 23,040 frames) kick pulses
        let beat_frames = 23_040usize;
        let total_frames = 48_000 * 5;
        let mut pcm = vec![0.0f32; total_frames * 2];
        for i in 0..total_frames {
            let pos = i % beat_frames;
            let env = if pos < 3600 {
                (-(pos as f32) / 900.0).exp()
            } else {
                0.0
            };
            let s = env * 0.8 * (TAU * 60.0 * (pos as f32) / 48_000.0).sin();
            pcm[2 * i] = s;
            pcm[2 * i + 1] = s;
        }
        det.push_stereo(&pcm);
        let snap = det.snapshot(5_000_000);
        assert_eq!(snap.provenance, SyncProvenance::AudioAnalysis);
        assert!(
            (snap.bpm - 125.0).abs() < 3.0,
            "expected ~125 BPM, detected {:.2} BPM (conf={:.2})",
            snap.bpm,
            snap.confidence
        );
    }
}
