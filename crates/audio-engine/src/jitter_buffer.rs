// SPDX-License-Identifier: GPL-3.0-or-later
//! Adaptive RFC 3550 sequence-reordering jitter buffer for Opus RTP frames.
//!
//! Supports out-of-order packet reassembly, wrap-around `u16` sequence numbers,
//! in-band FEC lookahead recovery, Opus PLC triggers on missing packets,
//! adaptive target depth under jitter/loss, and full health telemetry.

use b2b_audio_protocol::{AudioBufferHealth, AudioProfileConfig};
use std::collections::BTreeMap;

/// Sequence-number ordering helper with RFC 3550 16-bit wrap-around semantics.
#[inline]
pub fn seq_diff(a: u16, b: u16) -> i32 {
    a.wrapping_sub(b) as i16 as i32
}

#[derive(Debug, Clone)]
pub struct BufferedPacket {
    pub seq: u16,
    pub rtp_timestamp: u32,
    pub payload: Vec<u8>,
    pub arrival_us: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JitterPop {
    /// Exact next packet arrived cleanly.
    Packet(Vec<u8>),
    /// Expected packet is missing, but packet `seq + 1` is already buffered so
    /// Opus can recover the lost frame via in-band FEC (`decode_fec = true`).
    RecoverWithFec(Vec<u8>),
    /// Expected packet is missing and no FEC lookahead is available: invoke Opus PLC.
    ConcealLoss,
    /// Buffer is still pre-filling (initial buffering or post-underrun re-buffering).
    Buffering,
}

pub struct AdaptiveJitterBuffer {
    frame_duration_ms: f32,
    min_depth_ms: f32,
    max_depth_ms: f32,
    target_depth_ms: f32,
    jitter_estimate_ms: f32,
    last_arrival_us: Option<u64>,
    last_rtp_ts: Option<u32>,
    next_play_seq: Option<u16>,
    primed: bool,
    consecutive_misses: u32,
    queue: BTreeMap<i64, BufferedPacket>,
    seq_base: Option<u16>,
    extended_cycle: i64,
    health: AudioBufferHealth,
}

impl AdaptiveJitterBuffer {
    pub fn new(cfg: AudioProfileConfig) -> Self {
        Self {
            frame_duration_ms: cfg.frame_size.duration_ms(),
            min_depth_ms: cfg.jitter_min_ms as f32,
            max_depth_ms: cfg.jitter_max_ms as f32,
            target_depth_ms: cfg.jitter_target_ms as f32,
            jitter_estimate_ms: 0.0,
            last_arrival_us: None,
            last_rtp_ts: None,
            next_play_seq: None,
            primed: false,
            consecutive_misses: 0,
            queue: BTreeMap::new(),
            seq_base: None,
            extended_cycle: 0,
            health: AudioBufferHealth {
                target_depth_ms: cfg.jitter_target_ms as f32,
                ..AudioBufferHealth::default()
            },
        }
    }

    pub fn update_profile(&mut self, cfg: AudioProfileConfig) {
        self.frame_duration_ms = cfg.frame_size.duration_ms();
        self.min_depth_ms = cfg.jitter_min_ms as f32;
        self.max_depth_ms = cfg.jitter_max_ms as f32;
        self.target_depth_ms = self
            .target_depth_ms
            .clamp(self.min_depth_ms, self.max_depth_ms);
        self.health.target_depth_ms = self.target_depth_ms;
    }

    fn extend_seq(&mut self, seq: u16) -> i64 {
        match self.seq_base {
            None => {
                self.seq_base = Some(seq);
                seq as i64
            }
            Some(base) => {
                let delta = seq_diff(seq, base) as i64;
                if delta > 16_384 {
                    self.extended_cycle += 65_536;
                    self.seq_base = Some(seq);
                }
                let ref_seq = self.seq_base.unwrap();
                self.extended_cycle + (ref_seq as i64) + seq_diff(seq, ref_seq) as i64
            }
        }
    }

    /// Push a received Opus RTP packet into the jitter buffer.
    pub fn push(&mut self, seq: u16, rtp_timestamp: u32, payload: Vec<u8>, arrival_us: u64) {
        // Update RFC 3550 §A.8 interarrival jitter estimate.
        if let (Some(prev_arr), Some(prev_ts)) = (self.last_arrival_us, self.last_rtp_ts) {
            let arrival_diff_ms = (arrival_us.saturating_sub(prev_arr)) as f32 / 1000.0;
            let ts_diff_ms = (rtp_timestamp.wrapping_sub(prev_ts) as i32) as f32 / 48.0;
            let d = (arrival_diff_ms - ts_diff_ms).abs();
            self.jitter_estimate_ms += (d - self.jitter_estimate_ms) / 16.0;

            // Adapt target jitter depth smoothly: target ≈ max(min, 2.5 * jitter + 1 frame)
            let desired = (2.5 * self.jitter_estimate_ms + self.frame_duration_ms)
                .clamp(self.min_depth_ms, self.max_depth_ms);
            if desired > self.target_depth_ms {
                self.target_depth_ms = self.target_depth_ms * 0.7 + desired * 0.3;
            } else {
                self.target_depth_ms = self.target_depth_ms * 0.98 + desired * 0.02;
            }
            self.health.target_depth_ms = self.target_depth_ms;
        }
        self.last_arrival_us = Some(arrival_us);
        self.last_rtp_ts = Some(rtp_timestamp);

        if let Some(next_seq) = self.next_play_seq {
            if seq_diff(seq, next_seq) < 0 {
                self.health.late_packets_dropped += 1;
                return;
            }
        }

        let ext = self.extend_seq(seq);
        self.queue.insert(
            ext,
            BufferedPacket {
                seq,
                rtp_timestamp,
                payload,
                arrival_us,
            },
        );

        // Enforce maximum buffer ceiling (overrun protection)
        let max_packets = ((self.max_depth_ms / self.frame_duration_ms).ceil() as usize).max(4) + 2;
        while self.queue.len() > max_packets {
            if let Some((&oldest_key, _)) = self.queue.iter().next() {
                self.queue.remove(&oldest_key);
                self.health.overrun_count += 1;
                if let Some((_, next_pkt)) = self.queue.iter().next() {
                    self.next_play_seq = Some(next_pkt.seq);
                }
            }
        }

        self.health.current_depth_ms = self.queue.len() as f32 * self.frame_duration_ms;
    }

    /// Pop the next frame due for playout.
    pub fn pop_next(&mut self) -> JitterPop {
        let target_packets = ((self.target_depth_ms / self.frame_duration_ms).ceil() as usize).max(1);

        if !self.primed {
            if self.queue.len() < target_packets {
                self.health.current_depth_ms = self.queue.len() as f32 * self.frame_duration_ms;
                return JitterPop::Buffering;
            }
            self.primed = true;
            if let Some((_, first)) = self.queue.iter().next() {
                self.next_play_seq = Some(first.seq);
            }
        }

        let expected = match self.next_play_seq {
            Some(s) => s,
            None => return JitterPop::Buffering,
        };

        // Find exact match for expected sequence
        let exact_key = self
            .queue
            .iter()
            .find(|(_, p)| p.seq == expected)
            .map(|(&k, _)| k);

        if let Some(k) = exact_key {
            let pkt = self.queue.remove(&k).unwrap();
            self.next_play_seq = Some(expected.wrapping_add(1));
            self.consecutive_misses = 0;
            self.health.current_depth_ms = self.queue.len() as f32 * self.frame_duration_ms;
            return JitterPop::Packet(pkt.payload);
        }

        // Check if seq + 1 is present so Opus can use in-band FEC to recover `expected`
        let next_expected = expected.wrapping_add(1);
        let fec_payload = self
            .queue
            .values()
            .find(|p| p.seq == next_expected)
            .map(|p| p.payload.clone());

        self.next_play_seq = Some(next_expected);
        self.consecutive_misses += 1;
        self.health.underrun_count += 1;

        // Expand target depth slightly upon loss/underrun to protect audio continuity
        self.target_depth_ms =
            (self.target_depth_ms + self.frame_duration_ms * 0.5).min(self.max_depth_ms);
        self.health.target_depth_ms = self.target_depth_ms;
        self.health.current_depth_ms = self.queue.len() as f32 * self.frame_duration_ms;

        if let Some(fec) = fec_payload {
            self.health.fec_frames_recovered += 1;
            return JitterPop::RecoverWithFec(fec);
        }

        if self.consecutive_misses >= 10 {
            // Prolonged dropout: re-prime buffer once packets resume
            self.primed = false;
            self.next_play_seq = None;
            self.queue.clear();
            self.health.dropout_events += 1;
        }

        self.health.plc_frames_generated += 1;
        JitterPop::ConcealLoss
    }

    pub fn jitter_ms(&self) -> f32 {
        self.jitter_estimate_ms
    }

    pub fn health(&self) -> AudioBufferHealth {
        self.health
    }

    pub fn reset(&mut self) {
        self.queue.clear();
        self.next_play_seq = None;
        self.primed = false;
        self.consecutive_misses = 0;
        self.seq_base = None;
        self.extended_cycle = 0;
        self.health.current_depth_ms = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use b2b_audio_protocol::AudioQualityProfile;

    #[test]
    fn reorders_out_of_order_packets_and_recovers_loss_via_fec_and_plc() {
        let mut jb = AdaptiveJitterBuffer::new(AudioQualityProfile::Performance.config());
        // Target is 40ms = 2 packets of 20ms. Push seq 101 before 100!
        jb.push(101, 960, vec![2], 20_000);
        assert_eq!(jb.pop_next(), JitterPop::Buffering);
        jb.push(100, 0, vec![1], 25_000);

        assert_eq!(jb.pop_next(), JitterPop::Packet(vec![1]));
        assert_eq!(jb.pop_next(), JitterPop::Packet(vec![2]));

        // Drop seq 102, deliver seq 103 -> triggers FEC recovery using seq 103
        jb.push(103, 2880, vec![4], 60_000);
        assert_eq!(jb.pop_next(), JitterPop::RecoverWithFec(vec![4]));
        assert_eq!(jb.pop_next(), JitterPop::Packet(vec![4]));

        // Missing seq 104 with no lookahead -> PLC
        assert_eq!(jb.pop_next(), JitterPop::ConcealLoss);
        assert_eq!(jb.health().fec_frames_recovered, 1);
        assert_eq!(jb.health().plc_frames_generated, 1);
    }

    #[test]
    fn handles_u16_sequence_wraparound() {
        let mut jb = AdaptiveJitterBuffer::new(AudioQualityProfile::Performance.config());
        jb.push(65534, 0, vec![10], 0);
        jb.push(65535, 960, vec![11], 20_000);
        jb.push(0, 1920, vec![12], 40_000);
        jb.push(1, 2880, vec![13], 60_000);

        assert_eq!(jb.pop_next(), JitterPop::Packet(vec![10]));
        assert_eq!(jb.pop_next(), JitterPop::Packet(vec![11]));
        assert_eq!(jb.pop_next(), JitterPop::Packet(vec![12]));
        assert_eq!(jb.pop_next(), JitterPop::Packet(vec![13]));
    }
}
