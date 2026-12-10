// SPDX-License-Identifier: GPL-3.0-or-later
//! Decoupled desktop application state owning the independent real-time audio/mixer thread.
//!
//! All DSP, Opus coding, DTLS-SRTP networking, virtual audio feeding, and disk recording run
//! on background Rust threads. The Tauri UI communicates only via lock-free atomics and
//! non-blocking command snapshots so an unresponsive UI never interrupts live DJ audio.

use b2b_audio_capture::{diagnose_capture_setup, enumerate_input_devices};
use b2b_audio_mixer::{ChannelControls, MasterControls, MasterMixer};
use b2b_audio_playback::{enumerate_output_devices, MonitorControls};
use b2b_audio_protocol::{AudioQualityProfile, StereoMeterSnapshot};
use b2b_dj_integrations::dj_compatibility_matrix;
use b2b_network_engine::{ConnectionType, NetworkMetrics, TransportState};
use b2b_node::B2BPeerRuntime;
use b2b_recording_engine::RecordingFormat;
use b2b_sync_protocol::{SyncRole, SyncTimelineSnapshot};
use b2b_telemetry::DiagnosticLog;
use b2b_virtual_audio::{evaluate_livestream_status, VirtualMasterProducer};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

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

pub struct DesktopEngineState {
    pub signaling_url: Mutex<String>,
    pub quality_profile: Mutex<AudioQualityProfile>,
    pub selected_input_id: Mutex<String>,
    pub selected_output_id: Mutex<String>,
    pub recording_dir: Mutex<PathBuf>,
    pub recording_format: Mutex<RecordingFormat>,

    // Atomic mixer & monitoring controls remain live whether in a session or testing audio locally
    pub dj1_ctrl: Arc<ChannelControls>,
    pub dj2_ctrl: Arc<ChannelControls>,
    pub master_ctrl: Arc<MasterControls>,
    pub monitor_ctrl: Arc<MonitorControls>,

    pub active_runtime: Arc<Mutex<Option<B2BPeerRuntime>>>,
    pub idle_mixer: Arc<Mutex<MasterMixer>>,
    pub idle_virtual_master: Arc<Mutex<Option<VirtualMasterProducer>>>,
    pub log: DiagnosticLog,
    pub running: Arc<AtomicBool>,
}

impl DesktopEngineState {
    pub fn new() -> Arc<Self> {
        let idle_mixer = MasterMixer::new_two_dj();
        let dj1_ctrl = idle_mixer.channel_controls(0).unwrap();
        let dj2_ctrl = idle_mixer.channel_controls(1).unwrap();
        let master_ctrl = idle_mixer.master_controls();
        let monitor_ctrl = MonitorControls::new();
        let log = DiagnosticLog::new(512);
        log.info("desktop", "B2B Connect audio engine initialized (48 kHz f32 stereo)");

        let state = Arc::new(Self {
            signaling_url: Mutex::new("ws://127.0.0.1:8787/ws".to_string()),
            quality_profile: Mutex::new(AudioQualityProfile::Performance),
            selected_input_id: Mutex::new("default".to_string()),
            selected_output_id: Mutex::new("default".to_string()),
            recording_dir: Mutex::new(std::env::temp_dir().join("b2b-connect-recordings")),
            recording_format: Mutex::new(RecordingFormat::WavFloat32),
            dj1_ctrl,
            dj2_ctrl,
            master_ctrl,
            monitor_ctrl,
            active_runtime: Arc::new(Mutex::new(None)),
            idle_mixer: Arc::new(Mutex::new(idle_mixer)),
            idle_virtual_master: Arc::new(Mutex::new(VirtualMasterProducer::open_default().ok())),
            log,
            running: Arc::new(AtomicBool::new(true)),
        });

        // Dedicated background media/audio pump thread completely decoupled from WebView UI!
        let rt_ref = Arc::clone(&state.active_runtime);
        let run_flag = Arc::clone(&state.running);
        let _ = thread::Builder::new()
            .name("b2b-desktop-engine-loop".into())
            .spawn(move || {
                let silence = vec![0.0f32; 960 * 2];
                let mut tick = 0u64;
                while run_flag.load(Ordering::Relaxed) {
                    if let Ok(mut guard) = rt_ref.try_lock() {
                        if let Some(ref mut rt) = *guard {
                            let _ = rt.process_tick(&silence);
                            if tick % 25 == 0 {
                                rt.send_sync_pulse();
                            }
                            tick += 1;
                        }
                    }
                    thread::sleep(Duration::from_millis(20));
                }
            });

        state
    }

    pub fn snapshot(&self) -> EngineSnapshotDto {
        let profile = *self.quality_profile.lock().unwrap();
        let rec_fmt = *self.recording_format.lock().unwrap();

        if let Ok(guard) = self.active_runtime.lock() {
            if let Some(ref rt) = *guard {
                let net: NetworkMetrics = rt.network_metrics();
                let mix = rt.mixer_meters();
                let ls = rt.livestream_status();
                let sync: SyncTimelineSnapshot = rt.projected_sync_timeline();
                let jb = rt.buffer_health();

                let total_audio_lat = net
                    .estimated_one_way_network_delay_ms
                    .map(|ow| ow + jb.current_depth_ms + 37.0);
                let dj1_name = rt
                    .session
                    .participants
                    .iter()
                    .find(|p| p.is_host)
                    .map(|p| p.dj_name.clone())
                    .unwrap_or_else(|| "DJ 1".into());
                let dj2_name = rt
                    .session
                    .participants
                    .iter()
                    .find(|p| !p.is_host)
                    .map(|p| p.dj_name.clone());

                return EngineSnapshotDto {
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
                    recording_active: rt.recorder.is_some(),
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
                };
            }
        }

        // Idle snapshot (not in active remote session)
        let idle_snap = self.idle_mixer.lock().unwrap().meter_snapshot();
        let shm_stats = self
            .idle_virtual_master
            .lock()
            .unwrap()
            .as_ref()
            .map(|v| v.stats());
        let ls = evaluate_livestream_status(&idle_snap.master, shm_stats, false);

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
            dj1_meter: StereoMeterSnapshot::default().into(),
            dj2_gain_db: self.dj2_ctrl.gain_db(),
            dj2_muted: self.dj2_ctrl.is_muted(),
            dj2_solo: self.dj2_ctrl.is_solo(),
            dj2_meter: StereoMeterSnapshot::default().into(),
            master_gain_db: self.master_ctrl.gain_db(),
            master_muted: self.master_ctrl.is_muted(),
            limiter_enabled: self.master_ctrl.is_limiter_enabled(),
            limiter_gr_db: 0.0,
            master_meter: idle_snap.master.into(),
            remote_monitor_gain_db: 20.0 * self.monitor_ctrl.remote_gain_linear().max(1e-5).log10(),
            recording_active: false,
            recording_format: rec_fmt.as_str().to_string(),
            recording_frames: 0,
            b2b_master_installed: ls.b2b_master_installed,
            livestream_device_ready: ls.device_ready,
            livestream_audio_active: ls.audio_active,
            obs_detected: ls.obs_process_detected,
            livestream_label: ls.state_label,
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
        let meter = StereoMeterSnapshot {
            silent: snap.dj1_meter.silent,
            clip_left: snap.dj1_meter.clip_left,
            clip_right: snap.dj1_meter.clip_right,
            ..StereoMeterSnapshot::default()
        };
        diagnose_capture_setup(dev, &meter, None, snap.b2b_master_installed)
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
