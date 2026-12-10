// SPDX-License-Identifier: GPL-3.0-or-later
//! Decoupled desktop application state owning the independent real-time audio/mixer thread.
//!
//! All DSP, live OS audio capture/playback, Opus coding, DTLS-SRTP networking, virtual audio
//! feeding, OS probing, and disk recording run on background Rust threads. The Tauri UI
//! communicates only via lock-free atomics, non-blocking snapshots, and async off-thread
//! session/recording tasks so an unresponsive UI never interrupts live DJ audio.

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
use b2b_dj_integrations::dj_compatibility_matrix;
use b2b_network_engine::{ConnectionType, NetworkMetrics, TransportState};
use b2b_node::{
    default_signaling_url, wait_for_peer_joined, wait_for_sdp_answer, B2BPeerRuntime,
    RuntimeSharedControls,
};
use b2b_recording_engine::{default_recording_dir, MultitrackRecorder, RecordingFormat};
use b2b_session_protocol::SignalingMessage;
use b2b_sync_protocol::{SyncRole, SyncTimelineSnapshot};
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
    pub sync_tempo_following: bool,
    pub sync_bpm: f64,
    pub sync_beat_phase: f64,
    pub sync_bar_position: Option<f64>,
    pub sync_clock_quality: f32,
    pub sync_confidence: f32,
    pub sync_provenance: String,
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
    pub signaling_url: Mutex<String>,
    pub quality_profile: Mutex<AudioQualityProfile>,
    pub selected_input_id: Mutex<String>,
    pub selected_output_id: Mutex<String>,
    pub recording_dir: Mutex<PathBuf>,
    pub recording_format: Mutex<RecordingFormat>,
    pub idle_sync_role: Mutex<SyncRole>,
    pub idle_sync_tempo_following: Mutex<bool>,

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
        let default_sig = default_signaling_url();
        let default_rec_dir = default_recording_dir();
        log.info(
            "desktop",
            "B2B Connect audio engine initialized (48 kHz f32 stereo)",
        );

        let (audio_cmd_tx, audio_cmd_rx) = mpsc::channel::<AudioDeviceCmd>();
        let initial_snap = Self::initial_placeholder_snapshot(
            AudioQualityProfile::Performance,
            RecordingFormat::WavFloat32,
        );

        let state = Arc::new(Self {
            signaling_url: Mutex::new(default_sig),
            quality_profile: Mutex::new(AudioQualityProfile::Performance),
            selected_input_id: Mutex::new("default".to_string()),
            selected_output_id: Mutex::new("default".to_string()),
            recording_dir: Mutex::new(default_rec_dir),
            recording_format: Mutex::new(RecordingFormat::WavFloat32),
            idle_sync_role: Mutex::new(SyncRole::Off),
            idle_sync_tempo_following: Mutex::new(false),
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
            sync_role: SyncRole::Off.as_str().to_string(),
            sync_tempo_following: false,
            sync_bpm: 0.0,
            sync_beat_phase: 0.0,
            sync_bar_position: None,
            sync_clock_quality: 0.0,
            sync_confidence: 0.0,
            sync_provenance: "unavailable".into(),
        }
    }

    fn build_runtime_snapshot(&self, rt: &B2BPeerRuntime) -> EngineSnapshotDto {
        let profile = *self.quality_profile.lock().unwrap();
        let rec_fmt = *self.recording_format.lock().unwrap();
        let installed = self.b2b_master_installed.load(Ordering::Relaxed);
        let obs = self.obs_detected.load(Ordering::Relaxed);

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
            sync_tempo_following: rt.sync_engine.is_tempo_following(),
            sync_bpm: sync.bpm,
            sync_beat_phase: sync.beat_phase,
            sync_bar_position: sync.bar_position,
            sync_clock_quality: sync.clock_quality,
            sync_confidence: sync.confidence,
            sync_provenance: sync.provenance.as_str().to_string(),
        }
    }

    fn build_idle_snapshot(&self) -> EngineSnapshotDto {
        let profile = *self.quality_profile.lock().unwrap();
        let rec_fmt = *self.recording_format.lock().unwrap();
        let sync_role = *self.idle_sync_role.lock().unwrap();
        let sync_follow = *self.idle_sync_tempo_following.lock().unwrap();
        let installed = self.b2b_master_installed.load(Ordering::Relaxed);
        let obs = self.obs_detected.load(Ordering::Relaxed);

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
            sync_tempo_following: sync_follow,
            sync_bpm: 0.0,
            sync_beat_phase: 0.0,
            sync_bar_position: None,
            sync_clock_quality: 0.0,
            sync_confidence: 0.0,
            sync_provenance: "unavailable".into(),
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

        let url = self.signaling_url.lock().unwrap().clone();
        let profile = *self.quality_profile.lock().unwrap();
        let sync_role = *self.idle_sync_role.lock().unwrap();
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

        let url = self.signaling_url.lock().unwrap().clone();
        let profile = *self.quality_profile.lock().unwrap();
        let sync_role = *self.idle_sync_role.lock().unwrap();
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
        if let Ok(mut guard) = self.active_negotiation_cancel.lock() {
            if let Some(cancel) = guard.take() {
                cancel.store(true, Ordering::Release);
            }
        }
    }
}
