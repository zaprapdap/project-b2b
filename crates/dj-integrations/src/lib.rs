// SPDX-License-Identifier: GPL-3.0-or-later
//! Modular DJ software adapter system (Section 10.3).
//!
//! Explicitly documents honest per-application capabilities:
//! - Universal audio capture works with ALL DJ software without any adapter.
//! - Algoriddim djay Pro: native local Ableton Link (macOS & Windows) + universal stereo audio.
//! - Mixxx (Tier 1): direct MIDI/controller bridge (`mixxx/B2BConnect.scripts.js`).
//! - VirtualDJ (Tier 2): native OS2L JSON/TCP beat & BPM listener + Ableton Link.
//! - Traktor Pro (Tier 2): MIDI Clock 24 PPQN receiver + Ableton Link.
//! - Rekordbox / Serato DJ Pro (Tier 2/3): local Ableton Link bridge or real-time audio BPM analysis.

pub mod ableton_link;

pub use ableton_link::{AbletonLinkBridge, AbletonLinkState};

use b2b_session_protocol::json::{parse_json, JsonValue};
use b2b_sync_engine::AudioBpmDetector;
use b2b_sync_protocol::{PlaybackState, SyncProvenance, SyncTimelineSnapshot};
use std::collections::VecDeque;
use std::net::{SocketAddr, UdpSocket};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DjSoftwareKind {
    UniversalAudio,
    DjayPro,
    Mixxx,
    Rekordbox,
    SeratoDjPro,
    TraktorPro,
    VirtualDj,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DjCompatibilityInfo {
    pub software: DjSoftwareKind,
    pub display_name: &'static str,
    pub universal_audio_supported: bool,
    pub direct_bpm_api: bool,
    pub direct_beat_phase_api: bool,
    pub supports_ableton_link_local: bool,
    pub supports_midi_clock: bool,
    pub honest_notes: &'static str,
}

/// Honest compatibility matrix surfaced in documentation and Settings UI (Section 3.2 & 10.3).
pub fn dj_compatibility_matrix() -> Vec<DjCompatibilityInfo> {
    vec![
        DjCompatibilityInfo {
            software: DjSoftwareKind::DjayPro,
            display_name: "Algoriddim djay Pro",
            universal_audio_supported: true,
            direct_bpm_api: false,
            direct_beat_phase_api: false,
            supports_ableton_link_local: true,
            supports_midi_clock: false,
            honest_notes: "Universal audio via controller Master loopback or OS shared audio (keep Split Output OFF for true stereo and zero cue bleed). Full BPM & beat-phase sync via built-in Ableton Link on macOS & Windows (enable Ableton Link in Main Volume/Settings AND turn Deck SYNC ON). No public external REST/OSC API.",
        },
        DjCompatibilityInfo {
            software: DjSoftwareKind::Rekordbox,
            display_name: "Rekordbox",
            universal_audio_supported: true,
            direct_bpm_api: false,
            direct_beat_phase_api: false,
            supports_ableton_link_local: true,
            supports_midi_clock: false,
            honest_notes: "Universal audio via PC Master Out or interface loopback. Tempo/beat sync via local Ableton Link (Performance Mode) or real-time audio BPM analysis.",
        },
        DjCompatibilityInfo {
            software: DjSoftwareKind::SeratoDjPro,
            display_name: "Serato DJ Pro",
            universal_audio_supported: true,
            direct_bpm_api: false,
            direct_beat_phase_api: false,
            supports_ableton_link_local: true,
            supports_midi_clock: false,
            honest_notes: "Universal audio via 'Make Audio Available to Other Applications' or hardware loopback. No software MIDI Clock or public deck API; supports local Ableton Link or audio BPM analysis.",
        },
        DjCompatibilityInfo {
            software: DjSoftwareKind::TraktorPro,
            display_name: "Traktor Pro",
            universal_audio_supported: true,
            direct_bpm_api: true,
            direct_beat_phase_api: false,
            supports_ableton_link_local: true,
            supports_midi_clock: true,
            honest_notes: "Supports local Ableton Link (tempo + phase) and MIDI Clock send (24 PPQN BPM). No direct external remote deck API.",
        },
        DjCompatibilityInfo {
            software: DjSoftwareKind::VirtualDj,
            display_name: "VirtualDJ",
            universal_audio_supported: true,
            direct_bpm_api: true,
            direct_beat_phase_api: true,
            supports_ableton_link_local: true,
            supports_midi_clock: true,
            honest_notes: "Direct read-only BPM & beat/bar phase via VirtualDJ's built-in OS2L protocol; built-in local Ableton Link for tempo following.",
        },
        DjCompatibilityInfo {
            software: DjSoftwareKind::Mixxx,
            display_name: "Mixxx",
            universal_audio_supported: true,
            direct_bpm_api: true,
            direct_beat_phase_api: true,
            supports_ableton_link_local: false,
            supports_midi_clock: true,
            honest_notes: "Primary open-source integration target. Install bundled B2BConnect.scripts.js preset in Mixxx for direct BPM, beat phase, and deck transport telemetry.",
        },
    ]
}

/// Modular trait implemented by every DJ software synchronization adapter.
pub trait DjSyncAdapter: Send {
    fn name(&self) -> &'static str;
    fn software(&self) -> DjSoftwareKind;
    fn poll_snapshot(&mut self, now_local_us: u64) -> SyncTimelineSnapshot;
}

/// Tier 1 Primary Integration: Mixxx bridge adapter receiving JSON UDP packets from
/// Mixxx's controller/telemetry script (`crates/dj-integrations/mixxx/B2BConnect.scripts.js`
/// or local MIDI-to-UDP forwarder).
pub struct MixxxBridgeAdapter {
    socket: UdpSocket,
    last_snapshot: SyncTimelineSnapshot,
}

impl MixxxBridgeAdapter {
    pub fn bind(addr: SocketAddr) -> std::io::Result<Self> {
        let socket = UdpSocket::bind(addr)?;
        socket.set_nonblocking(true)?;
        Ok(Self {
            socket,
            last_snapshot: SyncTimelineSnapshot::default(),
        })
    }

    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    pub fn parse_mixxx_telemetry_json(raw: &str, now_local_us: u64) -> Option<SyncTimelineSnapshot> {
        let v = parse_json(raw).ok()?;
        let bpm = v.get("bpm").and_then(JsonValue::as_f64)?;
        if !(40.0..=260.0).contains(&bpm) {
            return None;
        }
        let beat_phase = v
            .get("beat_phase")
            .and_then(JsonValue::as_f64)
            .unwrap_or(0.0)
            .rem_euclid(1.0);
        let bar_position = v.get("bar_position").and_then(JsonValue::as_f64);
        let playing = v.get("playing").and_then(JsonValue::as_bool).unwrap_or(true);
        Some(SyncTimelineSnapshot {
            bpm,
            beat_phase,
            bar_position,
            quantum: 4,
            playback_state: if playing {
                PlaybackState::Playing
            } else {
                PlaybackState::Paused
            },
            source_timestamp_us: now_local_us,
            clock_quality: 1.0,
            confidence: 0.98,
            provenance: SyncProvenance::DirectAppApi,
        })
    }
}

impl DjSyncAdapter for MixxxBridgeAdapter {
    fn name(&self) -> &'static str {
        "Mixxx Direct Bridge"
    }
    fn software(&self) -> DjSoftwareKind {
        DjSoftwareKind::Mixxx
    }
    fn poll_snapshot(&mut self, now_local_us: u64) -> SyncTimelineSnapshot {
        let mut buf = [0u8; 1024];
        while let Ok((n, _)) = self.socket.recv_from(&mut buf) {
            if let Ok(txt) = std::str::from_utf8(&buf[..n]) {
                if let Some(snap) = Self::parse_mixxx_telemetry_json(txt, now_local_us) {
                    self.last_snapshot = snap;
                }
            }
        }
        self.last_snapshot
    }
}

/// VirtualDJ Open Sound to Light (OS2L) JSON beat/BPM parser.
/// VirtualDJ sends newline/object JSON frames such as:
/// `{"evt":"beat","change":true,"pos":12,"bpm":128.0,"strength":1.0}`
pub fn parse_virtualdj_os2l_event(json_line: &str, now_local_us: u64) -> Option<SyncTimelineSnapshot> {
    let v = parse_json(json_line).ok()?;
    if v.get("evt").and_then(JsonValue::as_str)? != "beat" {
        return None;
    }
    let bpm = v.get("bpm").and_then(JsonValue::as_f64)?;
    if !(40.0..=260.0).contains(&bpm) {
        return None;
    }
    let pos = v.get("pos").and_then(JsonValue::as_u64);
    let bar_position = pos.map(|p| (p % 4) as f64);
    Some(SyncTimelineSnapshot {
        bpm,
        beat_phase: 0.0, // OS2L fires directly on beat onset
        bar_position,
        quantum: 4,
        playback_state: PlaybackState::Playing,
        source_timestamp_us: now_local_us,
        clock_quality: 1.0,
        confidence: 0.94,
        provenance: SyncProvenance::DirectAppApi,
    })
}

/// Standard 24 PPQN MIDI Clock parser (for Traktor Pro, Mixxx MIDI Clock Out, hardware mixers).
pub struct MidiClockAdapter {
    tick_timestamps_us: VecDeque<u64>,
    tick_count: u64,
    playing: bool,
    bpm: f64,
}

impl MidiClockAdapter {
    pub fn new() -> Self {
        Self {
            tick_timestamps_us: VecDeque::with_capacity(48),
            tick_count: 0,
            playing: false,
            bpm: 0.0,
        }
    }

    /// Feed a single real-time MIDI status byte (`0xF8` Clock, `0xFA` Start, `0xFB` Continue, `0xFC` Stop).
    pub fn push_midi_byte(&mut self, byte: u8, timestamp_us: u64) {
        match byte {
            0xFA => {
                // Start
                self.playing = true;
                self.tick_count = 0;
                self.tick_timestamps_us.clear();
            }
            0xFB => {
                // Continue
                self.playing = true;
            }
            0xFC => {
                // Stop
                self.playing = false;
            }
            0xF8 => {
                // Timing Clock (24 pulses per quarter note)
                self.playing = true;
                self.tick_count += 1;
                if self.tick_timestamps_us.len() >= 25 {
                    self.tick_timestamps_us.pop_front();
                }
                self.tick_timestamps_us.push_back(timestamp_us);
                if self.tick_timestamps_us.len() >= 25 {
                    let first = *self.tick_timestamps_us.front().unwrap();
                    let last = *self.tick_timestamps_us.back().unwrap();
                    let beat_us = last.saturating_sub(first);
                    if beat_us > 150_000 && beat_us < 2_000_000 {
                        self.bpm = 60_000_000.0 / (beat_us as f64);
                    }
                }
            }
            _ => {}
        }
    }
}

impl Default for MidiClockAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl DjSyncAdapter for MidiClockAdapter {
    fn name(&self) -> &'static str {
        "MIDI Clock (24 PPQN)"
    }
    fn software(&self) -> DjSoftwareKind {
        DjSoftwareKind::TraktorPro
    }
    fn poll_snapshot(&mut self, now_local_us: u64) -> SyncTimelineSnapshot {
        if self.bpm <= 40.0 {
            return SyncTimelineSnapshot::default();
        }
        SyncTimelineSnapshot {
            bpm: self.bpm,
            beat_phase: ((self.tick_count % 24) as f64) / 24.0,
            bar_position: None, // MIDI Clock lacks bar downbeat without SPP
            quantum: 4,
            playback_state: if self.playing {
                PlaybackState::Playing
            } else {
                PlaybackState::Stopped
            },
            source_timestamp_us: now_local_us,
            clock_quality: 1.0,
            confidence: 0.85,
            provenance: SyncProvenance::DirectAppApi,
        }
    }
}

/// Optional Local-Only Ableton Link Bridge state adapter (for Rekordbox, Serato, Traktor, VDJ).
/// Note: Ableton Link operates ONLY on localhost/LAN; B2B Sync bridges tempo/phase across WAN.
pub struct LocalAbletonLinkAdapter {
    bpm: f64,
    beat_phase: f64,
    bar_position: f64,
    playing: bool,
    connected_peers: usize,
}

impl LocalAbletonLinkAdapter {
    pub fn new() -> Self {
        Self {
            bpm: 0.0,
            beat_phase: 0.0,
            bar_position: 0.0,
            playing: false,
            connected_peers: 0,
        }
    }

    pub fn update_from_local_link(&mut self, bpm: f64, beat: f64, playing: bool, peers: usize) {
        self.bpm = bpm;
        self.beat_phase = beat.rem_euclid(1.0);
        self.bar_position = beat.rem_euclid(4.0);
        self.playing = playing;
        self.connected_peers = peers;
    }
}

impl Default for LocalAbletonLinkAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl DjSyncAdapter for LocalAbletonLinkAdapter {
    fn name(&self) -> &'static str {
        "Ableton Link (Local Bridge)"
    }
    fn software(&self) -> DjSoftwareKind {
        DjSoftwareKind::UniversalAudio
    }
    fn poll_snapshot(&mut self, now_local_us: u64) -> SyncTimelineSnapshot {
        if self.connected_peers == 0 || self.bpm <= 40.0 {
            return SyncTimelineSnapshot::default();
        }
        SyncTimelineSnapshot {
            bpm: self.bpm,
            beat_phase: self.beat_phase,
            bar_position: Some(self.bar_position),
            quantum: 4,
            playback_state: if self.playing {
                PlaybackState::Playing
            } else {
                PlaybackState::Paused
            },
            source_timestamp_us: now_local_us,
            clock_quality: 1.0,
            confidence: 0.96,
            provenance: SyncProvenance::LocalLinkBridge,
        }
    }
}

/// Universal fallback adapter deriving BPM & beat phase directly from captured audio.
pub struct UniversalAudioAnalysisAdapter {
    detector: AudioBpmDetector,
}

impl UniversalAudioAnalysisAdapter {
    pub fn new() -> Self {
        Self {
            detector: AudioBpmDetector::new(),
        }
    }

    pub fn push_stereo(&mut self, interleaved: &[f32]) {
        self.detector.push_stereo(interleaved);
    }
}

impl Default for UniversalAudioAnalysisAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl DjSyncAdapter for UniversalAudioAnalysisAdapter {
    fn name(&self) -> &'static str {
        "Universal Audio BPM Analysis"
    }
    fn software(&self) -> DjSoftwareKind {
        DjSoftwareKind::UniversalAudio
    }
    fn poll_snapshot(&mut self, now_local_us: u64) -> SyncTimelineSnapshot {
        self.detector.snapshot(now_local_us)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixxx_bridge_receives_live_udp_deck_telemetry() {
        let mut adapter = MixxxBridgeAdapter::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = adapter.local_addr().unwrap();
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        tx.send_to(
            br#"{"bpm":130.25,"beat_phase":0.5,"bar_position":1.5,"playing":true}"#,
            addr,
        )
        .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        let snap = adapter.poll_snapshot(123_456);
        assert_eq!(snap.provenance, SyncProvenance::DirectAppApi);
        assert!((snap.bpm - 130.25).abs() < 1e-6);
        assert_eq!(snap.bar_position, Some(1.5));
    }

    #[test]
    fn virtualdj_os2l_and_midi_clock_parse_accurately() {
        let vdj = parse_virtualdj_os2l_event(
            r#"{"evt":"beat","change":true,"pos":7,"bpm":124.0,"strength":1.0}"#,
            9000,
        )
        .unwrap();
        assert!((vdj.bpm - 124.0).abs() < 1e-6);
        assert_eq!(vdj.bar_position, Some(3.0));

        // 24 PPQN at 120 BPM = 500,000 us / 24 = 20,833.33 us per clock pulse
        let mut midi = MidiClockAdapter::new();
        midi.push_midi_byte(0xFA, 0);
        for i in 0..25u64 {
            midi.push_midi_byte(0xF8, (i * 500_000) / 24);
        }
        let ms = midi.poll_snapshot(500_000);
        assert!((ms.bpm - 120.0).abs() < 0.2, "MIDI Clock BPM off: {}", ms.bpm);
    }
}
