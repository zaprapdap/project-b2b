// SPDX-License-Identifier: GPL-3.0-or-later
//! Decoupled desktop application state owning the independent real-time audio/mixer thread.
//!
//! All DSP, live OS audio capture/playback, Opus coding, DTLS-SRTP networking, virtual audio
//! feeding, OS probing, and disk recording run on background Rust threads. The Tauri UI
//! communicates only via lock-free atomics, non-blocking snapshots, and async off-thread
//! session/recording tasks so an unresponsive UI never interrupts live DJ audio.

use crate::preferences::{load_preferences, save_preferences, DesktopPreferences};
use b2b_audio_capture::{
    diagnose_capture_setup, enumerate_input_devices, CaptureConfig, CaptureError,
    CaptureStreamHandle,
};
use b2b_audio_engine::{spsc_ring_buffer, RingConsumer, RingProducer};
use b2b_audio_mixer::{ChannelControls, MasterControls, MasterMixer};
use b2b_audio_playback::{
    enumerate_output_devices, open_playback_sink, MonitorControls, PlaybackStreamHandle,
};
use b2b_audio_protocol::{AudioQualityProfile, StereoMeterSnapshot, INTERNAL_SAMPLE_RATE};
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
use b2b_virtual_audio::{
    detect_obs_process, evaluate_livestream_status_with_probes, is_b2b_master_device_installed,
    VirtualMasterProducer,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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

    pub remote_monitor_gain_db: f32,
    pub recording_active: bool,
    pub recording_format: String,
    pub recording_frames: u64,

    pub b2b_master_installed: bool,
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

/// Non-blocking device hot-swap command sent from UI commands to the real-time audio loop.
pub enum AudioDeviceCmd {
    SetDevices {
        input_id: String,
        output_id: String,
    },
}

struct LiveCapture {
    handle: CaptureStreamHandle,
    rx: RingConsumer<f32>,
}

struct LivePlayback {
    _handle: PlaybackStreamHandle,
    remote_tx: RingProducer<f32>,
    local_tx: RingProducer<f32>,
}

pub struct DesktopEngineState {
    pub preferences: Mutex<DesktopPreferences>,
    pub preferences_io_lock: Mutex<()>,
    pub signaling_url: Mutex<String>,
    pub quality_profile: Mutex<AudioQualityProfile>,
    pub selected_input_id: Mutex<String>,
    pub selected_output_id: Mutex<String>,
    pub recording_dir: Mutex<PathBuf>,
    pub recording_format: Mutex<RecordingFormat>,
    pub idle_sync_role: Mutex<SyncRole>,
    pub idle_sync_mode: Mutex<SyncMode>,
    pub idle_sync_tempo_following: Mutex<bool>,

    // Dedicated off-audio Ableton Link 4.1.1 bridge & cached local Link telemetry
    pub link_bridge: Option<Arc<AbletonLinkBridge>>,
    pub link_state_cache: Arc<Mutex<AbletonLinkState>>,

    // Atomic mixer & monitoring controls remain live and shared across idle & active sessions
    pub dj1_ctrl: Arc<ChannelControls>,
    pub dj2_ctrl: Arc<ChannelControls>,
    pub master_ctrl: Arc<MasterControls>,
    pub monitor_ctrl: Arc<MonitorControls>,

    pub active_runtime: Arc<Mutex<Option<B2BPeerRuntime>>>,
    pub idle_mixer: Arc<Mutex<MasterMixer>>,
    pub idle_virtual_master: Arc<Mutex<Option<VirtualMasterProducer>>>,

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

fn open_live_capture(
    input_id: &str,
    last_err: &Arc<Mutex<Option<CaptureError>>>,
    log: &DiagnosticLog,
) -> Option<LiveCapture> {
    let (tx, rx) = spsc_ring_buffer::<f32>(16_384);
    let cfg = CaptureConfig {
        device_id: input_id.to_string(),
        prefer_loopback: input_id.starts_with("loopback:"),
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
    let (remote_tx, remote_rx) = spsc_ring_buffer::<f32>(16_384);
    let (local_tx, local_rx) = spsc_ring_buffer::<f32>(16_384);
    match open_playback_sink(output_id, INTERNAL_SAMPLE_RATE) {
        Ok(sink) => {
            let handle = PlaybackStreamHandle::spawn_with_local_passthrough(
                sink,
                remote_rx,
                Some(local_rx),
                Arc::clone(monitor_ctrl),
            );
            log.info("audio", format!("Opened live monitor output '{}'", output_id));
            Some(LivePlayback {
                _handle: handle,
                remote_tx,
                local_tx,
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

impl DesktopEngineState {
    pub fn new() -> Arc<Self> {
        let idle_mixer = MasterMixer::new_two_dj();
        let dj1_ctrl = idle_mixer.channel_controls(0).unwrap();
        let dj2_ctrl = idle_mixer.channel_controls(1).unwrap();
        let master_ctrl = idle_mixer.master_controls();
        let monitor_ctrl = MonitorControls::new();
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
        let resolved_sync_follow = prefs.sync_tempo_following;
        let initial_snap = Self::initial_placeholder_snapshot(
            resolved_profile,
            resolved_rec_fmt,
            resolved_sync_role,
            resolved_sync_mode,
            resolved_sync_follow,
            prefs.ableton_link_enabled && link_bridge.is_some(),
        );

        let state = Arc::new(Self {
            preferences: Mutex::new(prefs),
            preferences_io_lock: Mutex::new(()),
            signaling_url: Mutex::new(resolved_sig),
            quality_profile: Mutex::new(resolved_profile),
            selected_input_id: Mutex::new(resolved_input),
            selected_output_id: Mutex::new(resolved_output),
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
            active_runtime: Arc::new(Mutex::new(None)),
            idle_mixer: Arc::new(Mutex::new(idle_mixer)),
            idle_virtual_master: Arc::new(Mutex::new(VirtualMasterProducer::open_default().ok())),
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

        // Background OS probe thread (runs every 2.5 s so 100 ms UI snapshot does ZERO syscalls!)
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
                    let installed = is_b2b_master_device_installed();
                    let obs = detect_obs_process();
                    st.b2b_master_installed.store(installed, Ordering::Relaxed);
                    st.obs_detected.store(obs, Ordering::Relaxed);
                    if installed && !st.driver_setup_in_progress.load(Ordering::Acquire) {
                        crate::driver_installer::ensure_windows_bridge_running(&st.log);
                    }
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
        let engine_weak = Arc::downgrade(&state);
        let _ = thread::Builder::new()
            .name("b2b-desktop-engine-loop".into())
            .spawn(move || {
                let mut capture: Option<LiveCapture> = None;
                let mut playback: Option<LivePlayback> = None;
                let mut current_in = String::new();
                let mut current_out = String::new();

                if let Some(st) = engine_weak.upgrade() {
                    current_in = st.selected_input_id.lock().unwrap().clone();
                    current_out = st.selected_output_id.lock().unwrap().clone();
                    capture = open_live_capture(&current_in, &st.last_capture_error, &st.log);
                    playback = open_live_playback(&current_out, &st.monitor_ctrl, &st.log);
                }

                let mut local_buf = vec![0.0f32; 960 * 2];
                let idle_silence = vec![0.0f32; 960 * 2];
                let mut idle_master = vec![0.0f32; 960 * 2];
                let mut tick = 0u64;
                let mut next_tick = Instant::now();

                loop {
                    let Some(st) = engine_weak.upgrade() else {
                        break;
                    };
                    if !st.running.load(Ordering::Relaxed) {
                        break;
                    }

                    // Drain non-blocking device selection updates (coalescing rapid changes)
                    let mut pending_dev: Option<(String, String)> = None;
                    while let Ok(cmd) = audio_cmd_rx.try_recv() {
                        match cmd {
                            AudioDeviceCmd::SetDevices {
                                input_id,
                                output_id,
                            } => {
                                pending_dev = Some((input_id, output_id));
                            }
                        }
                    }
                    if let Some((new_in, new_out)) = pending_dev {
                        if new_in != current_in || capture.is_none() {
                            capture = None;
                            current_in = new_in;
                            capture = open_live_capture(
                                &current_in,
                                &st.last_capture_error,
                                &st.log,
                            );
                        }
                        if new_out != current_out || playback.is_none() {
                            playback = None;
                            current_out = new_out;
                            playback = open_live_playback(
                                &current_out,
                                &st.monitor_ctrl,
                                &st.log,
                            );
                        }
                    }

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
                            if let Some(ref mut cap) = capture {
                                let got = cap.rx.pop_slice(&mut local_buf);
                                if got < local_buf.len() {
                                    local_buf[got..].fill(0.0);
                                }
                            } else {
                                local_buf.fill(0.0);
                            }

                            if let Ok((remote_pcm, _master_pcm)) = rt.process_tick(&local_buf) {
                                if let Some(ref mut pb) = playback {
                                    let _ = pb.remote_tx.push_slice(remote_pcm);
                                    let _ = pb.local_tx.push_slice(&local_buf);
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

                    if !handled_active {
                        let idle_len = 960 * 2;
                        if local_buf.len() != idle_len {
                            local_buf.resize(idle_len, 0.0);
                        }
                        if let Some(ref mut cap) = capture {
                            let got = cap.rx.pop_slice(&mut local_buf);
                            if got < local_buf.len() {
                                local_buf[got..].fill(0.0);
                            }
                        } else {
                            local_buf.fill(0.0);
                        }

                        if let Ok(mut im) = st.idle_mixer.lock() {
                            im.process_block(&[&local_buf, &idle_silence], &mut idle_master);
                        }
                        if let Ok(mut ivm) = st.idle_virtual_master.lock() {
                            if let Some(ref mut vdev) = *ivm {
                                let _ = vdev.write_frames(&idle_master);
                            }
                        }
                        if let Some(ref mut pb) = playback {
                            let _ = pb.remote_tx.push_slice(&idle_silence);
                            let _ = pb.local_tx.push_slice(&local_buf);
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

    fn initial_placeholder_snapshot(
        profile: AudioQualityProfile,
        rec_fmt: RecordingFormat,
        sync_role: SyncRole,
        sync_mode: SyncMode,
        sync_tempo_following: bool,
        link_enabled: bool,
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
            remote_monitor_gain_db: 0.0,
            recording_active: false,
            recording_format: rec_fmt.as_str().to_string(),
            recording_frames: 0,
            b2b_master_installed: false,
            livestream_device_ready: false,
            livestream_audio_active: false,
            obs_detected: false,
            livestream_label: "Device Unavailable".into(),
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

    /// Update and atomically persist local preferences (never called on the audio hot path).
    pub fn update_preferences<F: FnOnce(&mut DesktopPreferences)>(&self, edit: F) {
        {
            let mut guard = self.preferences.lock().unwrap();
            edit(&mut guard);
        }
        // Serialize disk writes and always save the latest in-memory snapshot (M6)
        let _io_guard = self.preferences_io_lock.lock().unwrap();
        let latest = self.preferences.lock().unwrap().clone();
        if let Err(err) = save_preferences(&latest) {
            self.log.warn("settings", err);
        }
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

        let net: NetworkMetrics = rt.network_metrics();
        let mix = rt.mixer_meters();
        let ls = rt.livestream_status_with_probes(installed, obs);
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

        let rec_active = rt.recorder.as_ref().map(|r| r.is_active()).unwrap_or(false);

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
            remote_monitor_gain_db: 20.0
                * rt.monitor_controls.remote_gain_linear().max(1e-5).log10(),
            recording_active: rec_active,
            recording_format: rec_fmt.as_str().to_string(),
            recording_frames: rt
                .recorder
                .as_ref()
                .map(|r| r.frames_written())
                .unwrap_or(0),
            b2b_master_installed: ls.b2b_master_installed,
            livestream_device_ready: ls.device_ready,
            livestream_audio_active: ls.audio_active,
            obs_detected: ls.obs_process_detected,
            livestream_label: ls.state_label,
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

        let idle_snap = self.idle_mixer.lock().unwrap().meter_snapshot();
        let shm_stats = self
            .idle_virtual_master
            .lock()
            .unwrap()
            .as_ref()
            .map(|v| v.stats());
        let ls = evaluate_livestream_status_with_probes(
            &idle_snap.master,
            shm_stats,
            false,
            installed,
            obs,
        );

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
            remote_monitor_gain_db: 20.0
                * self.monitor_ctrl.remote_gain_linear().max(1e-5).log10(),
            recording_active: false,
            recording_format: rec_fmt.as_str().to_string(),
            recording_frames: 0,
            b2b_master_installed: ls.b2b_master_installed,
            livestream_device_ready: ls.device_ready,
            livestream_audio_active: ls.audio_active,
            obs_detected: ls.obs_process_detected,
            livestream_label: ls.state_label,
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
        // Tear down any previous session cleanly before hosting a new one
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
        *self.active_runtime.lock().unwrap() = Some(rt);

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

        // Transfer single-owner VirtualMasterProducer so Guest can also feed local OBS `B2B Master`
        let virtual_master = self.idle_virtual_master.lock().unwrap().take();
        let shared = RuntimeSharedControls {
            dj1_ctrl: Arc::clone(&self.dj1_ctrl),
            dj2_ctrl: Arc::clone(&self.dj2_ctrl),
            master_ctrl: Arc::clone(&self.master_ctrl),
            monitor_ctrl: Arc::clone(&self.monitor_ctrl),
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
        *self.active_runtime.lock().unwrap() = Some(rt);
        Ok(self.refresh_snapshot_now())
    }

    /// Cancel any in-flight negotiation, stop any active recorder off-lock, and restore
    /// single-owner `VirtualMasterProducer` back to idle monitoring.
    pub fn disconnect_blocking(&self) -> EngineSnapshotDto {
        self.session_generation.fetch_add(1, Ordering::AcqRel);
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
        let inputs = enumerate_input_devices()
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
        let outputs = enumerate_output_devices()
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
        diagnose_capture_setup(
            dev,
            &meter,
            capture_err.as_ref(),
            snap.b2b_master_installed,
        )
        .into_iter()
        .map(|i| DiagnosticDto {
            kind: format!("{:?}", i.kind),
            summary: i.summary,
            dj_remediation: i.dj_remediation,
        })
        .collect()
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
