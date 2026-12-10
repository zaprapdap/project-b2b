// SPDX-License-Identifier: GPL-3.0-or-later
//! Typed Tauri 2 IPC commands bridging the React frontend to the decoupled Rust audio engine.

use crate::state::{DesktopEngineState, DeviceDto, DiagnosticDto, DjCompatDto, EngineSnapshotDto};
use b2b_audio_protocol::AudioQualityProfile;
use b2b_node::B2BPeerRuntime;
use b2b_recording_engine::RecordingFormat;
use b2b_sync_protocol::SyncRole;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::State;

#[derive(Debug, Clone, Serialize)]
pub struct DeviceInventoryDto {
    pub inputs: Vec<DeviceDto>,
    pub outputs: Vec<DeviceDto>,
}

#[tauri::command]
pub fn get_engine_snapshot(state: State<'_, Arc<DesktopEngineState>>) -> EngineSnapshotDto {
    state.snapshot()
}

#[tauri::command]
pub fn list_audio_devices(state: State<'_, Arc<DesktopEngineState>>) -> DeviceInventoryDto {
    let (inputs, outputs) = state.list_devices();
    DeviceInventoryDto { inputs, outputs }
}

#[tauri::command]
pub fn run_audio_diagnostics(state: State<'_, Arc<DesktopEngineState>>) -> Vec<DiagnosticDto> {
    state.run_diagnostics()
}

#[tauri::command]
pub fn get_dj_compatibility(state: State<'_, Arc<DesktopEngineState>>) -> Vec<DjCompatDto> {
    state.compatibility_matrix()
}

#[tauri::command]
pub fn set_audio_devices(
    state: State<'_, Arc<DesktopEngineState>>,
    input_id: String,
    output_id: String,
) -> Result<(), String> {
    *state.selected_input_id.lock().unwrap() = input_id.clone();
    *state.selected_output_id.lock().unwrap() = output_id.clone();
    state.log.info(
        "audio",
        format!("Selected capture='{}', monitor='{}'", input_id, output_id),
    );
    Ok(())
}

#[tauri::command]
pub fn set_quality_profile(
    state: State<'_, Arc<DesktopEngineState>>,
    profile: String,
) -> Result<(), String> {
    let parsed = AudioQualityProfile::from_str_name(&profile)
        .ok_or_else(|| format!("unknown audio quality profile '{}'", profile))?;
    *state.quality_profile.lock().unwrap() = parsed;
    if let Ok(mut guard) = state.active_runtime.lock() {
        if let Some(ref mut rt) = *guard {
            rt.encoder
                .apply_profile(parsed)
                .map_err(|e| e.to_string())?;
            rt.jitter_buffer.update_profile(parsed.config());
        }
    }
    state
        .log
        .info("audio", format!("Audio quality profile -> {}", profile));
    Ok(())
}

#[tauri::command]
pub fn set_signaling_url(
    state: State<'_, Arc<DesktopEngineState>>,
    url: String,
) -> Result<(), String> {
    b2b_session_manager::parse_ws_url(&url).map_err(|e| e.to_string())?;
    *state.signaling_url.lock().unwrap() = url;
    Ok(())
}

#[tauri::command]
pub fn create_b2b_session(
    state: State<'_, Arc<DesktopEngineState>>,
    dj_name: String,
) -> Result<EngineSnapshotDto, String> {
    let url = state.signaling_url.lock().unwrap().clone();
    let profile = *state.quality_profile.lock().unwrap();
    let (rt, mut sig) = B2BPeerRuntime::host_and_connect(&url, &dj_name, profile, None)?;

    // Spawn background SDP negotiation wait so UI immediately shows room code & invite URL
    let rt_arc = Arc::clone(&state.active_runtime);
    *rt_arc.lock().unwrap() = Some(rt);
    let log = state.log.clone();
    std::thread::Builder::new()
        .name("b2b-host-negotiate".into())
        .spawn(move || {
            let mut active = rt_arc.lock().unwrap();
            if let Some(ref mut host_rt) = *active {
                if let Err(e) = host_rt.negotiate_as_host(&mut sig) {
                    log.error("session", format!("Host SDP negotiation failed: {}", e));
                }
            }
        })
        .map_err(|e| e.to_string())?;

    Ok(state.snapshot())
}

#[tauri::command]
pub fn join_b2b_session(
    state: State<'_, Arc<DesktopEngineState>>,
    room_or_invite: String,
    dj_name: String,
) -> Result<EngineSnapshotDto, String> {
    let url = state.signaling_url.lock().unwrap().clone();
    let profile = *state.quality_profile.lock().unwrap();
    let (mut rt, mut sig) =
        B2BPeerRuntime::join_and_prepare(&url, &room_or_invite, &dj_name, profile)?;
    rt.negotiate_as_guest(&mut sig)?;
    *state.active_runtime.lock().unwrap() = Some(rt);
    Ok(state.snapshot())
}

#[tauri::command]
pub fn disconnect_session(state: State<'_, Arc<DesktopEngineState>>) -> EngineSnapshotDto {
    if let Ok(mut guard) = state.active_runtime.lock() {
        if let Some(mut rt) = guard.take() {
            if rt.recorder.is_some() {
                let _ = rt.stop_recording();
            }
        }
    }
    state.log.info("session", "Disconnected from B2B session");
    state.snapshot()
}

#[tauri::command]
pub fn set_mixer_channel(
    state: State<'_, Arc<DesktopEngineState>>,
    channel_index: usize,
    gain_db: Option<f32>,
    muted: Option<bool>,
    solo: Option<bool>,
) -> Result<(), String> {
    let apply = |ctrl: &Arc<b2b_audio_mixer::ChannelControls>| {
        if let Some(g) = gain_db {
            ctrl.set_gain_db(g);
        }
        if let Some(m) = muted {
            ctrl.set_muted(m);
        }
        if let Some(s) = solo {
            ctrl.set_solo(s);
        }
    };

    let idle = match channel_index {
        0 => &state.dj1_ctrl,
        1 => &state.dj2_ctrl,
        _ => return Err("invalid channel index".into()),
    };
    apply(idle);

    if let Ok(guard) = state.active_runtime.lock() {
        if let Some(ref rt) = *guard {
            if let Some(ch) = rt.mixer.channel_controls(channel_index) {
                apply(&ch);
            }
        }
    }
    Ok(())
}

#[tauri::command]
pub fn set_mixer_master(
    state: State<'_, Arc<DesktopEngineState>>,
    gain_db: Option<f32>,
    muted: Option<bool>,
    limiter_enabled: Option<bool>,
) -> Result<(), String> {
    let apply = |ctrl: &Arc<b2b_audio_mixer::MasterControls>| {
        if let Some(g) = gain_db {
            ctrl.set_gain_db(g);
        }
        if let Some(m) = muted {
            ctrl.set_muted(m);
        }
        if let Some(l) = limiter_enabled {
            ctrl.set_limiter_enabled(l);
        }
    };
    apply(&state.master_ctrl);
    if let Ok(guard) = state.active_runtime.lock() {
        if let Some(ref rt) = *guard {
            apply(&rt.master_controls());
        }
    }
    Ok(())
}

#[tauri::command]
pub fn set_remote_monitor_gain(
    state: State<'_, Arc<DesktopEngineState>>,
    gain_db: f32,
) -> Result<(), String> {
    state.monitor_ctrl.set_remote_gain_db(gain_db);
    if let Ok(guard) = state.active_runtime.lock() {
        if let Some(ref rt) = *guard {
            rt.monitor_controls.set_remote_gain_db(gain_db);
        }
    }
    Ok(())
}

#[tauri::command]
pub fn clear_clip_indicators(state: State<'_, Arc<DesktopEngineState>>) {
    state.idle_mixer.lock().unwrap().clear_all_clip_indicators();
    if let Ok(guard) = state.active_runtime.lock() {
        if let Some(ref rt) = *guard {
            rt.mixer.clear_all_clip_indicators();
        }
    }
}

#[tauri::command]
pub fn start_multitrack_recording(
    state: State<'_, Arc<DesktopEngineState>>,
    output_dir: Option<String>,
    format: String,
) -> Result<(), String> {
    let fmt = match format.as_str() {
        "wav_float32" => RecordingFormat::WavFloat32,
        "wav_pcm24" => RecordingFormat::WavPcm24,
        "flac_24bit" => RecordingFormat::Flac24,
        _ => return Err(format!("unsupported recording format '{}'", format)),
    };
    *state.recording_format.lock().unwrap() = fmt;
    let dir = match output_dir {
        Some(d) if !d.trim().is_empty() => {
            let p = PathBuf::from(d);
            *state.recording_dir.lock().unwrap() = p.clone();
            p
        }
        _ => state.recording_dir.lock().unwrap().clone(),
    };
    let mut guard = state.active_runtime.lock().unwrap();
    let Some(ref mut rt) = *guard else {
        return Err("connect to a session before starting multitrack recording".into());
    };
    rt.start_recording(dir, fmt)
}

#[tauri::command]
pub fn stop_multitrack_recording(
    state: State<'_, Arc<DesktopEngineState>>,
) -> Result<String, String> {
    let mut guard = state.active_runtime.lock().unwrap();
    let Some(ref mut rt) = *guard else {
        return Err("no active session".into());
    };
    let summary = rt.stop_recording()?;
    Ok(summary.session_dir.display().to_string())
}

#[tauri::command]
pub fn set_sync_config(
    state: State<'_, Arc<DesktopEngineState>>,
    role: String,
    tempo_following: bool,
) -> Result<(), String> {
    let parsed_role =
        SyncRole::from_str_name(&role).ok_or_else(|| format!("invalid sync role '{}'", role))?;
    if let Ok(mut guard) = state.active_runtime.lock() {
        if let Some(ref mut rt) = *guard {
            rt.sync_engine.set_role(parsed_role);
            rt.sync_engine.set_tempo_following(tempo_following);
        }
    }
    Ok(())
}

#[tauri::command]
pub fn export_diagnostics_json(state: State<'_, Arc<DesktopEngineState>>) -> String {
    state.log.export_json()
}
