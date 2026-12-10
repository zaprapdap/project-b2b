// SPDX-License-Identifier: MIT OR CC0-1.0
//! Independent, optional WAN musical timeline & clock-offset synchronization protocol.

use b2b_session_protocol::json::{parse_json, JsonObjectBuilder, JsonValue};
use std::fmt;

pub const SYNC_PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncRole {
    Off,
    Master,
    Follower,
}

impl SyncRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Master => "master",
            Self::Follower => "follower",
        }
    }

    pub fn from_str_name(s: &str) -> Option<Self> {
        match s {
            "off" => Some(Self::Off),
            "master" => Some(Self::Master),
            "follower" => Some(Self::Follower),
            _ => None,
        }
    }
}

/// Honest provenance badge describing where BPM/beat information originated (Section 10.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncProvenance {
    DirectAppApi,
    LocalLinkBridge,
    AudioAnalysis,
    Estimated,
    Unavailable,
}

impl SyncProvenance {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DirectAppApi => "direct_app_api",
            Self::LocalLinkBridge => "local_link_bridge",
            Self::AudioAnalysis => "audio_analysis",
            Self::Estimated => "estimated",
            Self::Unavailable => "unavailable",
        }
    }

    pub fn from_str_name(s: &str) -> Option<Self> {
        match s {
            "direct_app_api" => Some(Self::DirectAppApi),
            "local_link_bridge" => Some(Self::LocalLinkBridge),
            "audio_analysis" => Some(Self::AudioAnalysis),
            "estimated" => Some(Self::Estimated),
            "unavailable" => Some(Self::Unavailable),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackState {
    Stopped,
    Playing,
    Paused,
    Unknown,
}

impl PlaybackState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Playing => "playing",
            Self::Paused => "paused",
            Self::Unknown => "unknown",
        }
    }

    pub fn from_str_name(s: &str) -> Option<Self> {
        match s {
            "stopped" => Some(Self::Stopped),
            "playing" => Some(Self::Playing),
            "paused" => Some(Self::Paused),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

/// Complete musical tempo and beat-phase snapshot exchanged over the encrypted control channel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SyncTimelineSnapshot {
    pub bpm: f64,
    /// Beat phase normalized to `[0.0, 1.0)` (0.0 = exact beat onset).
    pub beat_phase: f64,
    /// Bar position within `quantum` (e.g., `0.0..4.0` for 4/4 time), if known.
    pub bar_position: Option<f64>,
    /// Beats per bar (usually 4).
    pub quantum: u8,
    pub playback_state: PlaybackState,
    /// Sender's monotonic timestamp in microseconds when this snapshot was sampled.
    pub source_timestamp_us: u64,
    /// Estimated WAN clock synchronization quality (`0.0` = poor, `1.0` = locked).
    pub clock_quality: f32,
    /// Overall BPM/beat synchronization confidence (`0.0..=1.0`).
    pub confidence: f32,
    pub provenance: SyncProvenance,
}

impl Default for SyncTimelineSnapshot {
    fn default() -> Self {
        Self {
            bpm: 0.0,
            beat_phase: 0.0,
            bar_position: None,
            quantum: 4,
            playback_state: PlaybackState::Unknown,
            source_timestamp_us: 0,
            clock_quality: 0.0,
            confidence: 0.0,
            provenance: SyncProvenance::Unavailable,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SyncMessage {
    ClockPing {
        seq: u32,
        t1_local_us: u64,
    },
    ClockPong {
        seq: u32,
        t1_local_us: u64,
        t2_remote_rx_us: u64,
        t3_remote_tx_us: u64,
    },
    Timeline(SyncTimelineSnapshot),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncProtocolError(pub String);

impl fmt::Display for SyncProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "sync protocol error: {}", self.0)
    }
}

impl std::error::Error for SyncProtocolError {}

impl SyncMessage {
    pub fn to_json_bytes(&self) -> Vec<u8> {
        let val = match self {
            Self::ClockPing { seq, t1_local_us } => JsonObjectBuilder::new()
                .u64("v", SYNC_PROTOCOL_VERSION as u64)
                .str("sync", "ping")
                .u64("seq", *seq as u64)
                .u64("t1", *t1_local_us)
                .build(),
            Self::ClockPong {
                seq,
                t1_local_us,
                t2_remote_rx_us,
                t3_remote_tx_us,
            } => JsonObjectBuilder::new()
                .u64("v", SYNC_PROTOCOL_VERSION as u64)
                .str("sync", "pong")
                .u64("seq", *seq as u64)
                .u64("t1", *t1_local_us)
                .u64("t2", *t2_remote_rx_us)
                .u64("t3", *t3_remote_tx_us)
                .build(),
            Self::Timeline(t) => {
                let mut b = JsonObjectBuilder::new()
                    .u64("v", SYNC_PROTOCOL_VERSION as u64)
                    .str("sync", "timeline")
                    .f64("bpm", t.bpm)
                    .f64("beat_phase", t.beat_phase)
                    .u64("quantum", t.quantum as u64)
                    .str("playback_state", t.playback_state.as_str())
                    .u64("source_timestamp_us", t.source_timestamp_us)
                    .f64("clock_quality", t.clock_quality as f64)
                    .f64("confidence", t.confidence as f64)
                    .str("provenance", t.provenance.as_str());
                if let Some(bar) = t.bar_position {
                    b = b.f64("bar_position", bar);
                }
                b.build()
            }
        };
        val.to_json_string().into_bytes()
    }

    pub fn from_json_bytes(raw: &[u8]) -> Result<Self, SyncProtocolError> {
        let s = std::str::from_utf8(raw).map_err(|_| SyncProtocolError("invalid UTF-8".into()))?;
        let v = parse_json(s).map_err(|e| SyncProtocolError(e.to_string()))?;
        let kind = v
            .get("sync")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| SyncProtocolError("missing 'sync' field".into()))?;
        match kind {
            "ping" => Ok(Self::ClockPing {
                seq: v.get("seq").and_then(JsonValue::as_u64).ok_or_else(|| SyncProtocolError("missing seq".into()))? as u32,
                t1_local_us: v.get("t1").and_then(JsonValue::as_u64).ok_or_else(|| SyncProtocolError("missing t1".into()))?,
            }),
            "pong" => Ok(Self::ClockPong {
                seq: v.get("seq").and_then(JsonValue::as_u64).ok_or_else(|| SyncProtocolError("missing seq".into()))? as u32,
                t1_local_us: v.get("t1").and_then(JsonValue::as_u64).ok_or_else(|| SyncProtocolError("missing t1".into()))?,
                t2_remote_rx_us: v.get("t2").and_then(JsonValue::as_u64).ok_or_else(|| SyncProtocolError("missing t2".into()))?,
                t3_remote_tx_us: v.get("t3").and_then(JsonValue::as_u64).ok_or_else(|| SyncProtocolError("missing t3".into()))?,
            }),
            "timeline" => {
                let bpm = v.get("bpm").and_then(JsonValue::as_f64).unwrap_or(0.0);
                let beat_phase = v.get("beat_phase").and_then(JsonValue::as_f64).unwrap_or(0.0);
                let bar_position = v.get("bar_position").and_then(JsonValue::as_f64);
                let quantum = v.get("quantum").and_then(JsonValue::as_u64).unwrap_or(4).clamp(1, 16) as u8;
                let playback_state = v
                    .get("playback_state")
                    .and_then(JsonValue::as_str)
                    .and_then(PlaybackState::from_str_name)
                    .unwrap_or(PlaybackState::Unknown);
                let source_timestamp_us = v.get("source_timestamp_us").and_then(JsonValue::as_u64).unwrap_or(0);
                let clock_quality = v.get("clock_quality").and_then(JsonValue::as_f64).unwrap_or(0.0) as f32;
                let confidence = v.get("confidence").and_then(JsonValue::as_f64).unwrap_or(0.0) as f32;
                let provenance = v
                    .get("provenance")
                    .and_then(JsonValue::as_str)
                    .and_then(SyncProvenance::from_str_name)
                    .unwrap_or(SyncProvenance::Unavailable);

                Ok(Self::Timeline(SyncTimelineSnapshot {
                    bpm,
                    beat_phase,
                    bar_position,
                    quantum,
                    playback_state,
                    source_timestamp_us,
                    clock_quality,
                    confidence,
                    provenance,
                }))
            }
            other => Err(SyncProtocolError(format!("unknown sync type '{}'", other))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_messages_roundtrip_cleanly() {
        let tl = SyncMessage::Timeline(SyncTimelineSnapshot {
            bpm: 128.5,
            beat_phase: 0.375,
            bar_position: Some(2.375),
            quantum: 4,
            playback_state: PlaybackState::Playing,
            source_timestamp_us: 99_123_456,
            clock_quality: 0.92,
            confidence: 0.95,
            provenance: SyncProvenance::DirectAppApi,
        });
        let raw = tl.to_json_bytes();
        let back = SyncMessage::from_json_bytes(&raw).unwrap();
        assert_eq!(back, tl);
    }
}
