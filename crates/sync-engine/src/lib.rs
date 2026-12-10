// SPDX-License-Identifier: GPL-3.0-or-later
//! Optional, Audio-Independent Musical Synchronization Engine (Section 10).
//!
//! Includes:
//! 1. NTP-style WAN relative clock-offset & RTT estimator with minimum-RTT outlier rejection
//! 2. Shared musical timeline supporting Master / Follower / Off roles, tempo ramps, stop/restart
//! 3. Real-time onset-flux autocorrelation BPM & beat-phase detector for DJ software without APIs

use b2b_audio_protocol::INTERNAL_SAMPLE_RATE;
use b2b_sync_protocol::{
    PlaybackState, SyncMessage, SyncMode, SyncProvenance, SyncRole, SyncTimelineSnapshot,
};
use std::collections::VecDeque;

/// Deadband suppressing local Ableton Link echo when reading back our own committed BPM.
pub const LINK_ECHO_DEADBAND_BPM: f64 = 0.02;
/// Outbound Fluid Beatgrid micro-jitter deadband on Tempo Lead.
pub const FLUID_BEATGRID_DEADBAND_BPM: f64 = 0.03;
/// Threshold beyond which a Follower's local BPM change is treated as an intentional fader move.
pub const LOCAL_OVERRIDE_THRESHOLD_BPM: f64 = 0.15;
/// Sustained duration (300 ms) before pausing remote forcing on local pitch-fader override.
pub const LOCAL_OVERRIDE_HOLD_US: u64 = 300_000;
/// Minimum interval (1.5 s) between phase-alignment nudges in `BpmAndBeatPhase` mode.
pub const PHASE_ALIGN_MIN_INTERVAL_US: u64 = 1_500_000;

/// Directive emitted by [`SyncEngine::evaluate_local_link_observation`] for the off-audio Ableton Link worker.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LocalLinkDirective {
    /// No local Link write required (e.g. Sync is Off, Acting as Tempo Lead, or no remote BPM yet).
    None,
    /// Apply smoothed remote BPM (and optional beat/bar phase when `sync_mode == BpmAndBeatPhase`).
    ApplyRemote {
        bpm: f64,
        beat_phase: f64,
        bar_position: Option<f64>,
        quantum: u8,
        sync_mode: SyncMode,
        allow_phase_nudge: bool,
    },
    /// Follower manually moved their local deck's pitch fader; forcing is paused until user re-locks or takes lead.
    OverridePaused { local_bpm: f64 },
}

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
    sync_mode: SyncMode,
    is_host: bool,
    clock: ClockOffsetEstimator,
    next_ping_seq: u32,
    handoff_seq: u64,
    last_sent_handoff: Option<SyncMessage>,
    pending_handoff_retransmits: u8,
    local_state: SyncTimelineSnapshot,
    smoothed_master_bpm: f64,
    last_published_bpm: f64,
    remote_state: Option<SyncTimelineSnapshot>,
    followed_bpm: f64,
    follow_tempo_enabled: bool,
    // Anti-ping-pong & gentle local pitch-fader override tracking (Follower -> Local Link)
    last_committed_link_bpm: Option<f64>,
    last_phase_nudge_us: Option<u64>,
    local_override_since_us: Option<u64>,
    local_override_bpm: Option<f64>,
    override_paused: bool,
}

impl SyncEngine {
    pub fn new(role: SyncRole) -> Self {
        Self {
            role,
            sync_mode: SyncMode::BpmOnly,
            is_host: true,
            clock: ClockOffsetEstimator::new(),
            next_ping_seq: 1,
            handoff_seq: 0,
            last_sent_handoff: None,
            pending_handoff_retransmits: 0,
            local_state: SyncTimelineSnapshot::default(),
            smoothed_master_bpm: 0.0,
            last_published_bpm: 0.0,
            remote_state: None,
            followed_bpm: 0.0,
            follow_tempo_enabled: true,
            last_committed_link_bpm: None,
            last_phase_nudge_us: None,
            local_override_since_us: None,
            local_override_bpm: None,
            override_paused: false,
        }
    }

    /// Configure whether this booth is the session Host (deterministic tie-breaker for simultaneous handoffs).
    pub fn set_is_host(&mut self, is_host: bool) {
        self.is_host = is_host;
    }

    fn transition_role(&mut self, new_role: SyncRole) {
        self.role = new_role;
        self.clear_override_state();
        match new_role {
            SyncRole::Follower => {
                // Clear stale remote state so returning to Follower never slams decks to an old BPM (H2)
                self.remote_state = None;
                self.followed_bpm = 0.0;
                self.follow_tempo_enabled = true;
            }
            SyncRole::Master => {
                // Clear stale local state so becoming Master waits for fresh local Link/API BPM (H2)
                self.local_state = SyncTimelineSnapshot::default();
                self.smoothed_master_bpm = 0.0;
                self.last_published_bpm = 0.0;
            }
            SyncRole::Off => {
                self.remote_state = None;
                self.followed_bpm = 0.0;
                self.pending_handoff_retransmits = 0;
            }
        }
    }

    pub fn set_role(&mut self, role: SyncRole) {
        if self.role != role {
            self.transition_role(role);
        }
    }

    pub fn role(&self) -> SyncRole {
        self.role
    }

    pub fn set_sync_mode(&mut self, mode: SyncMode) {
        self.sync_mode = mode;
        if mode == SyncMode::BpmAndBeatPhase {
            // Allow an immediate initial phase alignment once opted in
            self.last_phase_nudge_us = None;
        }
    }

    pub fn sync_mode(&self) -> SyncMode {
        self.sync_mode
    }

    pub fn set_tempo_following(&mut self, enabled: bool) {
        self.follow_tempo_enabled = enabled;
        if enabled {
            self.clear_override_state();
        }
    }

    pub fn is_tempo_following(&self) -> bool {
        self.follow_tempo_enabled
    }

    pub fn is_override_paused(&self) -> bool {
        self.override_paused
    }

    pub fn local_override_bpm(&self) -> Option<f64> {
        self.local_override_bpm
    }

    pub fn relock_to_partner(&mut self) {
        self.clear_override_state();
        if let Some(remote) = self.remote_state {
            if remote.bpm > 40.0 {
                self.followed_bpm = remote.bpm;
            }
        }
    }

    /// Reset local Ableton Link echo/override memory (called when Link peer count drops to 0
    /// or transitions 0 -> >=1 so a newly connected DJ app adopts partner BPM cleanly — H1).
    pub fn reset_local_link_echo_state(&mut self) {
        self.clear_override_state();
    }

    /// Clear stale Master local timeline when local Link disconnects and audio is silent (M2).
    pub fn clear_local_timeline(&mut self) {
        self.local_state = SyncTimelineSnapshot::default();
        self.smoothed_master_bpm = 0.0;
        self.last_published_bpm = 0.0;
    }

    fn clear_override_state(&mut self) {
        self.last_committed_link_bpm = None;
        self.last_phase_nudge_us = None;
        self.local_override_since_us = None;
        self.local_override_bpm = None;
        self.override_paused = false;
    }

    /// 1-click "Take Tempo Lead": transitions this booth to `Master` and emits a WAN handoff message
    /// asking the remote booth (if Sync is active) to switch smoothly to `Follower`.
    pub fn take_tempo_lead(&mut self) -> SyncMessage {
        self.handoff_seq = self.handoff_seq.saturating_add(1);
        self.transition_role(SyncRole::Master);
        let msg = SyncMessage::RoleHandoff {
            sender_role: SyncRole::Master,
            handoff_seq: self.handoff_seq,
        };
        self.last_sent_handoff = Some(msg.clone());
        self.pending_handoff_retransmits = 2;
        msg
    }

    /// 1-click "Pass Tempo Lead": transitions this booth to `Follower` and asks the remote booth
    /// (if Sync is active) to promote cleanly to `Master`.
    pub fn pass_tempo_lead(&mut self) -> SyncMessage {
        self.handoff_seq = self.handoff_seq.saturating_add(1);
        self.transition_role(SyncRole::Follower);
        let msg = SyncMessage::RoleHandoff {
            sender_role: SyncRole::Follower,
            handoff_seq: self.handoff_seq,
        };
        self.last_sent_handoff = Some(msg.clone());
        self.pending_handoff_retransmits = 2;
        msg
    }

    /// Drain one idempotent `RoleHandoff` retransmission (survives unreliable UDP/DTLS packet loss — H3).
    pub fn take_pending_handoff_retransmit(&mut self) -> Option<SyncMessage> {
        if self.pending_handoff_retransmits == 0 {
            return None;
        }
        self.pending_handoff_retransmits -= 1;
        self.last_sent_handoff.clone()
    }

    pub fn clock_estimator(&self) -> &ClockOffsetEstimator {
        &self.clock
    }

    /// Update local DJ's musical timeline from an adapter (Mixxx, OS2L, Ableton Link, or AudioAnalysis).
    ///
    /// Applies gentle Fluid Beatgrid micro-jitter dampening (`±0.03 BPM` deadband for tiny drift,
    /// immediate tracking for intentional pitch-fader ramps >= 0.15 BPM) so remote decks never warble.
    pub fn update_local_timeline(&mut self, mut snapshot: SyncTimelineSnapshot) {
        snapshot.clock_quality = self.clock.clock_quality();
        if snapshot.bpm >= 40.0 && snapshot.bpm <= 260.0 {
            if self.smoothed_master_bpm <= 0.0
                || (snapshot.bpm - self.smoothed_master_bpm).abs() >= LOCAL_OVERRIDE_THRESHOLD_BPM
            {
                // Immediate response to initial lock or intentional pitch-fader ramp
                self.smoothed_master_bpm = snapshot.bpm;
            } else if (snapshot.bpm - self.smoothed_master_bpm).abs() >= FLUID_BEATGRID_DEADBAND_BPM
            {
                // Gentle smoothing for small live-drummer / Fluid Beatgrid fluctuations
                self.smoothed_master_bpm = self.smoothed_master_bpm * 0.65 + snapshot.bpm * 0.35;
            }
            snapshot.bpm = self.smoothed_master_bpm;
        } else {
            self.smoothed_master_bpm = 0.0;
        }
        self.local_state = snapshot;
    }

    /// Returns `true` if Master tempo changed significantly enough since last publish to send an
    /// immediate out-of-cycle timeline update (e.g. live pitch-fader ride).
    pub fn has_significant_master_tempo_change(&self) -> bool {
        if self.role != SyncRole::Master || self.local_state.bpm <= 40.0 {
            return false;
        }
        (self.local_state.bpm - self.last_published_bpm).abs() >= 0.05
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

    /// Build an outbound timeline update strictly when acting as Tempo Lead (`Master`) with a valid BPM.
    /// Enforces one-way WAN authority (anti-ping-pong): `Follower`, `Off`, and unseeded `Master` never emit.
    pub fn create_timeline_update(&mut self) -> Option<SyncMessage> {
        if self.role != SyncRole::Master || self.local_state.bpm <= 40.0 {
            return None;
        }
        self.last_published_bpm = self.local_state.bpm;
        Some(SyncMessage::Timeline(self.local_state))
    }

    /// Handle an incoming [`SyncMessage`] from the remote peer, returning an optional immediate reply (Pong).
    pub fn handle_incoming(&mut self, msg: SyncMessage, now_local_us: u64) -> Option<SyncMessage> {
        // Always track `handoff_seq` even while Sync is `Off` so re-enabling Sync never lags behind (H3)
        if let SyncMessage::RoleHandoff {
            sender_role,
            handoff_seq,
        } = msg
        {
            if self.role == SyncRole::Off {
                self.handoff_seq = self.handoff_seq.max(handoff_seq);
                return None;
            }
            if handoff_seq < self.handoff_seq {
                return None;
            }
            if handoff_seq == self.handoff_seq {
                // Simultaneous click tie-breaker: Host wins Take Lead, Host accepts Pass Lead (H3)
                if self.role != sender_role {
                    return None;
                }
                match sender_role {
                    SyncRole::Master if !self.is_host => {
                        self.pending_handoff_retransmits = 0;
                        self.transition_role(SyncRole::Follower);
                    }
                    SyncRole::Follower if self.is_host => {
                        self.pending_handoff_retransmits = 0;
                        self.transition_role(SyncRole::Master);
                    }
                    _ => {}
                }
                return None;
            }
            self.handoff_seq = handoff_seq;
            self.pending_handoff_retransmits = 0;
            match sender_role {
                SyncRole::Master => {
                    // Remote claimed Tempo Lead -> transition gracefully to Follower
                    self.transition_role(SyncRole::Follower);
                }
                SyncRole::Follower => {
                    // Remote passed Tempo Lead -> promote cleanly to Master
                    self.transition_role(SyncRole::Master);
                }
                SyncRole::Off => {}
            }
            return None;
        }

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
                    // Master already applies Fluid Beatgrid smoothing; adopt directly to avoid multi-second drag (M1)
                    self.followed_bpm = snap.bpm;
                }
                self.remote_state = Some(snap);
                None
            }
            SyncMessage::RoleHandoff { .. } => None,
        }
    }

    /// Evaluate a local Ableton Link observation on the off-audio Link worker thread.
    ///
    /// Implements:
    /// - Strict one-way WAN authority (only `Follower` applies remote tempo to local Link)
    /// - Echo suppression deadband (`±0.02 BPM`) around our own last committed BPM
    /// - Gentle local override detection (`> 0.15 BPM` sustained for `>= 300 ms`) so moving a physical
    ///   pitch fader pauses remote forcing cleanly instead of yanking the DJ's deck back mid-mix
    pub fn evaluate_local_link_observation(
        &mut self,
        local_bpm: f64,
        now_local_us: u64,
    ) -> LocalLinkDirective {
        if self.role != SyncRole::Follower || !self.follow_tempo_enabled {
            return LocalLinkDirective::None;
        }
        let target_bpm = if self.followed_bpm > 40.0 {
            self.followed_bpm
        } else if let Some(remote) = self.remote_state {
            remote.bpm
        } else {
            0.0
        };
        if !(40.0..=260.0).contains(&target_bpm) {
            return LocalLinkDirective::None;
        }

        // If already paused by an intentional local pitch-fader override, keep paused until re-locked
        if self.override_paused {
            self.local_override_bpm = Some(local_bpm);
            return LocalLinkDirective::OverridePaused { local_bpm };
        }

        // Check whether a local DJ app intentionally changed tempo away from what we last committed
        if let Some(last_committed) = self.last_committed_link_bpm {
            let delta_from_committed = (local_bpm - last_committed).abs();
            let delta_from_target = (local_bpm - target_bpm).abs();
            if delta_from_committed > LINK_ECHO_DEADBAND_BPM
                && delta_from_target > LOCAL_OVERRIDE_THRESHOLD_BPM
            {
                let since = *self.local_override_since_us.get_or_insert(now_local_us);
                if now_local_us.saturating_sub(since) >= LOCAL_OVERRIDE_HOLD_US {
                    self.override_paused = true;
                    self.local_override_bpm = Some(local_bpm);
                    return LocalLinkDirective::OverridePaused { local_bpm };
                }
                // Wait out the 300 ms hold window without fighting the fader
                return LocalLinkDirective::None;
            } else {
                self.local_override_since_us = None;
            }
        }

        let proj = self.projected_shared_timeline(now_local_us);
        let allow_phase_nudge = self.sync_mode == SyncMode::BpmAndBeatPhase
            && proj.clock_quality >= 0.35
            && self
                .last_phase_nudge_us
                .map(|prev| now_local_us.saturating_sub(prev) >= PHASE_ALIGN_MIN_INTERVAL_US)
                .unwrap_or(true);

        LocalLinkDirective::ApplyRemote {
            bpm: target_bpm,
            beat_phase: proj.beat_phase,
            bar_position: proj.bar_position,
            quantum: proj.quantum.max(1),
            sync_mode: self.sync_mode,
            allow_phase_nudge,
        }
    }

    /// Record that the Link worker committed `committed_bpm` (and optionally nudged beat phase).
    pub fn mark_link_committed(
        &mut self,
        committed_bpm: f64,
        phase_nudged: bool,
        now_local_us: u64,
    ) {
        self.last_committed_link_bpm = Some(committed_bpm);
        if phase_nudged {
            self.last_phase_nudge_us = Some(now_local_us);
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
    flux_scratch: Vec<f64>,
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
            flux_scratch: Vec::with_capacity(600),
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
        self.flux_scratch.clear();
        self.flux_scratch.extend(self.flux_ring.iter().copied());
        let data = &self.flux_scratch;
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

    #[test]
    fn anti_ping_pong_local_override_and_relock() {
        let mut follower = SyncEngine::new(SyncRole::Follower);
        // Follower must strictly NEVER emit WAN timeline updates
        assert!(follower.create_timeline_update().is_none());

        follower.handle_incoming(
            SyncMessage::Timeline(SyncTimelineSnapshot {
                bpm: 126.0,
                beat_phase: 0.25,
                bar_position: Some(1.25),
                quantum: 4,
                playback_state: PlaybackState::Playing,
                source_timestamp_us: 1_000_000,
                clock_quality: 0.9,
                confidence: 0.96,
                provenance: SyncProvenance::LocalLinkBridge,
            }),
            1_000_000,
        );

        // First observation applies remote BPM cleanly
        let d1 = follower.evaluate_local_link_observation(120.0, 1_050_000);
        match d1 {
            LocalLinkDirective::ApplyRemote { bpm, sync_mode, .. } => {
                assert!((bpm - 126.0).abs() < 1e-6);
                assert_eq!(sync_mode, SyncMode::BpmOnly);
                follower.mark_link_committed(bpm, false, 1_050_000);
            }
            other => panic!("expected ApplyRemote, got {:?}", other),
        }

        // Local echo within ±0.02 BPM does NOT trigger override
        let d2 = follower.evaluate_local_link_observation(126.01, 1_100_000);
        assert!(matches!(d2, LocalLinkDirective::ApplyRemote { .. }));

        // Follower intentionally moves local pitch fader to 128.0 BPM -> holds 300 ms, then pauses
        let d3 = follower.evaluate_local_link_observation(128.0, 1_200_000);
        assert_eq!(d3, LocalLinkDirective::None);
        let d4 = follower.evaluate_local_link_observation(128.0, 1_550_000);
        assert_eq!(d4, LocalLinkDirective::OverridePaused { local_bpm: 128.0 });
        assert!(follower.is_override_paused());

        // Re-lock resumes remote following immediately
        follower.relock_to_partner();
        assert!(!follower.is_override_paused());
        let d5 = follower.evaluate_local_link_observation(128.0, 1_600_000);
        assert!(matches!(d5, LocalLinkDirective::ApplyRemote { .. }));
    }

    #[test]
    fn fluid_beatgrid_dampening_and_intentional_ramp_tracking() {
        let mut master = SyncEngine::new(SyncRole::Master);
        let mk = |bpm: f64, ts: u64| SyncTimelineSnapshot {
            bpm,
            beat_phase: 0.0,
            bar_position: Some(0.0),
            quantum: 4,
            playback_state: PlaybackState::Playing,
            source_timestamp_us: ts,
            clock_quality: 1.0,
            confidence: 0.96,
            provenance: SyncProvenance::LocalLinkBridge,
        };

        master.update_local_timeline(mk(124.00, 100_000));
        let _ = master.create_timeline_update();

        // Micro-jitter within ±0.03 BPM is ignored cleanly
        master.update_local_timeline(mk(124.02, 150_000));
        assert!(!master.has_significant_master_tempo_change());
        assert!((master.projected_shared_timeline(150_000).bpm - 124.00).abs() < 1e-6);

        // Intentional pitch-fader ramp >= 0.15 BPM tracks immediately
        master.update_local_timeline(mk(126.50, 200_000));
        assert!(master.has_significant_master_tempo_change());
        assert!((master.projected_shared_timeline(200_000).bpm - 126.50).abs() < 1e-6);
    }

    #[test]
    fn one_click_tempo_lead_handoff_clears_stale_bpm_and_breaks_ties() {
        let mut host = SyncEngine::new(SyncRole::Master);
        host.set_is_host(true);
        let mut guest = SyncEngine::new(SyncRole::Follower);
        guest.set_is_host(false);
        let mut dj_off = SyncEngine::new(SyncRole::Off);
        dj_off.set_is_host(false);

        // Guest initially follows 124 BPM
        guest.handle_incoming(
            SyncMessage::Timeline(SyncTimelineSnapshot {
                bpm: 124.0,
                beat_phase: 0.0,
                bar_position: Some(0.0),
                quantum: 4,
                playback_state: PlaybackState::Playing,
                source_timestamp_us: 100_000,
                clock_quality: 1.0,
                confidence: 0.96,
                provenance: SyncProvenance::LocalLinkBridge,
            }),
            100_000,
        );
        assert!((guest.followed_bpm() - 124.0).abs() < 1e-6);

        // Guest takes lead (Master) -> unseeded local_state must NOT publish 0.0 BPM (H2)
        let msg = guest.take_tempo_lead();
        assert_eq!(guest.role(), SyncRole::Master);
        assert!(guest.create_timeline_update().is_none());
        assert!(guest.take_pending_handoff_retransmit().is_some());

        host.handle_incoming(msg.clone(), 500_000);
        assert_eq!(host.role(), SyncRole::Follower);
        assert!(host.is_tempo_following());

        // Off user stays Off AND tracks handoff_seq so re-enabling Sync works on first click (H3)
        dj_off.handle_incoming(msg, 500_000);
        assert_eq!(dj_off.role(), SyncRole::Off);
        dj_off.set_role(SyncRole::Follower);
        let off_claim = dj_off.take_tempo_lead();
        if let SyncMessage::RoleHandoff { handoff_seq, .. } = off_claim {
            assert_eq!(handoff_seq, 2);
        } else {
            panic!("expected RoleHandoff");
        }

        // Guest passes lead back -> stale 124 BPM must be cleared so Follower never slams back (H2)
        let pass_msg = guest.pass_tempo_lead();
        assert_eq!(guest.role(), SyncRole::Follower);
        assert_eq!(guest.followed_bpm(), 0.0);
        assert_eq!(
            guest.evaluate_local_link_observation(130.0, 550_000),
            LocalLinkDirective::None
        );
        host.handle_incoming(pass_msg, 600_000);
        assert_eq!(host.role(), SyncRole::Master);

        // Simultaneous "Take Tempo Lead" tie at equal handoff_seq: Host wins, Guest yields (H3)
        let m_host = host.take_tempo_lead();
        let m_guest = guest.take_tempo_lead();
        host.handle_incoming(m_guest, 700_000);
        guest.handle_incoming(m_host, 700_000);
        assert_eq!(host.role(), SyncRole::Master);
        assert_eq!(guest.role(), SyncRole::Follower);
    }
}
