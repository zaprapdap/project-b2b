// SPDX-License-Identifier: GPL-3.0-or-later
//! Typed Tauri 2 IPC commands bridging the React frontend to the decoupled Rust audio engine.
//!
//! All network I/O (`create_b2b_session`, `join_b2b_session`) and disk I/O
//! (`start_multitrack_recording`, `stop_multitrack_recording`, `disconnect_session`) run
//! asynchronously on Tauri's blocking pool so the WebView UI thread never freezes.
//! Mixer faders, mute/solo, limiter toggle, and monitor gain update lock-free atomics directly.

use crate::driver_installer::{
    inspect_driver_installer, launch_driver_installer as run_driver_installer,
    DriverInstallerStatusDto,
};
use crate::preferences::DesktopPreferences;
use crate::state::{
    AudioDeviceCmd, DesktopEngineState, DeviceDto, DiagnosticDto, DjCompatDto, EngineSnapshotDto,
};
use b2b_audio_protocol::AudioQualityProfile;
use b2b_sync_protocol::{SyncMode, SyncRole};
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
pub fn get_saved_preferences(state: State<'_, Arc<DesktopEngineState>>) -> DesktopPreferences {
    state.saved_preferences()
}

#[tauri::command]
pub fn get_signaling_url(state: State<'_, Arc<DesktopEngineState>>) -> String {
    state.signaling_url.lock().unwrap().clone()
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
pub async fn get_driver_installer_status() -> Result<DriverInstallerStatusDto, String> {
    tauri::async_runtime::spawn_blocking(inspect_driver_installer)
        .await
        .map_err(|e| format!("driver status check failed: {}", e))
}

#[tauri::command]
pub async fn launch_driver_installer(
    state: State<'_, Arc<DesktopEngineState>>,
    action: String,
) -> Result<String, String> {
    use std::sync::atomic::Ordering;

    struct SetupFlagGuard(Arc<std::sync::atomic::AtomicBool>);
    impl Drop for SetupFlagGuard {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }

    if state
        .driver_setup_in_progress
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err("B2B Master driver setup is already running.".into());
    }

    let st = Arc::clone(state.inner());
    let flag_guard = SetupFlagGuard(Arc::clone(&st.driver_setup_in_progress));
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = flag_guard;
        let res = run_driver_installer(&action, &st.log);
        let installed = b2b_virtual_audio::is_b2b_master_device_installed();
        st.b2b_master_installed.store(installed, Ordering::Relaxed);
        res
    })
    .await
    .map_err(|e| format!("driver installer worker failed: {}", e))?
}

#[tauri::command]
pub fn set_audio_devices(
    state: State<'_, Arc<DesktopEngineState>>,
    input_id: String,
    output_id: String,
) -> Result<(), String> {
    *state.selected_input_id.lock().unwrap() = input_id.clone();
    *state.selected_output_id.lock().unwrap() = output_id.clone();
    if let Ok(tx) = state.audio_cmd_tx.lock() {
        let _ = tx.send(AudioDeviceCmd::SetDevices {
            input_id: input_id.clone(),
            output_id: output_id.clone(),
        });
    }
    let in_copy = input_id.clone();
    let out_copy = output_id.clone();
    state.update_preferences(|p| {
        p.selected_input_id = in_copy;
        p.selected_output_id = out_copy;
    });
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
            rt.apply_quality_profile(parsed)?;
        }
    }
    let prof_copy = profile.clone();
    state.update_preferences(|p| p.quality_profile = prof_copy);
    state
        .log
        .info("audio", format!("Audio quality profile -> {}", profile));
    let _ = state.refresh_snapshot_now();
    Ok(())
}

#[tauri::command]
pub fn set_signaling_url(
    state: State<'_, Arc<DesktopEngineState>>,
    url: String,
) -> Result<String, String> {
    let trimmed = url.trim().to_string();
    b2b_session_manager::parse_ws_url(&trimmed).map_err(|e| e.to_string())?;
    *state.signaling_url.lock().unwrap() = trimmed.clone();
    let saved = trimmed.clone();
    state.update_preferences(|p| p.signaling_url = Some(saved));
    Ok(trimmed)
}

#[tauri::command]
pub fn set_preferred_dj_app(
    state: State<'_, Arc<DesktopEngineState>>,
    app_id: String,
) -> Result<(), String> {
    let allowed = [
        "djay_pro",
        "rekordbox",
        "serato",
        "traktor",
        "virtualdj",
        "mixxx",
        "other",
    ];
    if !allowed.contains(&app_id.as_str()) {
        return Err(format!("unknown DJ app preset '{}'", app_id));
    }
    state.update_preferences(|p| p.preferred_dj_app = app_id);
    Ok(())
}

#[tauri::command]
pub fn set_recording_dir(
    state: State<'_, Arc<DesktopEngineState>>,
    dir: String,
) -> Result<String, String> {
    let trimmed = dir.trim().to_string();
    if trimmed.is_empty() {
        *state.recording_dir.lock().unwrap() = b2b_recording_engine::default_recording_dir();
        state.update_preferences(|p| p.recording_dir = None);
    } else {
        *state.recording_dir.lock().unwrap() = PathBuf::from(&trimmed);
        let saved = trimmed.clone();
        state.update_preferences(|p| p.recording_dir = Some(saved));
    }
    Ok(trimmed)
}

#[tauri::command]
pub async fn create_b2b_session(
    state: State<'_, Arc<DesktopEngineState>>,
    dj_name: String,
) -> Result<EngineSnapshotDto, String> {
    let st = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || st.create_session_blocking(dj_name))
        .await
        .map_err(|e| format!("session creation worker failed: {}", e))?
}

#[tauri::command]
pub async fn join_b2b_session(
    state: State<'_, Arc<DesktopEngineState>>,
    room_or_invite: String,
    dj_name: String,
) -> Result<EngineSnapshotDto, String> {
    let st = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || st.join_session_blocking(room_or_invite, dj_name))
        .await
        .map_err(|e| format!("session join worker failed: {}", e))?
}

#[tauri::command]
pub async fn disconnect_session(
    state: State<'_, Arc<DesktopEngineState>>,
) -> Result<EngineSnapshotDto, String> {
    let st = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || st.disconnect_blocking())
        .await
        .map_err(|e| format!("disconnect worker failed: {}", e))
}

#[tauri::command]
pub fn set_mixer_channel(
    state: State<'_, Arc<DesktopEngineState>>,
    channel_index: usize,
    gain_db: Option<f32>,
    muted: Option<bool>,
    solo: Option<bool>,
) -> Result<(), String> {
    // Shared Arc<ChannelControls> updates both idle and active mixers lock-free!
    let ctrl = match channel_index {
        0 => &state.dj1_ctrl,
        1 => &state.dj2_ctrl,
        _ => return Err("invalid channel index".into()),
    };
    if let Some(g) = gain_db {
        ctrl.set_gain_db(g);
    }
    if let Some(m) = muted {
        ctrl.set_muted(m);
    }
    if let Some(s) = solo {
        ctrl.set_solo(s);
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
    // Shared Arc<MasterControls> updates both idle and active mixers lock-free!
    if let Some(g) = gain_db {
        state.master_ctrl.set_gain_db(g);
    }
    if let Some(m) = muted {
        state.master_ctrl.set_muted(m);
    }
    if let Some(l) = limiter_enabled {
        state.master_ctrl.set_limiter_enabled(l);
    }
    Ok(())
}

#[tauri::command]
pub fn set_remote_monitor_gain(
    state: State<'_, Arc<DesktopEngineState>>,
    gain_db: f32,
) -> Result<(), String> {
    // Shared Arc<MonitorControls> updates live playback worker lock-free!
    state.monitor_ctrl.set_remote_gain_db(gain_db);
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
pub async fn start_multitrack_recording(
    state: State<'_, Arc<DesktopEngineState>>,
    output_dir: Option<String>,
    format: String,
) -> Result<(), String> {
    let fmt_copy = format.clone();
    let dir_copy = output_dir.clone().filter(|d| !d.trim().is_empty());
    state.update_preferences(|p| {
        p.recording_format = fmt_copy;
        if let Some(d) = dir_copy {
            p.recording_dir = Some(d);
        }
    });
    let st = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || st.start_recording_blocking(output_dir, format))
        .await
        .map_err(|e| format!("recording start worker failed: {}", e))?
}

#[tauri::command]
pub async fn stop_multitrack_recording(
    state: State<'_, Arc<DesktopEngineState>>,
) -> Result<String, String> {
    let st = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || st.stop_recording_blocking())
        .await
        .map_err(|e| format!("recording stop worker failed: {}", e))?
}

#[tauri::command]
pub fn set_sync_config(
    state: State<'_, Arc<DesktopEngineState>>,
    role: String,
    tempo_following: bool,
    sync_mode: Option<String>,
    link_enabled: Option<bool>,
) -> Result<(), String> {
    let parsed_role =
        SyncRole::from_str_name(&role).ok_or_else(|| format!("invalid sync role '{}'", role))?;
    let parsed_mode = match sync_mode {
        Some(m) => {
            SyncMode::from_str_name(&m).ok_or_else(|| format!("invalid sync mode '{}'", m))?
        }
        None => *state.idle_sync_mode.lock().unwrap(),
    };
    *state.idle_sync_role.lock().unwrap() = parsed_role;
    *state.idle_sync_mode.lock().unwrap() = parsed_mode;
    *state.idle_sync_tempo_following.lock().unwrap() = tempo_following;

    if let Ok(mut guard) = state.active_runtime.lock() {
        if let Some(ref mut rt) = *guard {
            rt.sync_engine.set_role(parsed_role);
            rt.sync_engine.set_sync_mode(parsed_mode);
            rt.sync_engine.set_tempo_following(tempo_following);
        }
    }

    if let Some(en) = link_enabled {
        let _ = state.set_ableton_link_enabled(en)?;
    }

    state.update_preferences(|p| {
        p.sync_role = parsed_role.as_str().to_string();
        p.sync_mode = parsed_mode.as_str().to_string();
        p.sync_tempo_following = tempo_following;
    });
    let _ = state.refresh_snapshot_now();
    Ok(())
}

#[tauri::command]
pub fn set_ableton_link_enabled(
    state: State<'_, Arc<DesktopEngineState>>,
    enabled: bool,
) -> Result<EngineSnapshotDto, String> {
    state.set_ableton_link_enabled(enabled)
}

#[tauri::command]
pub fn handoff_tempo_lead(
    state: State<'_, Arc<DesktopEngineState>>,
    action: String,
) -> Result<EngineSnapshotDto, String> {
    let take_lead = match action.as_str() {
        "take" => true,
        "pass" => false,
        _ => return Err(format!("invalid handoff action '{}'; expected 'take' or 'pass'", action)),
    };
    state.handoff_tempo_lead(take_lead)
}

#[tauri::command]
pub fn relock_sync_to_partner(
    state: State<'_, Arc<DesktopEngineState>>,
) -> Result<EngineSnapshotDto, String> {
    Ok(state.relock_sync_to_partner())
}

#[tauri::command]
pub fn export_diagnostics_json(state: State<'_, Arc<DesktopEngineState>>) -> String {
    state.log.export_json()
}
