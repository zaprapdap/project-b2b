// SPDX-License-Identifier: GPL-3.0-or-later
//! Decoupled desktop application state owning the independent real-time audio/mixer thread.
//!
//! All DSP, live OS audio capture/playback, Opus coding, DTLS-SRTP networking, virtual audio
//! feeding, OS probing, and disk recording run on background Rust threads. The Tauri UI
//! communicates only via lock-free atomics, non-blocking snapshots, and async off-thread
//! session/recording tasks so an unresponsive UI never interrupts live DJ audio.

use crate::preferences::{load_preferences, save_preferences, DesktopPreferences};
use b2b_audio_capture::{
    diagnose_capture_setup, enumerate_input_devices, AudioInputDevice, CaptureConfig, CaptureError,
    CaptureStreamHandle,
};
use b2b_audio_engine::{
    soft_limit_broadcast_sample, spsc_ring_buffer, MusicAutoDucker, NoiseGatePreset, RingConsumer,
    RingProducer, TalkbackControls, VoiceConditioner,
};
use b2b_audio_mixer::{ChannelControls, MasterControls, MasterMixer};
use b2b_audio_playback::broadcast::{
    classify_broadcast_output, detect_preferred_virtual_cable_safe, generate_obs_test_pulse_block,
    is_audio_feedback_conflict, is_same_playback_device, suggested_obs_source_name,
    BroadcastDeviceKind, CaptureEndpointRef,
};
use b2b_audio_playback::{
    enumerate_output_devices, open_playback_sink, AudioOutputDevice, BoothFrame,
    BroadcastStreamHandle, MonitorControls, MonitorSourceMode, PlaybackStreamHandle,
};
use b2b_audio_protocol::{
    AudioQualityProfile, StereoMeterSnapshot, INTERNAL_SAMPLE_RATE, METER_FLOOR_DBFS,
};
use b2b_dj_integrations::{dj_compatibility_matrix, AbletonLinkBridge, AbletonLinkState};
use b2b_network_engine::{ConnectionType, NetworkMetrics, TransportState};
use b2b_node::{
    default_signaling_url, wait_for_peer_joined, wait_for_sdp_answer, B2BPeerRuntime,
    RuntimeSharedControls,
};
use b2b_recording_engine::{default_recording_dir, MultitrackRecorder, RecordingFormat};
use b2b_session_protocol::SignalingMessage;
use b2b_sync_engine::LocalLinkDirective;
use b2b_sync_protocol::{
    PlaybackState, SyncMode, SyncProvenance, SyncRole, SyncTimelineSnapshot,
};
use b2b_telemetry::DiagnosticLog;
#[cfg(not(target_os = "windows"))]
use b2b_virtual_audio::{evaluate_livestream_status_with_probes, is_b2b_master_device_installed};
use b2b_virtual_audio::{detect_obs_process, VirtualMasterProducer};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceDto {
    pub id: String,
    pub name: String,
    pub host_api: String,
    pub kind: String,
    pub channels: u16,
    pub sample_rate: u32,
    pub is_default: bool,
    pub is_b2b_master: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticDto {
    pub kind: String,
    pub summary: String,
    pub dj_remediation: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeterDto {
    pub rms_left_db: f32,
    pub rms_right_db: f32,
    pub peak_left_db: f32,
    pub peak_right_db: f32,
    pub clip_left: bool,
    pub clip_right: bool,
    pub clip_count: u64,
    pub silent: bool,
}

impl From<StereoMeterSnapshot> for MeterDto {
    fn from(s: StereoMeterSnapshot) -> Self {
        Self {
            rms_left_db: s.rms_left_db,
            rms_right_db: s.rms_right_db,
            peak_left_db: s.peak_left_db,
            peak_right_db: s.peak_right_db,
            clip_left: s.clip_left,
            clip_right: s.clip_right,
            clip_count: s.clip_count,
            silent: s.silent,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineSnapshotDto {
    pub session_active: bool,
    pub room_code: Option<String>,
    pub invite_url: Option<String>,
    pub is_host: bool,
    pub dj1_name: String,
    pub dj2_name: Option<String>,
    pub transport_state: String,
    pub connection_type: String,
    pub rtt_ms: Option<f32>,
    pub estimated_one_way_network_delay_ms: Option<f32>,
    pub estimated_total_audio_latency_ms: Option<f32>,
    pub jitter_ms: f32,
    pub packet_loss_pct: f32,
    pub bitrate_kbps: u32,
    pub warning_poor_network: bool,
    pub quality_profile: String,

    pub dj1_gain_db: f32,
    pub dj1_muted: bool,
    pub dj1_solo: bool,
    pub dj1_meter: MeterDto,

    pub dj2_gain_db: f32,
    pub dj2_muted: bool,
    pub dj2_solo: bool,
    pub dj2_meter: MeterDto,

    pub master_gain_db: f32,
    pub master_muted: bool,
    pub limiter_enabled: bool,
    pub limiter_gr_db: f32,
    pub master_meter: MeterDto,

    // 3-Mode Booth Monitoring (never affects Broadcast Master Mix or recording)
    pub monitor_mode: String,
    pub remote_monitor_gain_db: f32,
    pub local_monitor_gain_db: f32,
    pub master_monitor_gain_db: f32,
    pub monitor_hear_remote: bool,
    pub monitor_hear_local: bool,
    pub monitor_muted: bool,
    pub monitor_feedback_blocked: bool,
    pub monitor_loopback_conflict: bool,

    // DJ Booth Talkback & Toggleable On-Air Broadcast Mic
    pub mic_device_id: String,
    pub mic_device_name: String,
    pub mic_stream_open: bool,
    pub mic_same_as_dj_input: bool,
    pub talkback_mode: String,
    pub talkback_ptt_active: bool,
    pub talkback_on_air: bool,
    pub talkback_allow_partner_on_air: bool,
    pub talkback_ducking_enabled: bool,
    pub talkback_gate_preset: String,
    pub talkback_mic_gain_db: f32,
    pub talkback_partner_gain_db: f32,
    pub talkback_partner_muted: bool,
    pub talkback_local_speaking: bool,
    pub talkback_local_level_db: f32,
    pub talkback_partner_speaking: bool,
    pub talkback_partner_on_air: bool,
    pub talkback_partner_level_db: f32,
    pub talkback_ducking_gr_db: f32,

    pub recording_active: bool,
    pub recording_format: String,
    pub recording_frames: u64,

    // Master Broadcast Output (VB-Cable on Windows, BlackHole 2ch on macOS, or OBS App Capture)
    pub b2b_master_installed: bool,
    pub broadcast_output_id: String,
    pub broadcast_output_name: String,
    pub broadcast_output_kind: String,
    pub broadcast_obs_source_hint: String,
    pub broadcast_output_active: bool,
    pub broadcast_same_as_monitor: bool,
    pub broadcast_feedback_blocked: bool,
    pub broadcast_test_tone_active: bool,
    pub virtual_cable_detected_name: Option<String>,
    pub livestream_device_ready: bool,
    pub livestream_audio_active: bool,
    pub obs_detected: bool,
    pub livestream_label: String,

    pub sync_role: String,
    pub sync_mode: String,
    pub sync_tempo_following: bool,
    pub sync_bpm: f64,
    pub sync_beat_phase: f64,
    pub sync_bar_position: Option<f64>,
    pub sync_clock_quality: f32,
    pub sync_confidence: f32,
    pub sync_provenance: String,

    pub link_enabled: bool,
    pub link_peers_connected: u64,
    pub link_local_bpm: f64,
    pub link_override_paused: bool,
    pub link_local_override_bpm: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DjCompatDto {
    pub display_name: String,
    pub universal_audio_supported: bool,
    pub direct_bpm_api: bool,
    pub direct_beat_phase_api: bool,
    pub supports_ableton_link_local: bool,
    pub supports_midi_clock: bool,
    pub honest_notes: String,
}

/// Non-blocking device hot-swap command sent from UI commands to the off-audio `b2b-device-manager` thread.
pub enum AudioDeviceCmd {
    Init,
    SetDevices {
        input_id: String,
        output_id: String,
        guard_gen: u64,
    },
    SetBroadcastOutput {
        output_id: String,
        guard_gen: u64,
    },
    SetMicDevice {
        mic_id: String,
        guard_gen: u64,
    },
}

#[derive(Debug, Clone)]
pub struct BroadcastRoutingMeta {
    pub output_id: String,
    pub output_name: String,
    pub kind: BroadcastDeviceKind,
    pub obs_source_hint: String,
    pub virtual_cable_detected_name: Option<String>,
}

impl Default for BroadcastRoutingMeta {
    fn default() -> Self {
        Self {
            output_id: "none".into(),
            output_name: "Off (OBS App Capture / 3-Track Rec)".into(),
            kind: BroadcastDeviceKind::None,
            obs_source_hint: "B2B Connect (Application Audio Capture)".into(),
            virtual_cable_detected_name: None,
        }
    }
}

struct LiveCapture {
    handle: CaptureStreamHandle,
    rx: RingConsumer<f32>,
}

struct LivePlayback {
    _handle: PlaybackStreamHandle,
    frame_tx: RingProducer<BoothFrame>,
}

struct LiveBroadcast {
    handle: BroadcastStreamHandle,
    master_tx: RingProducer<f32>,
}

#[allow(dead_code)]
enum RetiredAudioHandle {
    Capture(LiveCapture),
    Playback(LivePlayback),
    Broadcast(LiveBroadcast),
}

/// Displaced audio handles handed off from `b2b-desktop-engine-loop` to `b2b-device-reaper`
/// so blocking `JoinHandle::join()` NEVER runs on the real-time audio loop, and feedback guards
/// are ONLY disarmed after old conflicting handles have completely stopped and joined.
struct RetireBatch {
    handles: Vec<RetiredAudioHandle>,
    guard_gen: u64,
    final_mon_conflict: bool,
    final_bc_conflict: bool,
}

/// Pre-opened audio handles delivered from `b2b-device-manager` to `b2b-desktop-engine-loop`
/// for O(1) lock-free pointer swap.
struct DeviceSwap {
    new_capture: Option<Option<LiveCapture>>,
    new_mic_capture: Option<Option<LiveCapture>>,
    new_playback: Option<Option<LivePlayback>>,
    new_broadcast: Option<Option<LiveBroadcast>>,
    guard_gen: u64,
    final_mon_conflict: bool,
    final_bc_conflict: bool,
}

pub struct DesktopEngineState {
    pub preferences: Mutex<DesktopPreferences>,
    pub preferences_io_lock: Mutex<()>,
    pub prefs_dirty: Arc<AtomicBool>,
    pub prefs_last_edit: Arc<Mutex<Option<Instant>>>,
    pub signaling_url: Mutex<String>,
    pub quality_profile: Mutex<AudioQualityProfile>,
    pub selected_input_id: Mutex<String>,
    pub selected_output_id: Mutex<String>,
    pub selected_broadcast_output_id: Mutex<String>,
    pub selected_mic_id: Mutex<String>,
    pub mic_device_name: Arc<Mutex<String>>,
    pub mic_stream_open: Arc<AtomicBool>,
    pub cached_inputs: Arc<Mutex<Vec<AudioInputDevice>>>,
    pub cached_outputs: Arc<Mutex<Vec<AudioOutputDevice>>>,
    pub broadcast_meta: Arc<Mutex<BroadcastRoutingMeta>>,
    pub routing_guard_gen: Arc<AtomicU64>,
    pub recording_dir: Mutex<PathBuf>,
    pub recording_format: Mutex<RecordingFormat>,
    pub idle_sync_role: Mutex<SyncRole>,
    pub idle_sync_mode: Mutex<SyncMode>,
    pub idle_sync_tempo_following: Mutex<bool>,

    // Dedicated off-audio Ableton Link 4.1.1 bridge & cached local Link telemetry
    pub link_bridge: Option<Arc<AbletonLinkBridge>>,
    pub link_state_cache: Arc<Mutex<AbletonLinkState>>,

    // Atomic mixer, monitoring, and booth talkback controls remain live across idle & active sessions
    pub dj1_ctrl: Arc<ChannelControls>,
    pub dj2_ctrl: Arc<ChannelControls>,
    pub master_ctrl: Arc<MasterControls>,
    pub monitor_ctrl: Arc<MonitorControls>,
    pub talkback_ctrl: Arc<TalkbackControls>,

    pub active_runtime: Arc<Mutex<Option<B2BPeerRuntime>>>,
    pub idle_mixer: Arc<Mutex<MasterMixer>>,
    pub idle_virtual_master: Arc<Mutex<Option<VirtualMasterProducer>>>,

    // Lock-free broadcast & feedback-loop guards + 2-second idle OBS test pulse state
    pub broadcast_stream_open: Arc<AtomicBool>,
    pub broadcast_feedback_blocked: Arc<AtomicBool>,
    pub broadcast_same_as_monitor: Arc<AtomicBool>,
    pub test_tone_cursor: Arc<AtomicU32>,
    pub test_tone_total: Arc<AtomicU32>,

    // Background OS probes & zero-syscall cached snapshot for 100 ms UI polling
    pub b2b_master_installed: Arc<AtomicBool>,
    pub obs_detected: Arc<AtomicBool>,
    pub driver_setup_in_progress: Arc<AtomicBool>,
    pub cached_snapshot: Arc<Mutex<EngineSnapshotDto>>,
    pub last_capture_error: Arc<Mutex<Option<CaptureError>>>,

    pub audio_cmd_tx: Mutex<mpsc::Sender<AudioDeviceCmd>>,
    pub active_negotiation_cancel: Mutex<Option<Arc<AtomicBool>>>,
    pub session_generation: Arc<AtomicU64>,

    pub log: DiagnosticLog,
    pub running: Arc<AtomicBool>,
}

fn find_capture_ref<'a>(
    input_id: &str,
    inputs: &'a [AudioInputDevice],
) -> Option<CaptureEndpointRef<'a>> {
    let trimmed = input_id.trim();
    let matched = if trimmed.eq_ignore_ascii_case("default") {
        inputs.iter().find(|d| d.is_default)
    } else {
        inputs.iter().find(|d| d.id.eq_ignore_ascii_case(trimmed))
    }?;
    Some(CaptureEndpointRef {
        id: matched.id.as_str(),
        name: matched.name.as_str(),
        is_b2b_master: matched.is_b2b_master,
    })
}

fn is_same_input_device(mic_id: &str, dj_input_id: &str, inputs: &[AudioInputDevice]) -> bool {
    let m = mic_id.trim();
    if m.is_empty() || m.eq_ignore_ascii_case("none") {
        return false;
    }
    let d = dj_input_id.trim();
    if m.eq_ignore_ascii_case(d) {
        return true;
    }
    let m_resolved = find_capture_ref(m, inputs).map(|r| r.id);
    let d_resolved = find_capture_ref(d, inputs).map(|r| r.id);
    matches!((m_resolved, d_resolved), (Some(a), Some(b)) if a.eq_ignore_ascii_case(b))
}

fn resolve_mic_display_name(mic_id: &str, inputs: &[AudioInputDevice]) -> String {
    let trimmed = mic_id.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return "Off (No Booth Mic)".into();
    }
    find_capture_ref(trimmed, inputs)
        .map(|r| r.name.to_string())
        .unwrap_or_else(|| trimmed.to_string())
}

fn open_live_mic_capture(mic_id: &str, log: &DiagnosticLog) -> Option<LiveCapture> {
    let trimmed = mic_id.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return None;
    }
    let (tx, rx) = spsc_ring_buffer::<f32>(16_384);
    let cfg = CaptureConfig {
        device_id: trimmed.to_string(),
        prefer_loopback: false,
        ..CaptureConfig::default()
    };
    match CaptureStreamHandle::open_and_spawn(cfg, tx) {
        Ok(handle) => {
            log.info("audio", format!("Opened Booth Talkback mic '{}'", trimmed));
            Some(LiveCapture { handle, rx })
        }
        Err(err) => {
            log.warn(
                "audio",
                format!("Booth Talkback mic '{}' unavailable: {}", trimmed, err),
            );
            None
        }
    }
}

fn open_live_capture(
    input_id: &str,
    last_err: &Arc<Mutex<Option<CaptureError>>>,
    log: &DiagnosticLog,
) -> Option<LiveCapture> {
    let (tx, rx) = spsc_ring_buffer::<f32>(16_384);
    let cfg = CaptureConfig {
        device_id: input_id.to_string(),
        prefer_loopback: input_id.starts_with("loopback:")
            || input_id.starts_with("wasapi:loopback:")
            || input_id.eq_ignore_ascii_case("wasapi:default-loopback"),
        ..CaptureConfig::default()
    };
    match CaptureStreamHandle::open_and_spawn(cfg, tx) {
        Ok(handle) => {
            if let Ok(mut g) = last_err.lock() {
                *g = None;
            }
            log.info("audio", format!("Opened live capture input '{}'", input_id));
            Some(LiveCapture { handle, rx })
        }
        Err(err) => {
            log.warn(
                "audio",
                format!("Capture input '{}' unavailable: {}", input_id, err),
            );
            if let Ok(mut g) = last_err.lock() {
                *g = Some(err);
            }
            None
        }
    }
}

fn open_live_playback(
    output_id: &str,
    monitor_ctrl: &Arc<MonitorControls>,
    log: &DiagnosticLog,
) -> Option<LivePlayback> {
    let (frame_tx, frame_rx) = spsc_ring_buffer::<BoothFrame>(8_192);
    match open_playback_sink(output_id, INTERNAL_SAMPLE_RATE) {
        Ok(sink) => {
            let handle = PlaybackStreamHandle::spawn_booth_monitor(
                sink,
                frame_rx,
                Arc::clone(monitor_ctrl),
            );
            log.info("audio", format!("Opened live monitor output '{}'", output_id));
            Some(LivePlayback {
                _handle: handle,
                frame_tx,
            })
        }
        Err(err) => {
            log.warn(
                "audio",
                format!("Monitor output '{}' unavailable: {}", output_id, err),
            );
            None
        }
    }
}

fn open_live_broadcast(
    output_id: &str,
    guarded: &Arc<AtomicBool>,
    log: &DiagnosticLog,
) -> Option<LiveBroadcast> {
    let trimmed = output_id.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return None;
    }
    let (master_tx, master_rx) = spsc_ring_buffer::<f32>(16_384);
    match open_playback_sink(trimmed, INTERNAL_SAMPLE_RATE) {
        Ok(sink) => {
            // Dedicated per-stream health atomic avoids old-handle teardown racing new-handle health!
            let per_stream_healthy = Arc::new(AtomicBool::new(true));
            let handle = BroadcastStreamHandle::spawn(
                sink,
                master_rx,
                Arc::clone(guarded),
                per_stream_healthy,
            );
            log.info(
                "audio",
                format!("Opened Master Broadcast Output '{}'", trimmed),
            );
            Some(LiveBroadcast { handle, master_tx })
        }
        Err(err) => {
            log.warn(
                "audio",
                format!("Master Broadcast Output '{}' unavailable: {}", trimmed, err),
            );
            None
        }
    }
}

fn compute_broadcast_meta(
    broadcast_id: &str,
    input_id: &str,
    inputs: &[AudioInputDevice],
    outputs: &[AudioOutputDevice],
) -> BroadcastRoutingMeta {
    let in_ref = find_capture_ref(input_id, inputs);
    let vc_name =
        detect_preferred_virtual_cable_safe(outputs, in_ref, input_id).map(|d| d.name.clone());
    let trimmed = broadcast_id.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return BroadcastRoutingMeta {
            output_id: "none".into(),
            output_name: "Off (OBS App Capture / 3-Track Rec)".into(),
            kind: BroadcastDeviceKind::None,
            obs_source_hint: "B2B Connect (Application Audio Capture)".into(),
            virtual_cable_detected_name: vc_name,
        };
    }

    let matched = if trimmed.eq_ignore_ascii_case("default") {
        outputs.iter().find(|d| d.is_default)
    } else {
        outputs.iter().find(|d| d.id.eq_ignore_ascii_case(trimmed))
    };

    let (name, kind) = if let Some(dev) = matched {
        let k = classify_broadcast_output(&dev.name);
        (dev.name.clone(), k)
    } else {
        (trimmed.to_string(), classify_broadcast_output(trimmed))
    };
    let hint = suggested_obs_source_name(&name, kind);
    BroadcastRoutingMeta {
        output_id: trimmed.to_string(),
        output_name: name,
        kind,
        obs_source_hint: hint,
        virtual_cable_detected_name: vc_name,
    }
}

impl DesktopEngineState {
    pub fn new() -> Arc<Self> {
        let idle_mixer = MasterMixer::new_two_dj();
        let dj1_ctrl = idle_mixer.channel_controls(0).unwrap();
        let dj2_ctrl = idle_mixer.channel_controls(1).unwrap();
        let master_ctrl = idle_mixer.master_controls();
        let monitor_ctrl = MonitorControls::new();
        let talkback_ctrl = TalkbackControls::new();
        let log = DiagnosticLog::new(512);

        // Load remembered local preferences (zero accounts; env B2B_SIGNALING_URL still wins if set)
        let prefs = load_preferences();
        let env_sig_override = std::env::var("B2B_SIGNALING_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let resolved_sig = env_sig_override.unwrap_or_else(|| {
            prefs
                .signaling_url
                .as_deref()
                .filter(|u| b2b_session_manager::parse_ws_url(u).is_ok())
                .map(|s| s.to_string())
                .unwrap_or_else(default_signaling_url)
        });
        let resolved_profile = AudioQualityProfile::from_str_name(&prefs.quality_profile)
            .unwrap_or(AudioQualityProfile::Performance);
        let resolved_rec_fmt = match prefs.recording_format.as_str() {
            "wav_pcm24" => RecordingFormat::WavPcm24,
            "flac_24bit" => RecordingFormat::Flac24,
            _ => RecordingFormat::WavFloat32,
        };
        let resolved_rec_dir = prefs
            .recording_dir
            .as_deref()
            .filter(|d| !d.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(default_recording_dir);
        let resolved_sync_role =
            SyncRole::from_str_name(&prefs.sync_role).unwrap_or(SyncRole::Off);
        let resolved_sync_mode =
            SyncMode::from_str_name(&prefs.sync_mode).unwrap_or(SyncMode::BpmOnly);
        let resolved_input = if prefs.selected_input_id.trim().is_empty() {
            "default".to_string()
        } else {
            prefs.selected_input_id.clone()
        };
        let resolved_output = if prefs.selected_output_id.trim().is_empty() {
            "default".to_string()
        } else {
            prefs.selected_output_id.clone()
        };
        let resolved_mic = {
            let m = prefs.selected_mic_id.trim();
            if m.is_empty() || m.eq_ignore_ascii_case("none") {
                "none".to_string()
            } else {
                m.to_string()
            }
        };

        // Hydrate Booth Monitor preferences into lock-free atomics BEFORE opening playback!
        let resolved_mon_mode = MonitorSourceMode::from_str_name(&prefs.monitor_mode)
            .unwrap_or(MonitorSourceMode::PartnerOnly);
        monitor_ctrl.set_mode(resolved_mon_mode);
        monitor_ctrl.set_remote_gain_db(prefs.monitor_remote_gain_db);
        monitor_ctrl.set_local_monitor_gain_db(prefs.monitor_local_gain_db);
        monitor_ctrl.set_master_monitor_gain_db(prefs.monitor_master_gain_db);
        monitor_ctrl.set_hear_remote(prefs.monitor_hear_remote);
        monitor_ctrl.set_hear_local(prefs.monitor_hear_local);
        monitor_ctrl.set_partner_voice_gain_db(prefs.talkback_partner_gain_db);

        // Hydrate ONLY safe non-live Booth Talkback preferences (always boot Muted & Private!)
        let resolved_gate = NoiseGatePreset::from_str_name(&prefs.talkback_gate_preset)
            .unwrap_or(NoiseGatePreset::Booth);
        talkback_ctrl.set_gate_preset(resolved_gate);
        talkback_ctrl.set_ducking_enabled(prefs.talkback_ducking_enabled);
        talkback_ctrl.set_mic_gain_db(prefs.talkback_mic_gain_db);
        talkback_ctrl.set_partner_voice_gain_db(prefs.talkback_partner_gain_db);
        talkback_ctrl.reset_live_safety();

        // Enumerate initial inputs & outputs once at startup for safe virtual-cable auto-detect & guards
        let initial_inputs = enumerate_input_devices();
        let initial_outputs = enumerate_output_devices();
        let init_in_ref = find_capture_ref(&resolved_input, &initial_inputs);
        let init_mic_same = is_same_input_device(&resolved_mic, &resolved_input, &initial_inputs);
        talkback_ctrl.set_same_device_blocked(init_mic_same);
        let init_mic_name = resolve_mic_display_name(&resolved_mic, &initial_inputs);

        let resolved_broadcast = {
            let raw = prefs.selected_broadcast_output_id.trim();
            if raw.eq_ignore_ascii_case("auto") {
                detect_preferred_virtual_cable_safe(&initial_outputs, init_in_ref, &resolved_input)
                    .map(|d| d.id.clone())
                    .unwrap_or_else(|| "none".to_string())
            } else if raw.is_empty() || raw.eq_ignore_ascii_case("none") {
                "none".to_string()
            } else {
                raw.to_string()
            }
        };

        // Arm feedback-loop guards BEFORE opening any playback or broadcast stream!
        let init_mon_conflict = is_audio_feedback_conflict(
            init_in_ref,
            &resolved_input,
            &resolved_output,
            &initial_outputs,
        );
        monitor_ctrl.set_feedback_guard_active(init_mon_conflict);
        let init_bc_conflict = is_audio_feedback_conflict(
            init_in_ref,
            &resolved_input,
            &resolved_broadcast,
            &initial_outputs,
        );
        let init_same_out =
            is_same_playback_device(&resolved_broadcast, &resolved_output, &initial_outputs);
        let init_bc_meta = compute_broadcast_meta(
            &resolved_broadcast,
            &resolved_input,
            &initial_inputs,
            &initial_outputs,
        );

        let link_bridge = match AbletonLinkBridge::new(120.0) {
            Ok(bridge) => {
                if prefs.ableton_link_enabled {
                    bridge.set_enabled(true);
                }
                log.info(
                    "sync",
                    format!(
                        "Native Ableton Link 4.1.1 bridge ready (enabled={})",
                        prefs.ableton_link_enabled
                    ),
                );
                Some(Arc::new(bridge))
            }
            Err(err) => {
                log.warn("sync", format!("Ableton Link bridge unavailable: {}", err));
                None
            }
        };

        log.info(
            "desktop",
            "B2B Connect audio engine initialized (48 kHz f32 stereo)",
        );

        let (audio_cmd_tx, audio_cmd_rx) = mpsc::channel::<AudioDeviceCmd>();
        let _ = audio_cmd_tx.send(AudioDeviceCmd::Init);
        let (swap_tx, swap_rx) = mpsc::channel::<DeviceSwap>();
        let (retire_tx, retire_rx) = mpsc::channel::<RetireBatch>();

        let resolved_sync_follow = prefs.sync_tempo_following;
        let initial_snap = Self::initial_placeholder_snapshot(
            resolved_profile,
            resolved_rec_fmt,
            resolved_sync_role,
            resolved_sync_mode,
            resolved_sync_follow,
            prefs.ableton_link_enabled && link_bridge.is_some(),
            &monitor_ctrl,
            &talkback_ctrl,
            &resolved_mic,
            &init_mic_name,
            &init_bc_meta,
            init_bc_conflict,
            init_same_out,
        );

        let state = Arc::new(Self {
            preferences: Mutex::new(prefs),
            preferences_io_lock: Mutex::new(()),
            prefs_dirty: Arc::new(AtomicBool::new(false)),
            prefs_last_edit: Arc::new(Mutex::new(None)),
            signaling_url: Mutex::new(resolved_sig),
            quality_profile: Mutex::new(resolved_profile),
            selected_input_id: Mutex::new(resolved_input),
            selected_output_id: Mutex::new(resolved_output),
            selected_broadcast_output_id: Mutex::new(resolved_broadcast),
            selected_mic_id: Mutex::new(resolved_mic),
            mic_device_name: Arc::new(Mutex::new(init_mic_name)),
            mic_stream_open: Arc::new(AtomicBool::new(false)),
            cached_inputs: Arc::new(Mutex::new(initial_inputs)),
            cached_outputs: Arc::new(Mutex::new(initial_outputs)),
            broadcast_meta: Arc::new(Mutex::new(init_bc_meta)),
            routing_guard_gen: Arc::new(AtomicU64::new(0)),
            recording_dir: Mutex::new(resolved_rec_dir),
            recording_format: Mutex::new(resolved_rec_fmt),
            idle_sync_role: Mutex::new(resolved_sync_role),
            idle_sync_mode: Mutex::new(resolved_sync_mode),
            idle_sync_tempo_following: Mutex::new(resolved_sync_follow),
            link_bridge,
            link_state_cache: Arc::new(Mutex::new(AbletonLinkState::default())),
            dj1_ctrl,
            dj2_ctrl,
            master_ctrl,
            monitor_ctrl,
            talkback_ctrl,
            active_runtime: Arc::new(Mutex::new(None)),
            idle_mixer: Arc::new(Mutex::new(idle_mixer)),
            idle_virtual_master: Arc::new(Mutex::new(VirtualMasterProducer::open_default().ok())),
            broadcast_stream_open: Arc::new(AtomicBool::new(false)),
            broadcast_feedback_blocked: Arc::new(AtomicBool::new(init_bc_conflict)),
            broadcast_same_as_monitor: Arc::new(AtomicBool::new(init_same_out)),
            test_tone_cursor: Arc::new(AtomicU32::new(0)),
            test_tone_total: Arc::new(AtomicU32::new(0)),
            b2b_master_installed: Arc::new(AtomicBool::new(false)),
            obs_detected: Arc::new(AtomicBool::new(false)),
            driver_setup_in_progress: Arc::new(AtomicBool::new(false)),
            cached_snapshot: Arc::new(Mutex::new(initial_snap)),
            last_capture_error: Arc::new(Mutex::new(None)),
            audio_cmd_tx: Mutex::new(audio_cmd_tx),
            active_negotiation_cancel: Mutex::new(None),
            session_generation: Arc::new(AtomicU64::new(0)),
            log,
            running: Arc::new(AtomicBool::new(true)),
        });

        // Debounced background preference writer (eliminates 60 Hz synchronous fsync on slider drags!)
        let prefs_weak = Arc::downgrade(&state);
        let _ = thread::Builder::new()
            .name("b2b-prefs-saver".into())
            .spawn(move || {
                loop {
                    thread::sleep(Duration::from_millis(100));
                    let Some(st) = prefs_weak.upgrade() else {
                        break;
                    };
                    let shutting_down = !st.running.load(Ordering::Relaxed);
                    if st.prefs_dirty.load(Ordering::Acquire) {
                        let ready = shutting_down
                            || st
                                .prefs_last_edit
                                .lock()
                                .ok()
                                .and_then(|g| *g)
                                .map(|t| t.elapsed() >= Duration::from_millis(250))
                                .unwrap_or(true);
                        if ready && st.prefs_dirty.swap(false, Ordering::AcqRel) {
                            let _io_guard = st.preferences_io_lock.lock().unwrap();
                            let latest = st.preferences.lock().unwrap().clone();
                            if let Err(err) = save_preferences(&latest) {
                                st.log.warn("settings", err);
                            }
                        }
                    }
                    if shutting_down {
                        break;
                    }
                }
            });

        // Off-audio device reaper: joins displaced audio threads off the real-time loop and ONLY
        // disarms feedback-loop guards AFTER the old conflicting streams have 100% exited!
        let reaper_weak = Arc::downgrade(&state);
        let _ = thread::Builder::new()
            .name("b2b-device-reaper".into())
            .spawn(move || {
                loop {
                    match retire_rx.recv_timeout(Duration::from_millis(200)) {
                        Ok(batch) => {
                            // Explicitly join/drop every retired OS audio thread FIRST
                            drop(batch.handles);
                            if let Some(st) = reaper_weak.upgrade() {
                                if st.routing_guard_gen.load(Ordering::Acquire) == batch.guard_gen {
                                    st.monitor_ctrl
                                        .set_feedback_guard_active(batch.final_mon_conflict);
                                    st.broadcast_feedback_blocked
                                        .store(batch.final_bc_conflict, Ordering::Release);
                                }
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            let Some(st) = reaper_weak.upgrade() else {
                                break;
                            };
                            if !st.running.load(Ordering::Relaxed) {
                                break;
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            });

        // Off-audio device manager: enumerates endpoints & opens OS audio streams off-audio so
        // WASAPI/Core Audio/ALSA device switching NEVER stalls `b2b-desktop-engine-loop`!
        let devmgr_weak = Arc::downgrade(&state);
        let _ = thread::Builder::new()
            .name("b2b-device-manager".into())
            .spawn(move || {
                let mut current_in = String::new();
                let mut current_out = String::new();
                let mut current_bc = String::new();
                let mut current_mic = String::new();
                let mut cap_open = false;
                let mut pb_open = false;
                let mut bc_open = false;
                let mut mic_open = false;

                loop {
                    let first_cmd = match audio_cmd_rx.recv_timeout(Duration::from_millis(200)) {
                        Ok(c) => c,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            let Some(st) = devmgr_weak.upgrade() else {
                                break;
                            };
                            if !st.running.load(Ordering::Relaxed) {
                                break;
                            }
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };

                    let Some(st) = devmgr_weak.upgrade() else {
                        break;
                    };
                    if !st.running.load(Ordering::Relaxed) {
                        break;
                    }

                    let mut do_init = false;
                    let mut pending_dev: Option<(String, String)> = None;
                    let mut pending_bc: Option<String> = None;
                    let mut pending_mic: Option<String> = None;
                    let mut latest_gen = st.routing_guard_gen.load(Ordering::Acquire);

                    let mut absorb = |cmd: AudioDeviceCmd| match cmd {
                        AudioDeviceCmd::Init => {
                            do_init = true;
                        }
                        AudioDeviceCmd::SetDevices {
                            input_id,
                            output_id,
                            guard_gen,
                        } => {
                            pending_dev = Some((input_id, output_id));
                            latest_gen = latest_gen.max(guard_gen);
                        }
                        AudioDeviceCmd::SetBroadcastOutput {
                            output_id,
                            guard_gen,
                        } => {
                            pending_bc = Some(output_id);
                            latest_gen = latest_gen.max(guard_gen);
                        }
                        AudioDeviceCmd::SetMicDevice { mic_id, guard_gen } => {
                            pending_mic = Some(mic_id);
                            latest_gen = latest_gen.max(guard_gen);
                        }
                    };
                    absorb(first_cmd);
                    while let Ok(more) = audio_cmd_rx.try_recv() {
                        absorb(more);
                    }

                    // On explicit device change, re-enumerate OS endpoints so "default" & virtual
                    // cables are 100% up-to-date before checking feedback-loop & mic collisions.
                    let (inputs, outputs) =
                        if pending_dev.is_some() || pending_bc.is_some() || pending_mic.is_some() {
                            let ins = enumerate_input_devices();
                            let outs = enumerate_output_devices();
                            if let Ok(mut g) = st.cached_inputs.lock() {
                                *g = ins.clone();
                            }
                            if let Ok(mut g) = st.cached_outputs.lock() {
                                *g = outs.clone();
                            }
                            (ins, outs)
                        } else {
                            (
                                st.cached_inputs.lock().unwrap().clone(),
                                st.cached_outputs.lock().unwrap().clone(),
                            )
                        };

                    let target_in = pending_dev
                        .as_ref()
                        .map(|(i, _)| i.clone())
                        .unwrap_or_else(|| {
                            if do_init {
                                st.selected_input_id.lock().unwrap().clone()
                            } else {
                                current_in.clone()
                            }
                        });
                    let target_out = pending_dev
                        .as_ref()
                        .map(|(_, o)| o.clone())
                        .unwrap_or_else(|| {
                            if do_init {
                                st.selected_output_id.lock().unwrap().clone()
                            } else {
                                current_out.clone()
                            }
                        });
                    let target_bc = pending_bc.clone().unwrap_or_else(|| {
                        if do_init {
                            st.selected_broadcast_output_id.lock().unwrap().clone()
                        } else {
                            current_bc.clone()
                        }
                    });
                    let target_mic = pending_mic.clone().unwrap_or_else(|| {
                        if do_init {
                            st.selected_mic_id.lock().unwrap().clone()
                        } else {
                            current_mic.clone()
                        }
                    });

                    let in_ref = find_capture_ref(&target_in, &inputs);
                    let mon_conflict =
                        is_audio_feedback_conflict(in_ref, &target_in, &target_out, &outputs);
                    let bc_conflict =
                        is_audio_feedback_conflict(in_ref, &target_in, &target_bc, &outputs);
                    let same_out = is_same_playback_device(&target_bc, &target_out, &outputs);
                    let meta = compute_broadcast_meta(&target_bc, &target_in, &inputs, &outputs);
                    let mic_same_as_dj = is_same_input_device(&target_mic, &target_in, &inputs);
                    let mic_name = resolve_mic_display_name(&target_mic, &inputs);

                    st.talkback_ctrl.set_same_device_blocked(mic_same_as_dj);
                    if mic_same_as_dj {
                        st.talkback_ctrl.reset_live_safety();
                    }
                    if let Ok(mut mn) = st.mic_device_name.lock() {
                        *mn = mic_name;
                    }

                    // Eagerly arm guards BEFORE opening any potentially conflicting stream;
                    // disarming (`false`) is deferred to `b2b-device-reaper` AFTER old handles exit!
                    if mon_conflict {
                        st.monitor_ctrl.set_feedback_guard_active(true);
                    }
                    if bc_conflict {
                        st.broadcast_feedback_blocked.store(true, Ordering::Release);
                    }
                    st.broadcast_same_as_monitor
                        .store(same_out, Ordering::Relaxed);
                    if let Ok(mut g) = st.broadcast_meta.lock() {
                        *g = meta;
                    }

                    let mut new_capture: Option<Option<LiveCapture>> = None;
                    let mut new_mic_capture: Option<Option<LiveCapture>> = None;
                    let mut new_playback: Option<Option<LivePlayback>> = None;
                    let mut new_broadcast: Option<Option<LiveBroadcast>> = None;

                    let live_cap_errored = st
                        .last_capture_error
                        .lock()
                        .map(|g| g.is_some())
                        .unwrap_or(false);
                    let live_mic_healthy = st.mic_stream_open.load(Ordering::Relaxed);
                    let live_bc_healthy = st.broadcast_stream_open.load(Ordering::Relaxed);

                    // If DJ Input is being switched onto the currently open Booth Mic, retire the
                    // mic handle FIRST so exclusive/non-shared devices don't fail with DeviceBusy!
                    if (do_init || pending_dev.is_some()) && mic_same_as_dj && mic_open {
                        current_mic = target_mic.clone();
                        mic_open = false;
                        let _ = swap_tx.send(DeviceSwap {
                            new_capture: None,
                            new_mic_capture: Some(None),
                            new_playback: None,
                            new_broadcast: None,
                            guard_gen: latest_gen,
                            final_mon_conflict: mon_conflict,
                            final_bc_conflict: bc_conflict,
                        });
                        thread::sleep(Duration::from_millis(30));
                    }

                    if do_init || pending_dev.is_some() {
                        if do_init
                            || target_in != current_in
                            || target_in.eq_ignore_ascii_case("default")
                            || !cap_open
                            || live_cap_errored
                        {
                            current_in = target_in.clone();
                            let cap =
                                open_live_capture(&current_in, &st.last_capture_error, &st.log);
                            cap_open = cap.is_some();
                            new_capture = Some(cap);
                        }
                        if do_init
                            || target_out != current_out
                            || target_out.eq_ignore_ascii_case("default")
                            || !pb_open
                        {
                            current_out = target_out.clone();
                            let pb = open_live_playback(&current_out, &st.monitor_ctrl, &st.log);
                            pb_open = pb.is_some();
                            new_playback = Some(pb);
                        }
                    }

                    if do_init || pending_mic.is_some() || pending_dev.is_some() {
                        let wants_mic = !mic_same_as_dj
                            && !target_mic.trim().is_empty()
                            && !target_mic.eq_ignore_ascii_case("none");
                        if !wants_mic {
                            if mic_open || pending_mic.is_some() || do_init {
                                current_mic = target_mic.clone();
                                mic_open = false;
                                new_mic_capture = Some(None);
                            }
                        } else if do_init
                            || target_mic != current_mic
                            || target_mic.eq_ignore_ascii_case("default")
                            || !mic_open
                            || !live_mic_healthy
                        {
                            current_mic = target_mic.clone();
                            let mc = open_live_mic_capture(&current_mic, &st.log);
                            mic_open = mc.is_some();
                            new_mic_capture = Some(mc);
                        }
                    }

                    if do_init || pending_bc.is_some() {
                        let wants_bc = !target_bc.trim().is_empty()
                            && !target_bc.eq_ignore_ascii_case("none");
                        if do_init
                            || target_bc != current_bc
                            || target_bc.eq_ignore_ascii_case("default")
                            || (wants_bc && (!bc_open || !live_bc_healthy))
                        {
                            current_bc = target_bc.clone();
                            let bc = open_live_broadcast(
                                &current_bc,
                                &st.broadcast_feedback_blocked,
                                &st.log,
                            );
                            bc_open = bc.is_some();
                            new_broadcast = Some(bc);
                        }
                    }

                    let _ = swap_tx.send(DeviceSwap {
                        new_capture,
                        new_mic_capture,
                        new_playback,
                        new_broadcast,
                        guard_gen: latest_gen,
                        final_mon_conflict: mon_conflict,
                        final_bc_conflict: bc_conflict,
                    });
                }
            });

        // Background OS probe thread (runs every 2.5 s so 100 ms UI snapshot does ZERO syscalls;
        // avoids periodic audio endpoint enumeration so idle Bluetooth headsets are never woken!)
        let probe_weak = Arc::downgrade(&state);
        let _ = thread::Builder::new()
            .name("b2b-os-probe".into())
            .spawn(move || {
                loop {
                    let Some(st) = probe_weak.upgrade() else {
                        break;
                    };
                    if !st.running.load(Ordering::Relaxed) {
                        break;
                    }
                    #[cfg(not(target_os = "windows"))]
                    {
                        let installed = is_b2b_master_device_installed();
                        st.b2b_master_installed.store(installed, Ordering::Relaxed);
                    }
                    let obs = detect_obs_process();
                    st.obs_detected.store(obs, Ordering::Relaxed);
                    drop(st);

                    for _ in 0..25 {
                        thread::sleep(Duration::from_millis(100));
                        let Some(st) = probe_weak.upgrade() else {
                            return;
                        };
                        if !st.running.load(Ordering::Relaxed) {
                            return;
                        }
                    }
                }
            });

        // Dedicated off-audio Ableton Link 4.1.1 worker thread (20 Hz, zero real-time audio coupling!)
        let link_weak = Arc::downgrade(&state);
        let _ = thread::Builder::new()
            .name("b2b-ableton-link".into())
            .spawn(move || {
                let mut prev_link_peers: u64 = 0;
                let mut pending_commit: Option<(f64, bool)> = None;

                loop {
                    let Some(st) = link_weak.upgrade() else {
                        break;
                    };
                    if !st.running.load(Ordering::Relaxed) {
                        break;
                    }

                    if let Some(ref bridge) = st.link_bridge {
                        let link_st = bridge.capture_state(4);
                        if let Ok(mut cache) = st.link_state_cache.lock() {
                            *cache = link_st;
                        }

                        let active_peers = if link_st.enabled {
                            link_st.num_peers
                        } else {
                            0
                        };

                        if link_st.enabled {
                            // Acquire `active_runtime` strictly non-blocking and drop before any Link commit!
                            let directive_opt: Option<LocalLinkDirective> =
                                if let Ok(mut guard) = st.active_runtime.try_lock() {
                                    if let Some(ref mut rt) = *guard {
                                        // Flush any deferred commit mark before evaluating (M5)
                                        if let Some((cbpm, cnudged)) = pending_commit.take() {
                                            rt.mark_local_link_committed(cbpm, cnudged);
                                        }
                                        match rt.sync_engine.role() {
                                            SyncRole::Master => {
                                                if link_st.num_peers > 0
                                                    && (40.0..=260.0).contains(&link_st.bpm)
                                                {
                                                    rt.ingest_local_link_timeline(
                                                        SyncTimelineSnapshot {
                                                            bpm: link_st.bpm,
                                                            beat_phase: link_st.beat_phase,
                                                            bar_position: Some(link_st.bar_phase),
                                                            quantum: 4,
                                                            playback_state: PlaybackState::Playing,
                                                            source_timestamp_us: 0,
                                                            clock_quality: 1.0,
                                                            confidence: 0.96,
                                                            provenance:
                                                                SyncProvenance::LocalLinkBridge,
                                                        },
                                                    );
                                                }
                                                None
                                            }
                                            SyncRole::Follower => {
                                                // Only push remote BPM once a local DJ app is actually connected;
                                                // reset echo/override memory when peer count is 0 or transitions 0 -> >=1 (H1)
                                                if link_st.num_peers == 0 {
                                                    rt.reset_local_link_echo_state();
                                                    None
                                                } else {
                                                    if prev_link_peers == 0 {
                                                        rt.reset_local_link_echo_state();
                                                    }
                                                    Some(
                                                        rt.evaluate_local_link_for_follower(
                                                            link_st.bpm,
                                                        ),
                                                    )
                                                }
                                            }
                                            SyncRole::Off => None,
                                        }
                                    } else {
                                        pending_commit = None;
                                        None
                                    }
                                } else {
                                    None
                                };

                            // Commit remote BPM/phase to native Ableton Link completely off `active_runtime` lock
                            if let Some(LocalLinkDirective::ApplyRemote {
                                bpm,
                                beat_phase,
                                bar_position,
                                quantum,
                                sync_mode,
                                allow_phase_nudge,
                            }) = directive_opt
                            {
                                // Use beat-only quantum=1 when Master has no bar downbeat (prevents Beat-1 yank — H4)
                                let (target_phase, phase_quantum) = match bar_position {
                                    Some(bp) => (bp, quantum),
                                    None => (beat_phase, 1),
                                };
                                let force_phase =
                                    sync_mode == SyncMode::BpmAndBeatPhase && allow_phase_nudge;
                                let nudged = bridge.commit_tempo_and_phase(
                                    bpm,
                                    target_phase,
                                    phase_quantum,
                                    force_phase,
                                );
                                if let Ok(mut guard) = st.active_runtime.try_lock() {
                                    if let Some(ref mut rt) = *guard {
                                        rt.mark_local_link_committed(bpm, nudged);
                                    }
                                } else {
                                    pending_commit = Some((bpm, nudged));
                                }
                            }
                        } else {
                            pending_commit = None;
                        }
                        prev_link_peers = active_peers;
                    }

                    drop(st);
                    thread::sleep(Duration::from_millis(50));
                }
            });

        // Dedicated real-time audio/media/mixer pump thread completely decoupled from WebView UI!
        // Strictly O(1) device swaps: never opens OS audio streams and never joins displaced threads.
        let engine_weak = Arc::downgrade(&state);
        let _ = thread::Builder::new()
            .name("b2b-desktop-engine-loop".into())
            .spawn(move || {
                let mut capture: Option<LiveCapture> = None;
                let mut mic_capture: Option<LiveCapture> = None;
                let mut playback: Option<LivePlayback> = None;
                let mut broadcast: Option<LiveBroadcast> = None;

                let mut local_buf = vec![0.0f32; 960 * 2];
                let mut mic_buf = vec![0.0f32; 960 * 2];
                let idle_silence = vec![0.0f32; 960 * 2];
                let mut idle_master = vec![0.0f32; 960 * 2];
                let mut idle_master_booth = vec![0.0f32; 960 * 2];
                let mut idle_mic_mono = vec![0.0f32; 960];
                let mut idle_voice_cond = VoiceConditioner::new();
                let mut idle_ducker = MusicAutoDucker::new();
                let mut idle_local_air_gain = 0.0f32;
                let mut test_tone_buf = vec![0.0f32; 960 * 2];
                let mut booth_frames = vec![BoothFrame::default(); 960];
                let mut tick = 0u64;
                let mut next_tick = Instant::now();

                fn pack_booth_frames(
                    remote: &[f32],
                    local: &[f32],
                    master: &[f32],
                    partner_voice: &[f32],
                    out: &mut Vec<BoothFrame>,
                ) -> usize {
                    let frames = (remote
                        .len()
                        .min(local.len())
                        .min(master.len())
                        .min(partner_voice.len()))
                        / 2;
                    if out.len() < frames {
                        out.resize(frames, BoothFrame::default());
                    }
                    for f in 0..frames {
                        let i = f * 2;
                        out[f] = BoothFrame {
                            remote_l: remote[i],
                            remote_r: remote[i + 1],
                            local_l: local[i],
                            local_r: local[i + 1],
                            master_l: master[i],
                            master_r: master[i + 1],
                            voice_l: partner_voice[i],
                            voice_r: partner_voice[i + 1],
                        };
                    }
                    frames
                }

                loop {
                    let Some(st) = engine_weak.upgrade() else {
                        break;
                    };
                    if !st.running.load(Ordering::Relaxed) {
                        break;
                    }

                    // O(1) non-blocking pointer swap of pre-opened handles from `b2b-device-manager`;
                    // displaced handles are joined off-audio on `b2b-device-reaper` before any guard disarm!
                    while let Ok(swap) = swap_rx.try_recv() {
                        let mut retired = Vec::with_capacity(4);
                        if let Some(next_cap) = swap.new_capture {
                            if let Some(old) = std::mem::replace(&mut capture, next_cap) {
                                retired.push(RetiredAudioHandle::Capture(old));
                            }
                        }
                        if let Some(next_mic) = swap.new_mic_capture {
                            if let Some(old) = std::mem::replace(&mut mic_capture, next_mic) {
                                retired.push(RetiredAudioHandle::Capture(old));
                            }
                        }
                        if let Some(next_pb) = swap.new_playback {
                            if let Some(old) = std::mem::replace(&mut playback, next_pb) {
                                retired.push(RetiredAudioHandle::Playback(old));
                            }
                        }
                        if let Some(next_bc) = swap.new_broadcast {
                            if let Some(old) = std::mem::replace(&mut broadcast, next_bc) {
                                retired.push(RetiredAudioHandle::Broadcast(old));
                            }
                        }
                        let _ = retire_tx.send(RetireBatch {
                            handles: retired,
                            guard_gen: swap.guard_gen,
                            final_mon_conflict: swap.final_mon_conflict,
                            final_bc_conflict: swap.final_bc_conflict,
                        });
                    }

                    // Mirror live BroadcastStreamHandle health every tick (immediately detects USB unplug!)
                    let bc_healthy = broadcast
                        .as_ref()
                        .map(|b| b.handle.is_healthy())
                        .unwrap_or(false);
                    st.broadcast_stream_open
                        .store(bc_healthy, Ordering::Relaxed);

                    // Mirror Booth Mic health; if a USB mic unplugs at runtime, immediately disarm hot mic!
                    let mic_healthy = if let Some(ref mc) = mic_capture {
                        if mc.handle.last_error().is_some() {
                            st.talkback_ctrl.reset_live_safety();
                            false
                        } else {
                            !st.talkback_ctrl.is_same_device_blocked()
                        }
                    } else {
                        false
                    };
                    st.mic_stream_open.store(mic_healthy, Ordering::Relaxed);

                    // Surface live runtime capture errors (e.g. USB hot-unplug) into diagnostics
                    if let Some(ref cap) = capture {
                        if let Ok(mut g) = st.last_capture_error.try_lock() {
                            *g = cap.handle.last_error();
                        }
                    }

                    let mut frame_dur = Duration::from_millis(20);
                    let mut updated_snap: Option<EngineSnapshotDto> = None;

                    let handled_active = if let Ok(mut guard) = st.active_runtime.try_lock() {
                        if let Some(ref mut rt) = *guard {
                            let expected_len = rt.frame_size().interleaved_len();
                            frame_dur =
                                Duration::from_secs_f32(rt.frame_size().duration_ms() / 1000.0);
                            if local_buf.len() != expected_len {
                                local_buf.resize(expected_len, 0.0);
                            }
                            if mic_buf.len() != expected_len {
                                mic_buf.resize(expected_len, 0.0);
                            }
                            if let Some(ref mut cap) = capture {
                                let got = cap.rx.pop_slice(&mut local_buf);
                                if got < local_buf.len() {
                                    local_buf[got..].fill(0.0);
                                }
                            } else {
                                local_buf.fill(0.0);
                            }
                            let mic_slice: Option<&[f32]> = if mic_healthy {
                                if let Some(ref mut mc) = mic_capture {
                                    let got = mc.rx.pop_slice(&mut mic_buf);
                                    if got < mic_buf.len() {
                                        mic_buf[got..].fill(0.0);
                                    }
                                    Some(&mic_buf[..expected_len])
                                } else {
                                    None
                                }
                            } else {
                                None
                            };

                            if let Ok(out) = rt.process_tick_with_mic(&local_buf, mic_slice) {
                                if let Some(ref mut pb) = playback {
                                    let n = pack_booth_frames(
                                        out.remote_music,
                                        &local_buf,
                                        out.master_booth,
                                        out.partner_voice,
                                        &mut booth_frames,
                                    );
                                    let _ = pb.frame_tx.push_slice(&booth_frames[..n]);
                                }
                                if let Some(ref mut bc) = broadcast {
                                    let _ = bc.master_tx.push_slice(out.master_broadcast);
                                }
                            }
                            if tick % 25 == 0 {
                                rt.send_sync_pulse();
                            }
                            tick = tick.wrapping_add(1);
                            updated_snap = Some(st.build_runtime_snapshot(rt));
                            true
                        } else {
                            false
                        }
                    } else {
                        true
                    };

                    if handled_active {
                        idle_voice_cond.reset();
                        idle_local_air_gain = 0.0;
                    } else {
                        let idle_spc = 960usize;
                        let idle_len = idle_spc * 2;
                        if local_buf.len() != idle_len {
                            local_buf.resize(idle_len, 0.0);
                        }
                        if mic_buf.len() != idle_len {
                            mic_buf.resize(idle_len, 0.0);
                        }
                        if let Some(ref mut cap) = capture {
                            let got = cap.rx.pop_slice(&mut local_buf);
                            if got < local_buf.len() {
                                local_buf[got..].fill(0.0);
                            }
                        } else {
                            local_buf.fill(0.0);
                        }

                        // Solo Booth Mic soundcheck: shows silent input meter when Muted and
                        // allows testing ON AIR + -6 dB auto-ducking into OBS before a partner joins!
                        let (local_speaking, local_mic_db) = if mic_healthy {
                            if let Some(ref mut mc) = mic_capture {
                                let got = mc.rx.pop_slice(&mut mic_buf);
                                if got < mic_buf.len() {
                                    mic_buf[got..].fill(0.0);
                                }
                                idle_voice_cond.process_stereo_to_mono(
                                    &mic_buf[..idle_len],
                                    &mut idle_mic_mono[..idle_spc],
                                    &st.talkback_ctrl,
                                )
                            } else {
                                idle_voice_cond.reset();
                                idle_mic_mono.fill(0.0);
                                (false, METER_FLOOR_DBFS)
                            }
                        } else {
                            idle_voice_cond.reset();
                            idle_mic_mono.fill(0.0);
                            (false, METER_FLOOR_DBFS)
                        };
                        st.talkback_ctrl
                            .set_local_telemetry(local_speaking, local_mic_db);
                        st.talkback_ctrl
                            .set_partner_telemetry(false, false, METER_FLOOR_DBFS);

                        // Generate optional studio-safe -12 dBFS L -> R OBS check pulse BEFORE mixing
                        let tone_total = st.test_tone_total.load(Ordering::Acquire);
                        let tone_cur = st.test_tone_cursor.load(Ordering::Acquire);
                        let tone_overlay: Option<&[f32]> = if tone_total > 0 && tone_cur < tone_total
                        {
                            test_tone_buf.fill(0.0);
                            let wrote = generate_obs_test_pulse_block(
                                tone_cur,
                                tone_total,
                                INTERNAL_SAMPLE_RATE,
                                &mut test_tone_buf,
                            );
                            st.test_tone_cursor.fetch_add(wrote, Ordering::Release);
                            Some(&test_tone_buf[..idle_len])
                        } else {
                            None
                        };

                        if let Ok(mut im) = st.idle_mixer.lock() {
                            im.process_block_pre_broadcast(
                                &[&local_buf, &idle_silence],
                                tone_overlay,
                                &mut idle_master,
                            );

                            let local_to_broadcast = local_speaking && st.talkback_ctrl.is_on_air();
                            let duck_active =
                                local_to_broadcast && st.talkback_ctrl.is_ducking_enabled();
                            let gr_db =
                                idle_ducker.process_stereo_in_place(&mut idle_master, duck_active);
                            st.talkback_ctrl.set_ducking_gain_reduction_db(gr_db);

                            // Booth monitor excludes own local mic (zero self-echo!)
                            idle_master_booth.copy_from_slice(&idle_master);

                            let target_air = if local_to_broadcast { 1.0f32 } else { 0.0f32 };
                            if target_air > 0.0 || idle_local_air_gain > 1e-5 {
                                let smooth =
                                    1.0 - (-1.0 / (0.005 * INTERNAL_SAMPLE_RATE as f32)).exp();
                                for f in 0..idle_spc {
                                    idle_local_air_gain +=
                                        smooth * (target_air - idle_local_air_gain);
                                    let v = idle_mic_mono[f] * idle_local_air_gain;
                                    let i = f * 2;
                                    idle_master[i] =
                                        soft_limit_broadcast_sample(idle_master[i] + v);
                                    idle_master[i + 1] =
                                        soft_limit_broadcast_sample(idle_master[i + 1] + v);
                                }
                            }
                            im.finalize_master_meter(&idle_master);
                        }

                        if let Ok(mut ivm) = st.idle_virtual_master.lock() {
                            if let Some(ref mut vdev) = *ivm {
                                let _ = vdev.write_frames(&idle_master);
                            }
                        }
                        if let Some(ref mut bc) = broadcast {
                            let _ = bc.master_tx.push_slice(&idle_master);
                        }
                        if let Some(ref mut pb) = playback {
                            let n = pack_booth_frames(
                                &idle_silence,
                                &local_buf,
                                &idle_master_booth,
                                &idle_silence,
                                &mut booth_frames,
                            );
                            let _ = pb.frame_tx.push_slice(&booth_frames[..n]);
                        }
                        updated_snap = Some(st.build_idle_snapshot());
                    }

                    if let Some(snap) = updated_snap {
                        if let Ok(mut c) = st.cached_snapshot.try_lock() {
                            *c = snap;
                        }
                    }

                    drop(st);

                    // Monotonic Instant pacing (zero cumulative sleep drift!)
                    next_tick += frame_dur;
                    let now = Instant::now();
                    if now < next_tick {
                        thread::sleep(next_tick - now);
                    } else if now.duration_since(next_tick) > Duration::from_millis(100) {
                        next_tick = now;
                    }
                }
            });

        state
    }

    #[allow(clippy::too_many_arguments)]
    fn initial_placeholder_snapshot(
        profile: AudioQualityProfile,
        rec_fmt: RecordingFormat,
        sync_role: SyncRole,
        sync_mode: SyncMode,
        sync_tempo_following: bool,
        link_enabled: bool,
        monitor_ctrl: &MonitorControls,
        talkback_ctrl: &TalkbackControls,
        mic_id: &str,
        mic_name: &str,
        bc_meta: &BroadcastRoutingMeta,
        bc_feedback_blocked: bool,
        bc_same_as_monitor: bool,
    ) -> EngineSnapshotDto {
        EngineSnapshotDto {
            session_active: false,
            room_code: None,
            invite_url: None,
            is_host: true,
            dj1_name: "Local Booth".into(),
            dj2_name: None,
            transport_state: format!("{:?}", TransportState::New),
            connection_type: ConnectionType::Disconnected.as_str().to_string(),
            rtt_ms: None,
            estimated_one_way_network_delay_ms: None,
            estimated_total_audio_latency_ms: None,
            jitter_ms: 0.0,
            packet_loss_pct: 0.0,
            bitrate_kbps: profile.config().target_bitrate_bps / 1000,
            warning_poor_network: false,
            quality_profile: profile.as_str().to_string(),
            dj1_gain_db: 0.0,
            dj1_muted: false,
            dj1_solo: false,
            dj1_meter: StereoMeterSnapshot::default().into(),
            dj2_gain_db: 0.0,
            dj2_muted: false,
            dj2_solo: false,
            dj2_meter: StereoMeterSnapshot::default().into(),
            master_gain_db: 0.0,
            master_muted: false,
            limiter_enabled: false,
            limiter_gr_db: 0.0,
            master_meter: StereoMeterSnapshot::default().into(),
            monitor_mode: monitor_ctrl.mode().as_str().to_string(),
            remote_monitor_gain_db: monitor_ctrl.remote_gain_db(),
            local_monitor_gain_db: monitor_ctrl.local_monitor_gain_db(),
            master_monitor_gain_db: monitor_ctrl.master_monitor_gain_db(),
            monitor_hear_remote: monitor_ctrl.is_hear_remote(),
            monitor_hear_local: monitor_ctrl.is_hear_local(),
            monitor_muted: monitor_ctrl.is_muted(),
            monitor_feedback_blocked: monitor_ctrl.is_feedback_currently_blocked(),
            monitor_loopback_conflict: monitor_ctrl.is_feedback_guard_active(),
            mic_device_id: mic_id.to_string(),
            mic_device_name: mic_name.to_string(),
            mic_stream_open: false,
            mic_same_as_dj_input: talkback_ctrl.is_same_device_blocked(),
            talkback_mode: talkback_ctrl.mode().as_str().to_string(),
            talkback_ptt_active: talkback_ctrl.is_ptt_active(),
            talkback_on_air: talkback_ctrl.is_on_air(),
            talkback_allow_partner_on_air: talkback_ctrl.is_allow_partner_on_air(),
            talkback_ducking_enabled: talkback_ctrl.is_ducking_enabled(),
            talkback_gate_preset: talkback_ctrl.gate_preset().as_str().to_string(),
            talkback_mic_gain_db: talkback_ctrl.mic_gain_db(),
            talkback_partner_gain_db: talkback_ctrl.partner_voice_gain_db(),
            talkback_partner_muted: talkback_ctrl.is_partner_voice_muted(),
            talkback_local_speaking: false,
            talkback_local_level_db: METER_FLOOR_DBFS,
            talkback_partner_speaking: false,
            talkback_partner_on_air: false,
            talkback_partner_level_db: METER_FLOOR_DBFS,
            talkback_ducking_gr_db: 0.0,
            recording_active: false,
            recording_format: rec_fmt.as_str().to_string(),
            recording_frames: 0,
            b2b_master_installed: false,
            broadcast_output_id: bc_meta.output_id.clone(),
            broadcast_output_name: bc_meta.output_name.clone(),
            broadcast_output_kind: bc_meta.kind.as_str().to_string(),
            broadcast_obs_source_hint: bc_meta.obs_source_hint.clone(),
            broadcast_output_active: false,
            broadcast_same_as_monitor: bc_same_as_monitor,
            broadcast_feedback_blocked: bc_feedback_blocked,
            broadcast_test_tone_active: false,
            virtual_cable_detected_name: bc_meta.virtual_cable_detected_name.clone(),
            livestream_device_ready: false,
            livestream_audio_active: false,
            obs_detected: false,
            livestream_label: "Broadcast Output: Off (OBS App Capture / 3-Track Rec Ready)".into(),
            sync_role: sync_role.as_str().to_string(),
            sync_mode: sync_mode.as_str().to_string(),
            sync_tempo_following,
            sync_bpm: 0.0,
            sync_beat_phase: 0.0,
            sync_bar_position: None,
            sync_clock_quality: 0.0,
            sync_confidence: 0.0,
            sync_provenance: "unavailable".into(),
            link_enabled,
            link_peers_connected: 0,
            link_local_bpm: 0.0,
            link_override_paused: false,
            link_local_override_bpm: None,
        }
    }

    /// Recompute broadcast labels, same-device notice, mic collision guard, and eagerly arm (`true`)
    /// any newly detected feedback-loop guard from cached OS device inventories (zero syscalls).
    /// Disarming (`false`) is strictly deferred to `b2b-device-reaper` AFTER displaced audio
    /// streams have been joined so there is zero feedback window during device swaps.
    pub fn recompute_routing_guards_eager_arm(&self) {
        let in_id = self.selected_input_id.lock().unwrap().clone();
        let out_id = self.selected_output_id.lock().unwrap().clone();
        let bc_id = self.selected_broadcast_output_id.lock().unwrap().clone();
        let mic_id = self.selected_mic_id.lock().unwrap().clone();
        let inputs = self.cached_inputs.lock().unwrap().clone();
        let outputs = self.cached_outputs.lock().unwrap().clone();

        let in_ref = find_capture_ref(&in_id, &inputs);
        let mon_conflict = is_audio_feedback_conflict(in_ref, &in_id, &out_id, &outputs);
        let bc_conflict = is_audio_feedback_conflict(in_ref, &in_id, &bc_id, &outputs);
        let same_out = is_same_playback_device(&bc_id, &out_id, &outputs);
        let meta = compute_broadcast_meta(&bc_id, &in_id, &inputs, &outputs);
        let mic_same = is_same_input_device(&mic_id, &in_id, &inputs);
        let mic_name = resolve_mic_display_name(&mic_id, &inputs);

        self.talkback_ctrl.set_same_device_blocked(mic_same);
        if mic_same {
            self.talkback_ctrl.reset_live_safety();
        }
        if let Ok(mut mn) = self.mic_device_name.lock() {
            *mn = mic_name;
        }
        if mon_conflict {
            self.monitor_ctrl.set_feedback_guard_active(true);
        }
        if bc_conflict {
            self.broadcast_feedback_blocked
                .store(true, Ordering::Release);
        }
        self.broadcast_same_as_monitor
            .store(same_out, Ordering::Relaxed);
        if let Ok(mut g) = self.broadcast_meta.lock() {
            *g = meta;
        }
    }

    /// Hot-swap DJ capture input & Local Monitoring output devices off-audio, updating guards & preferences.
    pub fn set_audio_devices(&self, input_id: String, output_id: String) -> EngineSnapshotDto {
        *self.selected_input_id.lock().unwrap() = input_id.clone();
        *self.selected_output_id.lock().unwrap() = output_id.clone();
        let guard_gen = self.routing_guard_gen.fetch_add(1, Ordering::AcqRel) + 1;
        // Eager-arm immediately before handing off to `b2b-device-manager`; disarm only after old stream exits!
        self.recompute_routing_guards_eager_arm();
        if let Ok(tx) = self.audio_cmd_tx.lock() {
            let _ = tx.send(AudioDeviceCmd::SetDevices {
                input_id: input_id.clone(),
                output_id: output_id.clone(),
                guard_gen,
            });
        }
        let in_copy = input_id.clone();
        let out_copy = output_id.clone();
        self.update_preferences_debounced(|p| {
            p.selected_input_id = in_copy;
            p.selected_output_id = out_copy;
        });
        self.log.info(
            "audio",
            format!("Selected capture='{}', monitor='{}'", input_id, output_id),
        );
        self.refresh_snapshot_now()
    }

    /// Hot-swap the optional DJ Booth Talkback microphone input (`"none"` disables mic capture).
    /// Always resets live mic mode to Muted & Booth Intercom for broadcast safety on device switch!
    pub fn set_mic_device(&self, mic_id: String) -> EngineSnapshotDto {
        let normalized = {
            let t = mic_id.trim();
            if t.is_empty() || t.eq_ignore_ascii_case("none") {
                "none".to_string()
            } else {
                t.to_string()
            }
        };
        *self.selected_mic_id.lock().unwrap() = normalized.clone();
        self.talkback_ctrl.reset_live_safety();
        let guard_gen = self.routing_guard_gen.fetch_add(1, Ordering::AcqRel) + 1;
        self.recompute_routing_guards_eager_arm();
        if let Ok(tx) = self.audio_cmd_tx.lock() {
            let _ = tx.send(AudioDeviceCmd::SetMicDevice {
                mic_id: normalized.clone(),
                guard_gen,
            });
        }
        let saved = normalized.clone();
        self.update_preferences_debounced(|p| p.selected_mic_id = saved);
        self.log.info(
            "audio",
            format!("Selected Booth Talkback Mic='{}'", normalized),
        );
        self.refresh_snapshot_now()
    }

    /// Hot-swap the dedicated Master Broadcast Output playback device (`"none"` disables it).
    pub fn set_broadcast_output(&self, output_id: String) -> EngineSnapshotDto {
        let normalized = {
            let t = output_id.trim();
            if t.is_empty() || t.eq_ignore_ascii_case("none") {
                "none".to_string()
            } else {
                t.to_string()
            }
        };
        *self.selected_broadcast_output_id.lock().unwrap() = normalized.clone();
        let guard_gen = self.routing_guard_gen.fetch_add(1, Ordering::AcqRel) + 1;
        self.recompute_routing_guards_eager_arm();
        if let Ok(tx) = self.audio_cmd_tx.lock() {
            let _ = tx.send(AudioDeviceCmd::SetBroadcastOutput {
                output_id: normalized.clone(),
                guard_gen,
            });
        }
        let saved = normalized.clone();
        self.update_preferences_debounced(|p| p.selected_broadcast_output_id = saved);
        self.log.info(
            "audio",
            format!("Selected Master Broadcast Output='{}'", normalized),
        );
        self.refresh_snapshot_now()
    }

    /// Re-scan OS inputs & playback outputs, find a safe virtual cable (VB-Cable on Windows,
    /// BlackHole 2ch on macOS) that does not loop back into the active capture input, and
    /// automatically select it as the Master Broadcast Output if found.
    pub fn auto_detect_and_select_virtual_cable(&self) -> Option<DeviceDto> {
        let ins = enumerate_input_devices();
        let outs = enumerate_output_devices();
        let in_id = self.selected_input_id.lock().unwrap().clone();
        let in_ref = find_capture_ref(&in_id, &ins);
        let found = detect_preferred_virtual_cable_safe(&outs, in_ref, &in_id).cloned();
        if let Ok(mut g) = self.cached_inputs.lock() {
            *g = ins;
        }
        if let Ok(mut g) = self.cached_outputs.lock() {
            *g = outs;
        }
        if let Some(dev) = found {
            let dto = DeviceDto {
                id: dev.id.clone(),
                name: dev.name.clone(),
                host_api: dev.host_api.clone(),
                kind: "PlaybackOutput".into(),
                channels: dev.channels,
                sample_rate: dev.default_sample_rate,
                is_default: dev.is_default,
                is_b2b_master: false,
            };
            let _ = self.set_broadcast_output(dev.id);
            Some(dto)
        } else {
            self.recompute_routing_guards_eager_arm();
            let _ = self.refresh_snapshot_now();
            None
        }
    }

    /// Trigger a studio-safe `-12 dBFS` 2-second Left -> Right stereo check pulse on the Master
    /// Broadcast Bus so DJs can verify OBS Studio meters before going live. Refuses while live,
    /// while feedback-guarded, or when no broadcast destination will actually receive the pulse!
    pub fn trigger_broadcast_test_tone(&self) -> Result<EngineSnapshotDto, String> {
        if self.active_runtime.lock().unwrap().is_some() {
            return Err(
                "Test OBS Feed is disabled while a live B2B session is active so it can never interrupt your set."
                    .into(),
            );
        }
        let cable_hint = if cfg!(target_os = "macos") {
            "BlackHole 2ch"
        } else {
            "VB-Cable ('CABLE Input')"
        };
        let bc_meta = self.broadcast_meta.lock().unwrap().clone();
        if bc_meta.kind != BroadcastDeviceKind::None {
            if self.broadcast_feedback_blocked.load(Ordering::Relaxed) {
                return Err(format!(
                    "Master Broadcast Output is currently muted by the Feedback-Loop Guard. Pick {} or a separate output in Step 5 first.",
                    cable_hint
                ));
            }
            if !self.broadcast_stream_open.load(Ordering::Relaxed) {
                return Err(format!(
                    "Master Broadcast Output '{}' is currently unavailable or disconnected. Check the device in Step 5 and click Refresh.",
                    bc_meta.output_name
                ));
            }
        } else if !self.b2b_master_installed.load(Ordering::Relaxed)
            && self.monitor_ctrl.mode() != MonitorSourceMode::MasterMix
        {
            return Err(format!(
                "Master Broadcast Output is Off. Pick {} or a spare output in Step 5 — OR switch Booth Monitor (Step 2) to 'Master Mix' for OBS Application Audio Capture — before running Test OBS Feed.",
                cable_hint
            ));
        }
        let total = INTERNAL_SAMPLE_RATE * 2; // 2.0 seconds (1s Left, 1s Right)
        self.test_tone_cursor.store(0, Ordering::Release);
        self.test_tone_total.store(total, Ordering::Release);
        self.log
            .info("audio", "Triggered 2-second -12 dBFS L->R OBS check pulse");
        Ok(self.refresh_snapshot_now())
    }

    fn cancel_broadcast_test_tone(&self) {
        self.test_tone_total.store(0, Ordering::Release);
        self.test_tone_cursor.store(0, Ordering::Release);
    }

    fn is_test_tone_active(&self) -> bool {
        let total = self.test_tone_total.load(Ordering::Acquire);
        let cur = self.test_tone_cursor.load(Ordering::Acquire);
        total > 0 && cur < total
    }

    /// Compute honest, platform-aware, jargon-free livestream readiness & status label without syscalls.
    fn resolve_livestream_view(
        &self,
        master_meter: &StereoMeterSnapshot,
        shm_stats: Option<b2b_virtual_audio::VirtualAudioStats>,
        recording_active: bool,
        b2b_master_installed: bool,
        obs_detected: bool,
        bc_meta: &BroadcastRoutingMeta,
    ) -> (bool, bool, String) {
        let bc_open = self.broadcast_stream_open.load(Ordering::Relaxed);
        let bc_blocked = self.broadcast_feedback_blocked.load(Ordering::Relaxed);
        let tone_active = self.is_test_tone_active();
        let has_signal = !master_meter.silent || tone_active;

        // If a dedicated Master Broadcast Output playback device is selected, report its true live state
        if bc_meta.kind != BroadcastDeviceKind::None {
            if bc_blocked {
                return (
                    false,
                    false,
                    "Broadcast Paused — Loopback Feedback Blocked".into(),
                );
            }
            if !bc_open {
                return (
                    false,
                    false,
                    format!("Broadcast Output Unavailable ({})", bc_meta.output_name),
                );
            }
            let label = if recording_active && has_signal {
                format!("Recording Active -> {}", bc_meta.output_name)
            } else if !has_signal {
                format!("Ready -> {} (No Signal Yet)", bc_meta.output_name)
            } else if obs_detected {
                format!("Sending 48 kHz Stereo -> {} (OBS Detected)", bc_meta.output_name)
            } else {
                format!("Sending 48 kHz Stereo -> {}", bc_meta.output_name)
            };
            return (true, has_signal, label);
        }

        // If a power user on macOS/Linux previously installed the optional B2B Master device, honor it cleanly
        #[cfg(not(target_os = "windows"))]
        if b2b_master_installed {
            let ls = evaluate_livestream_status_with_probes(
                master_meter,
                shm_stats,
                recording_active,
                true,
                obs_detected,
            );
            return (
                ls.device_ready,
                ls.audio_active || (ls.device_ready && tone_active),
                ls.state_label,
            );
        }
        #[cfg(target_os = "windows")]
        let _ = (shm_stats, b2b_master_installed);

        // Unified calm, jargon-free default when Broadcast Output is Off on Windows, macOS, and Linux
        if recording_active && has_signal {
            return (true, true, "Recording Active (3-Track WAV/FLAC)".into());
        }
        let cable_name = if cfg!(target_os = "macos") {
            "BlackHole 2ch"
        } else {
            "VB-Cable"
        };
        let label = if obs_detected {
            format!(
                "Broadcast Output: Off (Use OBS App Capture or Pick {} in Step 5)",
                cable_name
            )
        } else {
            "Broadcast Output: Off (OBS App Capture / 3-Track Rec Ready)".into()
        };
        (false, false, label)
    }

    /// Update local preferences in memory and queue a debounced background disk write
    /// (zero synchronous `fsync` on UI / high-frequency slider drags!).
    pub fn update_preferences_debounced<F: FnOnce(&mut DesktopPreferences)>(&self, edit: F) {
        {
            let mut guard = self.preferences.lock().unwrap();
            edit(&mut guard);
        }
        if let Ok(mut ts) = self.prefs_last_edit.lock() {
            *ts = Some(Instant::now());
        }
        self.prefs_dirty.store(true, Ordering::Release);
    }

    /// Update and immediately persist local preferences for infrequent discrete settings changes.
    pub fn update_preferences<F: FnOnce(&mut DesktopPreferences)>(&self, edit: F) {
        {
            let mut guard = self.preferences.lock().unwrap();
            edit(&mut guard);
        }
        self.prefs_dirty.store(false, Ordering::Release);
        // Serialize disk writes and always save the latest in-memory snapshot (M6)
        let _io_guard = self.preferences_io_lock.lock().unwrap();
        let latest = self.preferences.lock().unwrap().clone();
        if let Err(err) = save_preferences(&latest) {
            self.log.warn("settings", err);
        }
    }

    /// Lock-free (with respect to `active_runtime`) leaf patch of Booth Monitor fields inside
    /// `cached_snapshot` so 60 Hz monitor slider drags NEVER contend with the real-time audio loop!
    pub fn patch_cached_monitor_snapshot(&self) -> EngineSnapshotDto {
        let mut snap = self.cached_snapshot.lock().unwrap();
        snap.monitor_mode = self.monitor_ctrl.mode().as_str().to_string();
        snap.remote_monitor_gain_db = self.monitor_ctrl.remote_gain_db();
        snap.local_monitor_gain_db = self.monitor_ctrl.local_monitor_gain_db();
        snap.master_monitor_gain_db = self.monitor_ctrl.master_monitor_gain_db();
        snap.monitor_hear_remote = self.monitor_ctrl.is_hear_remote();
        snap.monitor_hear_local = self.monitor_ctrl.is_hear_local();
        snap.monitor_muted = self.monitor_ctrl.is_muted();
        snap.monitor_feedback_blocked = self.monitor_ctrl.is_feedback_currently_blocked();
        snap.monitor_loopback_conflict = self.monitor_ctrl.is_feedback_guard_active();
        snap.clone()
    }

    /// Lock-free (with respect to `active_runtime`) leaf patch of Booth Talkback fields inside
    /// `cached_snapshot` so Push-to-Talk presses and mic sliders respond instantaneously!
    pub fn patch_cached_talkback_snapshot(&self) -> EngineSnapshotDto {
        let mut snap = self.cached_snapshot.lock().unwrap();
        snap.mic_same_as_dj_input = self.talkback_ctrl.is_same_device_blocked();
        snap.talkback_mode = self.talkback_ctrl.mode().as_str().to_string();
        snap.talkback_ptt_active = self.talkback_ctrl.is_ptt_active();
        snap.talkback_on_air = self.talkback_ctrl.is_on_air();
        snap.talkback_allow_partner_on_air = self.talkback_ctrl.is_allow_partner_on_air();
        snap.talkback_ducking_enabled = self.talkback_ctrl.is_ducking_enabled();
        snap.talkback_gate_preset = self.talkback_ctrl.gate_preset().as_str().to_string();
        snap.talkback_mic_gain_db = self.talkback_ctrl.mic_gain_db();
        snap.talkback_partner_gain_db = self.talkback_ctrl.partner_voice_gain_db();
        snap.talkback_partner_muted = self.talkback_ctrl.is_partner_voice_muted();
        snap.talkback_local_speaking = self.talkback_ctrl.is_local_speaking();
        snap.talkback_local_level_db = self.talkback_ctrl.local_level_db();
        snap.talkback_partner_speaking = self.talkback_ctrl.is_partner_speaking();
        snap.talkback_partner_on_air = self.talkback_ctrl.is_partner_on_air_active();
        snap.talkback_partner_level_db = self.talkback_ctrl.partner_level_db();
        snap.talkback_ducking_gr_db = self.talkback_ctrl.ducking_gain_reduction_db();
        snap.clone()
    }

    pub fn saved_preferences(&self) -> DesktopPreferences {
        self.preferences.lock().unwrap().clone()
    }

    pub fn set_ableton_link_enabled(&self, enabled: bool) -> Result<EngineSnapshotDto, String> {
        let Some(ref bridge) = self.link_bridge else {
            return Err("Native Ableton Link engine is unavailable on this build.".into());
        };
        bridge.set_enabled(enabled);
        let st = bridge.capture_state(4);
        if let Ok(mut cache) = self.link_state_cache.lock() {
            *cache = st;
        }
        self.update_preferences(|p| p.ableton_link_enabled = enabled);
        self.log.info(
            "sync",
            format!(
                "Ableton Link Bridge {} (local peers: {})",
                if enabled { "ENABLED" } else { "DISABLED" },
                st.num_peers
            ),
        );
        Ok(self.refresh_snapshot_now())
    }

    pub fn handoff_tempo_lead(&self, take_lead: bool) -> Result<EngineSnapshotDto, String> {
        let link_st = self
            .link_state_cache
            .lock()
            .map(|g| *g)
            .unwrap_or_default();
        let new_role = {
            let mut guard = self.active_runtime.lock().unwrap();
            if let Some(ref mut rt) = *guard {
                let role = rt.handoff_tempo_lead(take_lead);
                // Seed fresh local Link tempo immediately when claiming Tempo Lead (H2)
                if take_lead
                    && link_st.enabled
                    && link_st.num_peers > 0
                    && (40.0..=260.0).contains(&link_st.bpm)
                {
                    rt.ingest_local_link_timeline(SyncTimelineSnapshot {
                        bpm: link_st.bpm,
                        beat_phase: link_st.beat_phase,
                        bar_position: Some(link_st.bar_phase),
                        quantum: 4,
                        playback_state: PlaybackState::Playing,
                        source_timestamp_us: 0,
                        clock_quality: 1.0,
                        confidence: 0.96,
                        provenance: SyncProvenance::LocalLinkBridge,
                    });
                }
                role
            } else if take_lead {
                SyncRole::Master
            } else {
                SyncRole::Follower
            }
        };
        *self.idle_sync_role.lock().unwrap() = new_role;
        if new_role == SyncRole::Follower {
            *self.idle_sync_tempo_following.lock().unwrap() = true;
        }
        self.update_preferences(|p| {
            p.sync_role = new_role.as_str().to_string();
            if new_role == SyncRole::Follower {
                p.sync_tempo_following = true;
            }
        });
        Ok(self.refresh_snapshot_now())
    }

    pub fn relock_sync_to_partner(&self) -> EngineSnapshotDto {
        if let Ok(mut guard) = self.active_runtime.lock() {
            if let Some(ref mut rt) = *guard {
                rt.relock_sync_to_partner();
            }
        }
        self.log
            .info("sync", "Re-locked local Ableton Link tempo to remote partner");
        self.refresh_snapshot_now()
    }

    fn build_runtime_snapshot(&self, rt: &B2BPeerRuntime) -> EngineSnapshotDto {
        let profile = *self.quality_profile.lock().unwrap();
        let rec_fmt = *self.recording_format.lock().unwrap();
        let installed = self.b2b_master_installed.load(Ordering::Relaxed);
        let obs = self.obs_detected.load(Ordering::Relaxed);
        let link_st = self
            .link_state_cache
            .lock()
            .map(|g| *g)
            .unwrap_or_default();
        let bc_meta = self.broadcast_meta.lock().unwrap().clone();

        let net: NetworkMetrics = rt.network_metrics();
        let mix = rt.mixer_meters();
        let shm_stats = rt.virtual_master.as_ref().map(|v| v.stats());
        let rec_active = rt.recorder.as_ref().map(|r| r.is_active()).unwrap_or(false);
        let (ls_ready, ls_active, ls_label) = self.resolve_livestream_view(
            &mix.master,
            shm_stats,
            rec_active,
            installed,
            obs,
            &bc_meta,
        );
        let sync: SyncTimelineSnapshot = rt.projected_sync_timeline();
        let jb = rt.buffer_health();

        let total_audio_lat = net
            .estimated_one_way_network_delay_ms
            .map(|ow| ow + jb.current_depth_ms + 37.0);
        let dj1_name = rt
            .session
            .participants
            .iter()
            .find(|p| p.peer_id == rt.session.local_peer_id)
            .map(|p| p.dj_name.clone())
            .unwrap_or_else(|| "Local Booth".into());
        let dj2_name = rt
            .session
            .participants
            .iter()
            .find(|p| p.peer_id != rt.session.local_peer_id)
            .map(|p| p.dj_name.clone());

        let bc_open = self.broadcast_stream_open.load(Ordering::Relaxed);
        let bc_blocked = self.broadcast_feedback_blocked.load(Ordering::Relaxed);
        let bc_same = self.broadcast_same_as_monitor.load(Ordering::Relaxed);
        let mic_id = self.selected_mic_id.lock().unwrap().clone();
        let mic_name = self.mic_device_name.lock().unwrap().clone();
        let mic_open = self.mic_stream_open.load(Ordering::Relaxed);

        EngineSnapshotDto {
            session_active: true,
            room_code: Some(rt.session.room_code.clone()),
            invite_url: Some(rt.session.invite_url.clone()),
            is_host: rt.session.is_host,
            dj1_name,
            dj2_name,
            transport_state: format!("{:?}", net.state),
            connection_type: net.connection_type.as_str().to_string(),
            rtt_ms: net.rtt_ms,
            estimated_one_way_network_delay_ms: net.estimated_one_way_network_delay_ms,
            estimated_total_audio_latency_ms: total_audio_lat,
            jitter_ms: net.jitter_ms,
            packet_loss_pct: net.packet_loss_pct,
            bitrate_kbps: net.current_bitrate_bps / 1000,
            warning_poor_network: net.warning_poor_network,
            quality_profile: profile.as_str().to_string(),
            dj1_gain_db: rt.dj1_controls().gain_db(),
            dj1_muted: rt.dj1_controls().is_muted(),
            dj1_solo: rt.dj1_controls().is_solo(),
            dj1_meter: mix
                .channels
                .first()
                .map(|(_, m)| (*m).into())
                .unwrap_or_else(|| StereoMeterSnapshot::default().into()),
            dj2_gain_db: rt.dj2_controls().gain_db(),
            dj2_muted: rt.dj2_controls().is_muted(),
            dj2_solo: rt.dj2_controls().is_solo(),
            dj2_meter: mix
                .channels
                .get(1)
                .map(|(_, m)| (*m).into())
                .unwrap_or_else(|| StereoMeterSnapshot::default().into()),
            master_gain_db: rt.master_controls().gain_db(),
            master_muted: rt.master_controls().is_muted(),
            limiter_enabled: rt.master_controls().is_limiter_enabled(),
            limiter_gr_db: mix.limiter_gain_reduction_db,
            master_meter: mix.master.into(),
            monitor_mode: rt.monitor_controls.mode().as_str().to_string(),
            remote_monitor_gain_db: rt.monitor_controls.remote_gain_db(),
            local_monitor_gain_db: rt.monitor_controls.local_monitor_gain_db(),
            master_monitor_gain_db: rt.monitor_controls.master_monitor_gain_db(),
            monitor_hear_remote: rt.monitor_controls.is_hear_remote(),
            monitor_hear_local: rt.monitor_controls.is_hear_local(),
            monitor_muted: rt.monitor_controls.is_muted(),
            monitor_feedback_blocked: rt.monitor_controls.is_feedback_currently_blocked(),
            monitor_loopback_conflict: rt.monitor_controls.is_feedback_guard_active(),
            mic_device_id: mic_id,
            mic_device_name: mic_name,
            mic_stream_open: mic_open,
            mic_same_as_dj_input: rt.talkback_controls.is_same_device_blocked(),
            talkback_mode: rt.talkback_controls.mode().as_str().to_string(),
            talkback_ptt_active: rt.talkback_controls.is_ptt_active(),
            talkback_on_air: rt.talkback_controls.is_on_air(),
            talkback_allow_partner_on_air: rt.talkback_controls.is_allow_partner_on_air(),
            talkback_ducking_enabled: rt.talkback_controls.is_ducking_enabled(),
            talkback_gate_preset: rt.talkback_controls.gate_preset().as_str().to_string(),
            talkback_mic_gain_db: rt.talkback_controls.mic_gain_db(),
            talkback_partner_gain_db: rt.talkback_controls.partner_voice_gain_db(),
            talkback_partner_muted: rt.talkback_controls.is_partner_voice_muted(),
            talkback_local_speaking: rt.talkback_controls.is_local_speaking(),
            talkback_local_level_db: rt.talkback_controls.local_level_db(),
            talkback_partner_speaking: rt.talkback_controls.is_partner_speaking(),
            talkback_partner_on_air: rt.talkback_controls.is_partner_on_air_active(),
            talkback_partner_level_db: rt.talkback_controls.partner_level_db(),
            talkback_ducking_gr_db: rt.talkback_controls.ducking_gain_reduction_db(),
            recording_active: rec_active,
            recording_format: rec_fmt.as_str().to_string(),
            recording_frames: rt
                .recorder
                .as_ref()
                .map(|r| r.frames_written())
                .unwrap_or(0),
            b2b_master_installed: installed,
            broadcast_output_id: bc_meta.output_id,
            broadcast_output_name: bc_meta.output_name,
            broadcast_output_kind: bc_meta.kind.as_str().to_string(),
            broadcast_obs_source_hint: bc_meta.obs_source_hint,
            broadcast_output_active: bc_meta.kind != BroadcastDeviceKind::None
                && bc_open
                && !bc_blocked,
            broadcast_same_as_monitor: bc_same,
            broadcast_feedback_blocked: bc_blocked,
            broadcast_test_tone_active: false,
            virtual_cable_detected_name: bc_meta.virtual_cable_detected_name,
            livestream_device_ready: ls_ready,
            livestream_audio_active: ls_active,
            obs_detected: obs,
            livestream_label: ls_label,
            sync_role: rt.sync_engine.role().as_str().to_string(),
            sync_mode: rt.sync_engine.sync_mode().as_str().to_string(),
            sync_tempo_following: rt.sync_engine.is_tempo_following(),
            sync_bpm: sync.bpm,
            sync_beat_phase: sync.beat_phase,
            sync_bar_position: sync.bar_position,
            sync_clock_quality: sync.clock_quality,
            sync_confidence: sync.confidence,
            sync_provenance: sync.provenance.as_str().to_string(),
            link_enabled: link_st.enabled,
            link_peers_connected: link_st.num_peers,
            link_local_bpm: link_st.bpm,
            link_override_paused: rt.sync_engine.is_override_paused(),
            link_local_override_bpm: rt.sync_engine.local_override_bpm(),
        }
    }

    fn build_idle_snapshot(&self) -> EngineSnapshotDto {
        let profile = *self.quality_profile.lock().unwrap();
        let rec_fmt = *self.recording_format.lock().unwrap();
        let sync_role = *self.idle_sync_role.lock().unwrap();
        let sync_mode = *self.idle_sync_mode.lock().unwrap();
        let sync_follow = *self.idle_sync_tempo_following.lock().unwrap();
        let installed = self.b2b_master_installed.load(Ordering::Relaxed);
        let obs = self.obs_detected.load(Ordering::Relaxed);
        let link_st = self
            .link_state_cache
            .lock()
            .map(|g| *g)
            .unwrap_or_default();
        let bc_meta = self.broadcast_meta.lock().unwrap().clone();

        let idle_snap = self.idle_mixer.lock().unwrap().meter_snapshot();
        let shm_stats = self
            .idle_virtual_master
            .lock()
            .unwrap()
            .as_ref()
            .map(|v| v.stats());
        let (ls_ready, ls_active, ls_label) = self.resolve_livestream_view(
            &idle_snap.master,
            shm_stats,
            false,
            installed,
            obs,
            &bc_meta,
        );

        let bc_open = self.broadcast_stream_open.load(Ordering::Relaxed);
        let bc_blocked = self.broadcast_feedback_blocked.load(Ordering::Relaxed);
        let bc_same = self.broadcast_same_as_monitor.load(Ordering::Relaxed);
        let mic_id = self.selected_mic_id.lock().unwrap().clone();
        let mic_name = self.mic_device_name.lock().unwrap().clone();
        let mic_open = self.mic_stream_open.load(Ordering::Relaxed);

        // Solo Local Link Soundcheck: expose live BPM & 4-beat bar phase even before a partner joins!
        let local_link_live = link_st.enabled && link_st.num_peers > 0 && link_st.bpm >= 40.0;

        EngineSnapshotDto {
            session_active: false,
            room_code: None,
            invite_url: None,
            is_host: true,
            dj1_name: "Local Booth".into(),
            dj2_name: None,
            transport_state: format!("{:?}", TransportState::New),
            connection_type: ConnectionType::Disconnected.as_str().to_string(),
            rtt_ms: None,
            estimated_one_way_network_delay_ms: None,
            estimated_total_audio_latency_ms: None,
            jitter_ms: 0.0,
            packet_loss_pct: 0.0,
            bitrate_kbps: profile.config().target_bitrate_bps / 1000,
            warning_poor_network: false,
            quality_profile: profile.as_str().to_string(),
            dj1_gain_db: self.dj1_ctrl.gain_db(),
            dj1_muted: self.dj1_ctrl.is_muted(),
            dj1_solo: self.dj1_ctrl.is_solo(),
            dj1_meter: idle_snap
                .channels
                .first()
                .map(|(_, m)| (*m).into())
                .unwrap_or_else(|| StereoMeterSnapshot::default().into()),
            dj2_gain_db: self.dj2_ctrl.gain_db(),
            dj2_muted: self.dj2_ctrl.is_muted(),
            dj2_solo: self.dj2_ctrl.is_solo(),
            dj2_meter: StereoMeterSnapshot::default().into(),
            master_gain_db: self.master_ctrl.gain_db(),
            master_muted: self.master_ctrl.is_muted(),
            limiter_enabled: self.master_ctrl.is_limiter_enabled(),
            limiter_gr_db: idle_snap.limiter_gain_reduction_db,
            master_meter: idle_snap.master.into(),
            monitor_mode: self.monitor_ctrl.mode().as_str().to_string(),
            remote_monitor_gain_db: self.monitor_ctrl.remote_gain_db(),
            local_monitor_gain_db: self.monitor_ctrl.local_monitor_gain_db(),
            master_monitor_gain_db: self.monitor_ctrl.master_monitor_gain_db(),
            monitor_hear_remote: self.monitor_ctrl.is_hear_remote(),
            monitor_hear_local: self.monitor_ctrl.is_hear_local(),
            monitor_muted: self.monitor_ctrl.is_muted(),
            monitor_feedback_blocked: self.monitor_ctrl.is_feedback_currently_blocked(),
            monitor_loopback_conflict: self.monitor_ctrl.is_feedback_guard_active(),
            mic_device_id: mic_id,
            mic_device_name: mic_name,
            mic_stream_open: mic_open,
            mic_same_as_dj_input: self.talkback_ctrl.is_same_device_blocked(),
            talkback_mode: self.talkback_ctrl.mode().as_str().to_string(),
            talkback_ptt_active: self.talkback_ctrl.is_ptt_active(),
            talkback_on_air: self.talkback_ctrl.is_on_air(),
            talkback_allow_partner_on_air: self.talkback_ctrl.is_allow_partner_on_air(),
            talkback_ducking_enabled: self.talkback_ctrl.is_ducking_enabled(),
            talkback_gate_preset: self.talkback_ctrl.gate_preset().as_str().to_string(),
            talkback_mic_gain_db: self.talkback_ctrl.mic_gain_db(),
            talkback_partner_gain_db: self.talkback_ctrl.partner_voice_gain_db(),
            talkback_partner_muted: self.talkback_ctrl.is_partner_voice_muted(),
            talkback_local_speaking: self.talkback_ctrl.is_local_speaking(),
            talkback_local_level_db: self.talkback_ctrl.local_level_db(),
            talkback_partner_speaking: false,
            talkback_partner_on_air: false,
            talkback_partner_level_db: METER_FLOOR_DBFS,
            talkback_ducking_gr_db: self.talkback_ctrl.ducking_gain_reduction_db(),
            recording_active: false,
            recording_format: rec_fmt.as_str().to_string(),
            recording_frames: 0,
            b2b_master_installed: installed,
            broadcast_output_id: bc_meta.output_id,
            broadcast_output_name: bc_meta.output_name,
            broadcast_output_kind: bc_meta.kind.as_str().to_string(),
            broadcast_obs_source_hint: bc_meta.obs_source_hint,
            broadcast_output_active: bc_meta.kind != BroadcastDeviceKind::None
                && bc_open
                && !bc_blocked,
            broadcast_same_as_monitor: bc_same,
            broadcast_feedback_blocked: bc_blocked,
            broadcast_test_tone_active: self.is_test_tone_active(),
            virtual_cable_detected_name: bc_meta.virtual_cable_detected_name,
            livestream_device_ready: ls_ready,
            livestream_audio_active: ls_active,
            obs_detected: obs,
            livestream_label: ls_label,
            sync_role: sync_role.as_str().to_string(),
            sync_mode: sync_mode.as_str().to_string(),
            sync_tempo_following: sync_follow,
            sync_bpm: if local_link_live { link_st.bpm } else { 0.0 },
            sync_beat_phase: if local_link_live {
                link_st.beat_phase
            } else {
                0.0
            },
            sync_bar_position: if local_link_live {
                Some(link_st.bar_phase)
            } else {
                None
            },
            sync_clock_quality: if local_link_live { 1.0 } else { 0.0 },
            sync_confidence: if local_link_live { 0.96 } else { 0.0 },
            sync_provenance: if local_link_live {
                SyncProvenance::LocalLinkBridge.as_str().to_string()
            } else {
                "unavailable".into()
            },
            link_enabled: link_st.enabled,
            link_peers_connected: link_st.num_peers,
            link_local_bpm: link_st.bpm,
            link_override_paused: false,
            link_local_override_bpm: None,
        }
    }

    /// Zero-syscall O(1) snapshot read for the 100 ms WebView polling loop.
    pub fn snapshot(&self) -> EngineSnapshotDto {
        self.cached_snapshot.lock().unwrap().clone()
    }

    /// Immediately recompute and publish a zero-syscall snapshot after state transitions.
    pub fn refresh_snapshot_now(&self) -> EngineSnapshotDto {
        let active_dto = {
            let guard = self.active_runtime.lock().unwrap();
            guard.as_ref().map(|rt| self.build_runtime_snapshot(rt))
        };
        let dto = active_dto.unwrap_or_else(|| self.build_idle_snapshot());
        *self.cached_snapshot.lock().unwrap() = dto.clone();
        dto
    }

    /// Off-thread host session creation + non-locking background SDP negotiation (`C2`).
    pub fn create_session_blocking(self: &Arc<Self>, dj_name: String) -> Result<EngineSnapshotDto, String> {
        // Cancel any idle OBS test pulse, disarm hot mic safely, & tear down previous session cleanly
        self.cancel_broadcast_test_tone();
        self.talkback_ctrl.reset_live_safety();
        self.talkback_ctrl.set_allow_partner_on_air(false);
        let _ = self.disconnect_blocking();
        if !dj_name.trim().is_empty() {
            let name_copy = dj_name.trim().to_string();
            self.update_preferences(|p| p.dj_name = name_copy);
        }

        let url = self.signaling_url.lock().unwrap().clone();
        let profile = *self.quality_profile.lock().unwrap();
        let sync_role = *self.idle_sync_role.lock().unwrap();
        let sync_mode = *self.idle_sync_mode.lock().unwrap();
        let tempo_following = *self.idle_sync_tempo_following.lock().unwrap();

        // Transfer single-owner VirtualMasterProducer from idle state into active Host runtime
        let virtual_master = self.idle_virtual_master.lock().unwrap().take();
        let shared = RuntimeSharedControls {
            dj1_ctrl: Arc::clone(&self.dj1_ctrl),
            dj2_ctrl: Arc::clone(&self.dj2_ctrl),
            master_ctrl: Arc::clone(&self.master_ctrl),
            monitor_ctrl: Arc::clone(&self.monitor_ctrl),
            talkback_ctrl: Arc::clone(&self.talkback_ctrl),
            virtual_master,
            sync_role,
            sync_mode,
            tempo_following,
            log: self.log.clone(),
        };

        let (rt, mut sig) = match B2BPeerRuntime::host_with_controls(&url, &dj_name, profile, shared) {
            Ok(pair) => pair,
            Err(e) => {
                // Restore single-owner idle virtual master if session creation failed
                let mut ivm = self.idle_virtual_master.lock().unwrap();
                if ivm.is_none() {
                    *ivm = VirtualMasterProducer::open_default().ok();
                }
                return Err(e);
            }
        };

        let generation = self.session_generation.fetch_add(1, Ordering::AcqRel) + 1;
        let cancel = Arc::new(AtomicBool::new(false));
        *self.active_negotiation_cancel.lock().unwrap() = Some(Arc::clone(&cancel));
        {
            let mut guard = self.active_runtime.lock().unwrap();
            self.cancel_broadcast_test_tone();
            *guard = Some(rt);
        }

        // Background host negotiation thread NEVER holds `active_runtime` across network waits!
        let weak_state = Arc::downgrade(self);
        let log = self.log.clone();
        let cancel_bg = Arc::clone(&cancel);
        thread::Builder::new()
            .name("b2b-host-negotiate".into())
            .spawn(move || {
                let res = (|| -> Result<(), String> {
                    // 1. Wait off-lock for DJ 2 to join (with 15 s keepalive pings & cancel check)
                    let participant = wait_for_peer_joined(&mut sig, &cancel_bg)?;

                    // 2. Brief lock (<10 us): record participant and build local SDP Offer
                    let (session_id, local_peer_id, offer_sdp) = {
                        let Some(st) = weak_state.upgrade() else {
                            return Err("application shutting down".into());
                        };
                        if st.session_generation.load(Ordering::Acquire) != generation {
                            return Err("session superseded".into());
                        }
                        let mut guard = st.active_runtime.lock().unwrap();
                        let Some(ref mut rt) = *guard else {
                            return Err("session disconnected".into());
                        };
                        rt.session.participants.push(participant.clone());
                        rt.log
                            .info("session", format!("Peer joined: {}", participant.dj_name));
                        (
                            rt.session.session_id.clone(),
                            rt.session.local_peer_id.clone(),
                            rt.transport.create_local_sdp().to_sdp(),
                        )
                    };

                    // 3. Send SDP Offer off-lock
                    sig.send(&SignalingMessage::SdpOffer {
                        session_id,
                        from_peer: local_peer_id,
                        to_peer: participant.peer_id,
                        sdp: offer_sdp,
                        ice_restart: false,
                    })
                    .map_err(|e| e.to_string())?;

                    // 4. Wait off-lock for DJ 2's SDP Answer
                    let answer = wait_for_sdp_answer(&mut sig, &cancel_bg)?;

                    // 5. Brief lock (<10 us): apply remote SDP Answer to start ICE + DTLS-SRTP
                    let Some(st) = weak_state.upgrade() else {
                        return Err("application shutting down".into());
                    };
                    if st.session_generation.load(Ordering::Acquire) != generation {
                        return Err("session superseded".into());
                    }
                    {
                        st.talkback_ctrl.reset_live_safety();
                        let mut guard = st.active_runtime.lock().unwrap();
                        let Some(ref mut rt) = *guard else {
                            return Err("session disconnected".into());
                        };
                        rt.transport
                            .set_remote_sdp(answer)
                            .map_err(|e| e.to_string())?;
                    }
                    let _ = st.refresh_snapshot_now();
                    Ok(())
                })();

                sig.close();
                if let Err(e) = res {
                    if !cancel_bg.load(Ordering::Acquire) {
                        log.error("session", format!("Host SDP negotiation failed: {}", e));
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        Ok(self.refresh_snapshot_now())
    }

    /// Off-thread guest join + cancellable SDP Answer exchange (`C2`).
    pub fn join_session_blocking(
        self: &Arc<Self>,
        room_or_invite: String,
        dj_name: String,
    ) -> Result<EngineSnapshotDto, String> {
        self.cancel_broadcast_test_tone();
        self.talkback_ctrl.reset_live_safety();
        self.talkback_ctrl.set_allow_partner_on_air(false);
        let _ = self.disconnect_blocking();
        if !dj_name.trim().is_empty() {
            let name_copy = dj_name.trim().to_string();
            self.update_preferences(|p| p.dj_name = name_copy);
        }

        let url = self.signaling_url.lock().unwrap().clone();
        let profile = *self.quality_profile.lock().unwrap();
        let sync_role = *self.idle_sync_role.lock().unwrap();
        let sync_mode = *self.idle_sync_mode.lock().unwrap();
        let tempo_following = *self.idle_sync_tempo_following.lock().unwrap();

        let generation = self.session_generation.fetch_add(1, Ordering::AcqRel) + 1;
        let cancel = Arc::new(AtomicBool::new(false));
        *self.active_negotiation_cancel.lock().unwrap() = Some(Arc::clone(&cancel));

        // Transfer single-owner VirtualMasterProducer so Guest can also feed local OBS
        let virtual_master = self.idle_virtual_master.lock().unwrap().take();
        let shared = RuntimeSharedControls {
            dj1_ctrl: Arc::clone(&self.dj1_ctrl),
            dj2_ctrl: Arc::clone(&self.dj2_ctrl),
            master_ctrl: Arc::clone(&self.master_ctrl),
            monitor_ctrl: Arc::clone(&self.monitor_ctrl),
            talkback_ctrl: Arc::clone(&self.talkback_ctrl),
            virtual_master,
            sync_role,
            sync_mode,
            tempo_following,
            log: self.log.clone(),
        };

        let (mut rt, mut sig) =
            match B2BPeerRuntime::join_with_controls(&url, &room_or_invite, &dj_name, profile, shared)
            {
                Ok(pair) => pair,
                Err(e) => {
                    let mut ivm = self.idle_virtual_master.lock().unwrap();
                    if ivm.is_none() {
                        *ivm = VirtualMasterProducer::open_default().ok();
                    }
                    return Err(e);
                }
            };
        let neg_res = rt.negotiate_as_guest_cancellable(&mut sig, &cancel);
        sig.close();
        if let Err(e) = neg_res {
            if let Some(vm) = rt.take_virtual_master() {
                *self.idle_virtual_master.lock().unwrap() = Some(vm);
            }
            return Err(e);
        }

        if self.session_generation.load(Ordering::Acquire) != generation {
            if let Some(vm) = rt.take_virtual_master() {
                *self.idle_virtual_master.lock().unwrap() = Some(vm);
            }
            return Err("session cancelled before join completed".into());
        }
        {
            self.talkback_ctrl.reset_live_safety();
            let mut guard = self.active_runtime.lock().unwrap();
            self.cancel_broadcast_test_tone();
            *guard = Some(rt);
        }
        Ok(self.refresh_snapshot_now())
    }

    /// Cancel any in-flight negotiation, disarm live talkback mic safely, stop any active recorder
    /// off-lock, and restore single-owner `VirtualMasterProducer` back to idle monitoring.
    pub fn disconnect_blocking(&self) -> EngineSnapshotDto {
        self.session_generation.fetch_add(1, Ordering::AcqRel);
        self.talkback_ctrl.reset_live_safety();
        self.talkback_ctrl.set_allow_partner_on_air(false);
        if let Some(cancel) = self.active_negotiation_cancel.lock().unwrap().take() {
            cancel.store(true, Ordering::Release);
        }

        let rt_opt = self.active_runtime.lock().unwrap().take();
        if let Some(mut rt) = rt_opt {
            // Finalize multitrack recording disk I/O completely off `active_runtime` lock
            if let Some(rec) = rt.take_recorder() {
                let _ = rec.stop();
            }
            // Return single-owner SHM producer back to idle state
            if let Some(vm) = rt.take_virtual_master() {
                *self.idle_virtual_master.lock().unwrap() = Some(vm);
            }
            self.log.info("session", "Disconnected from B2B session");
        }
        self.refresh_snapshot_now()
    }

    /// Start 3-track multitrack recording with all disk I/O executed off `active_runtime` lock (`H2`).
    pub fn start_recording_blocking(
        &self,
        output_dir: Option<String>,
        format: String,
    ) -> Result<(), String> {
        let fmt = match format.as_str() {
            "wav_float32" => RecordingFormat::WavFloat32,
            "wav_pcm24" => RecordingFormat::WavPcm24,
            "flac_24bit" => RecordingFormat::Flac24,
            _ => return Err(format!("unsupported recording format '{}'", format)),
        };
        *self.recording_format.lock().unwrap() = fmt;
        let dir = match output_dir {
            Some(d) if !d.trim().is_empty() => {
                let p = PathBuf::from(d);
                *self.recording_dir.lock().unwrap() = p.clone();
                p
            }
            _ => self.recording_dir.lock().unwrap().clone(),
        };

        let generation = self.session_generation.load(Ordering::Acquire);
        let cfg = {
            let guard = self.active_runtime.lock().unwrap();
            let Some(ref rt) = *guard else {
                return Err("connect to a session before starting multitrack recording".into());
            };
            rt.prepare_recording_config(dir, fmt)?
        };

        // Disk directory creation + header writes happen completely off the engine mutex!
        let rec = MultitrackRecorder::start(cfg).map_err(|e| e.to_string())?;
        let mut orphaned_rec: Option<MultitrackRecorder> = None;

        let attach_res: Result<(), String> =
            if self.session_generation.load(Ordering::Acquire) != generation {
                orphaned_rec = Some(rec);
                Err("session disconnected while starting recording".into())
            } else {
                let mut guard = self.active_runtime.lock().unwrap();
                if let Some(ref mut rt) = *guard {
                    if rt.recorder.is_some() {
                        orphaned_rec = Some(rec);
                        Err("recording already active".into())
                    } else {
                        rt.attach_recorder(rec)
                    }
                } else {
                    orphaned_rec = Some(rec);
                    Err("session disconnected while starting recording".into())
                }
            };

        if let Some(orphan) = orphaned_rec {
            let _ = orphan.stop();
        }
        attach_res?;
        let _ = self.refresh_snapshot_now();
        Ok(())
    }

    /// Stop 3-track multitrack recording with WAV/FLAC fsync & manifest write off-lock (`H2`).
    pub fn stop_recording_blocking(&self) -> Result<String, String> {
        let rec = {
            let mut guard = self.active_runtime.lock().unwrap();
            let Some(ref mut rt) = *guard else {
                return Err("no active session".into());
            };
            rt.take_recorder()
                .ok_or_else(|| "no recording active".to_string())?
        };

        let summary = rec.stop().map_err(|e| e.to_string())?;
        self.log.info(
            "recording",
            format!(
                "Stopped recording: {} frames saved in {}",
                summary.frames_recorded,
                summary.session_dir.display()
            ),
        );
        let _ = self.refresh_snapshot_now();
        Ok(summary.session_dir.display().to_string())
    }

    pub fn list_devices(&self) -> (Vec<DeviceDto>, Vec<DeviceDto>) {
        let raw_inputs = enumerate_input_devices();
        if let Ok(mut g) = self.cached_inputs.lock() {
            *g = raw_inputs.clone();
        }
        let inputs = raw_inputs
            .into_iter()
            .map(|d| DeviceDto {
                id: d.id,
                name: d.name,
                host_api: d.host_api,
                kind: format!("{:?}", d.kind),
                channels: d.channels,
                sample_rate: d.default_sample_rate,
                is_default: d.is_default,
                is_b2b_master: d.is_b2b_master,
            })
            .collect();
        let raw_outputs = enumerate_output_devices();
        if let Ok(mut g) = self.cached_outputs.lock() {
            *g = raw_outputs.clone();
        }
        self.recompute_routing_guards_eager_arm();
        let outputs = raw_outputs
            .into_iter()
            .map(|d| DeviceDto {
                id: d.id,
                name: d.name,
                host_api: d.host_api,
                kind: "PlaybackOutput".into(),
                channels: d.channels,
                sample_rate: d.default_sample_rate,
                is_default: d.is_default,
                is_b2b_master: false,
            })
            .collect();
        (inputs, outputs)
    }

    pub fn run_diagnostics(&self) -> Vec<DiagnosticDto> {
        let snap = self.snapshot();
        let inputs = enumerate_input_devices();
        let selected_id = self.selected_input_id.lock().unwrap().clone();
        let dev = inputs.iter().find(|d| d.id == selected_id);
        let capture_err = self.last_capture_error.lock().unwrap().clone();
        let meter = StereoMeterSnapshot {
            silent: snap.dj1_meter.silent,
            clip_left: snap.dj1_meter.clip_left,
            clip_right: snap.dj1_meter.clip_right,
            ..StereoMeterSnapshot::default()
        };

        let mut results: Vec<DiagnosticDto> = diagnose_capture_setup(
            dev,
            &meter,
            capture_err.as_ref(),
            true,
        )
        .into_iter()
        .map(|i| DiagnosticDto {
            kind: format!("{:?}", i.kind),
            summary: i.summary,
            dj_remediation: i.dj_remediation,
        })
        .collect();

        let cable_hint = if cfg!(target_os = "macos") {
            "BlackHole 2ch"
        } else {
            "VB-Cable ('CABLE Input')"
        };

        if snap.mic_same_as_dj_input {
            results.push(DiagnosticDto {
                kind: "MicSameAsDjInput".into(),
                summary: "Booth Talkback Mic is paused because it matches your DJ Audio Input.".into(),
                dj_remediation: "Pick a separate USB/headset/built-in microphone for Booth Talkback so your DJ decks stay completely clean and isolated.".into(),
            });
        }

        if snap.monitor_feedback_blocked {
            results.push(DiagnosticDto {
                kind: "FeedbackLoopBlocked".into(),
                summary: "Local Booth Monitoring was safely muted to block an audio loopback feedback loop.".into(),
                dj_remediation: "Your DJ Audio Input is capturing loopback from the same device selected as Local Monitoring Output. Pick a different headphone/speaker device in Step 2, or switch Booth Monitoring back to 'Partner Only'.".into(),
            });
        }

        if snap.broadcast_feedback_blocked {
            results.push(DiagnosticDto {
                kind: "BroadcastFeedbackBlocked".into(),
                summary: "Master Broadcast Output was safely muted to block a loopback feedback loop.".into(),
                dj_remediation: format!(
                    "Your DJ Audio Input is capturing loopback from the same device selected as Master Broadcast Output. Pick {} or a separate unused output in Step 5.",
                    cable_hint
                ),
            });
        }

        if snap.broadcast_same_as_monitor {
            results.push(DiagnosticDto {
                kind: "SameBroadcastAndMonitor".into(),
                summary: "Master Broadcast Output and Local Monitoring Output point to the same playback device.".into(),
                dj_remediation: format!(
                    "To avoid double volume in your headphones and keep monitor adjustments separate from OBS Studio, select {} or a separate output in Step 5.",
                    cable_hint
                ),
            });
        }

        if snap.broadcast_output_kind == "none" && !snap.b2b_master_installed {
            results.push(DiagnosticDto {
                kind: "BroadcastOutputOff".into(),
                summary: "OBS & Stream Output is currently set to Off (OBS App Capture / 3-track recording mode).".into(),
                dj_remediation: format!(
                    "For a dedicated virtual cable into OBS Studio or Audacity, install free {} in Step 5 and click 'Refresh & Auto-Detect' — or use OBS 'Application Audio Capture' while monitoring Master Mix.",
                    cable_hint
                ),
            });
        }

        results
    }

    pub fn compatibility_matrix(&self) -> Vec<DjCompatDto> {
        dj_compatibility_matrix()
            .into_iter()
            .map(|c| DjCompatDto {
                display_name: c.display_name.to_string(),
                universal_audio_supported: c.universal_audio_supported,
                direct_bpm_api: c.direct_bpm_api,
                direct_beat_phase_api: c.direct_beat_phase_api,
                supports_ableton_link_local: c.supports_ableton_link_local,
                supports_midi_clock: c.supports_midi_clock,
                honest_notes: c.honest_notes.to_string(),
            })
            .collect()
    }
}

impl Drop for DesktopEngineState {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        if self.prefs_dirty.swap(false, Ordering::AcqRel) {
            if let Ok(_io_guard) = self.preferences_io_lock.lock() {
                if let Ok(latest) = self.preferences.lock() {
                    let _ = save_preferences(&latest);
                }
            }
        }
        if let Some(ref bridge) = self.link_bridge {
            bridge.set_enabled(false);
        }
        if let Ok(mut guard) = self.active_negotiation_cancel.lock() {
            if let Some(cancel) = guard.take() {
                cancel.store(true, Ordering::Release);
            }
        }
    }
}
