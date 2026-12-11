// SPDX-License-Identifier: GPL-3.0-or-later
//! Typed Tauri 2 IPC commands bridging the React frontend to the decoupled Rust audio engine.
//!
//! All network I/O (`create_b2b_session`, `join_b2b_session`) and disk I/O
//! (`start_multitrack_recording`, `stop_multitrack_recording`, `disconnect_session`) run
//! asynchronously on Tauri's blocking pool so the WebView UI thread never freezes.
//! Mixer faders, mute/solo, limiter toggle, and Booth Monitor controls update lock-free atomics directly.

use crate::driver_installer::{
    inspect_driver_installer, launch_driver_installer as run_driver_installer,
    open_virtual_cable_website as open_virtual_cable_url, DriverInstallerStatusDto,
};
use crate::preferences::DesktopPreferences;
use crate::state::{
    DesktopEngineState, DeviceDto, DiagnosticDto, DjCompatDto, EngineSnapshotDto,
};
use b2b_audio_engine::{NoiseGatePreset, TalkbackMode};
use b2b_audio_playback::MonitorSourceMode;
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
        return Err("Virtual audio setup is already running.".into());
    }

    let st = Arc::clone(state.inner());
    let flag_guard = SetupFlagGuard(Arc::clone(&st.driver_setup_in_progress));
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = flag_guard;
        run_driver_installer(&action, &st.log)
    })
    .await
    .map_err(|e| format!("driver installer worker failed: {}", e))?
}

#[tauri::command]
pub async fn open_virtual_cable_website(
    state: State<'_, Arc<DesktopEngineState>>,
) -> Result<String, String> {
    let log = state.log.clone();
    tauri::async_runtime::spawn_blocking(move || open_virtual_cable_url(&log))
        .await
        .map_err(|e| format!("browser launcher worker failed: {}", e))?
}

#[tauri::command]
pub async fn open_vb_cable_website(
    state: State<'_, Arc<DesktopEngineState>>,
) -> Result<String, String> {
    let log = state.log.clone();
    tauri::async_runtime::spawn_blocking(move || open_virtual_cable_url(&log))
        .await
        .map_err(|e| format!("browser launcher worker failed: {}", e))?
}

#[tauri::command]
pub fn set_audio_devices(
    state: State<'_, Arc<DesktopEngineState>>,
    input_id: String,
    output_id: String,
) -> Result<EngineSnapshotDto, String> {
    Ok(state.set_audio_devices(input_id, output_id))
}

#[tauri::command]
pub fn set_mic_device(
    state: State<'_, Arc<DesktopEngineState>>,
    mic_id: String,
) -> Result<EngineSnapshotDto, String> {
    Ok(state.set_mic_device(mic_id))
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub fn set_talkback_config(
    state: State<'_, Arc<DesktopEngineState>>,
    mode: Option<String>,
    ptt_active: Option<bool>,
    on_air: Option<bool>,
    allow_partner_on_air: Option<bool>,
    ducking_enabled: Option<bool>,
    gate_preset: Option<String>,
    mic_gain_db: Option<f32>,
    partner_gain_db: Option<f32>,
    partner_muted: Option<bool>,
) -> Result<EngineSnapshotDto, String> {
    if let Some(ref m) = mode {
        let parsed =
            TalkbackMode::from_str_name(m).ok_or_else(|| format!("unknown talkback mode '{}'", m))?;
        state.talkback_ctrl.set_mode(parsed);
    }
    if let Some(ptt) = ptt_active {
        state.talkback_ctrl.set_ptt_active(ptt);
    }
    if let Some(air) = on_air {
        state.talkback_ctrl.set_on_air(air);
    }
    if let Some(allow) = allow_partner_on_air {
        state.talkback_ctrl.set_allow_partner_on_air(allow);
    }
    if let Some(duck) = ducking_enabled {
        state.talkback_ctrl.set_ducking_enabled(duck);
    }
    if let Some(ref gp) = gate_preset {
        let parsed = NoiseGatePreset::from_str_name(gp)
            .ok_or_else(|| format!("unknown noise gate preset '{}'", gp))?;
        state.talkback_ctrl.set_gate_preset(parsed);
    }
    if let Some(g) = mic_gain_db {
        state.talkback_ctrl.set_mic_gain_db(g);
    }
    if let Some(pg) = partner_gain_db {
        state.talkback_ctrl.set_partner_voice_gain_db(pg);
        state.monitor_ctrl.set_partner_voice_gain_db(pg);
    }
    if let Some(pm) = partner_muted {
        state.talkback_ctrl.set_partner_voice_muted(pm);
        state.monitor_ctrl.set_partner_voice_muted(pm);
    }

    // Persist ONLY safe non-live preferences (gate preset, ducking, gain trims).
    // NEVER persist `mode=open_mic`, `on_air=true`, or `allow_partner_on_air=true`!
    if ducking_enabled.is_some()
        || gate_preset.is_some()
        || mic_gain_db.is_some()
        || partner_gain_db.is_some()
    {
        let saved_gate = state.talkback_ctrl.gate_preset().as_str().to_string();
        let saved_duck = state.talkback_ctrl.is_ducking_enabled();
        let saved_mic_g = state.talkback_ctrl.mic_gain_db();
        let saved_part_g = state.talkback_ctrl.partner_voice_gain_db();
        state.update_preferences_debounced(|p| {
            p.talkback_gate_preset = saved_gate;
            p.talkback_ducking_enabled = saved_duck;
            p.talkback_mic_gain_db = saved_mic_g;
            p.talkback_partner_gain_db = saved_part_g;
        });
    }

    Ok(state.patch_cached_talkback_snapshot())
}

#[tauri::command]
pub fn panic_mute_talkback(
    state: State<'_, Arc<DesktopEngineState>>,
) -> Result<EngineSnapshotDto, String> {
    state.talkback_ctrl.panic_mute();
    state
        .log
        .info("audio", "Booth Talkback panic-muted -> Muted & Booth Intercom");
    Ok(state.patch_cached_talkback_snapshot())
}

#[tauri::command]
pub fn set_broadcast_output(
    state: State<'_, Arc<DesktopEngineState>>,
    output_id: String,
) -> Result<EngineSnapshotDto, String> {
    Ok(state.set_broadcast_output(output_id))
}

#[tauri::command]
pub fn auto_detect_virtual_cable(
    state: State<'_, Arc<DesktopEngineState>>,
) -> Result<Option<DeviceDto>, String> {
    Ok(state.auto_detect_and_select_virtual_cable())
}

#[tauri::command]
pub fn trigger_broadcast_test_tone(
    state: State<'_, Arc<DesktopEngineState>>,
) -> Result<EngineSnapshotDto, String> {
    state.trigger_broadcast_test_tone()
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
    // Shared Arc<MonitorControls> updates live playback worker lock-free (zero fsync, zero active_runtime lock)!
    state.monitor_ctrl.set_remote_gain_db(gain_db);
    state.update_preferences_debounced(|p| p.monitor_remote_gain_db = gain_db.clamp(-96.0, 12.0));
    let _ = state.patch_cached_monitor_snapshot();
    Ok(())
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub fn set_monitor_config(
    state: State<'_, Arc<DesktopEngineState>>,
    mode: Option<String>,
    remote_gain_db: Option<f32>,
    local_gain_db: Option<f32>,
    master_gain_db: Option<f32>,
    hear_remote: Option<bool>,
    hear_local: Option<bool>,
    muted: Option<bool>,
) -> Result<EngineSnapshotDto, String> {
    if let Some(ref m) = mode {
        let parsed = MonitorSourceMode::from_str_name(m)
            .ok_or_else(|| format!("unknown monitor mode '{}'", m))?;
        state.monitor_ctrl.set_mode(parsed);
    }
    if let Some(g) = remote_gain_db {
        state.monitor_ctrl.set_remote_gain_db(g);
    }
    if let Some(g) = local_gain_db {
        state.monitor_ctrl.set_local_monitor_gain_db(g);
    }
    if let Some(g) = master_gain_db {
        state.monitor_ctrl.set_master_monitor_gain_db(g);
    }
    if let Some(hr) = hear_remote {
        state.monitor_ctrl.set_hear_remote(hr);
    }
    if let Some(hl) = hear_local {
        state.monitor_ctrl.set_hear_local(hl);
    }
    if let Some(m) = muted {
        state.monitor_ctrl.set_muted(m);
    }

    // Queue debounced background preference persistence (zero UI fsync during 60 Hz fader drags!)
    let saved_mode = state.monitor_ctrl.mode().as_str().to_string();
    let saved_rem = state.monitor_ctrl.remote_gain_db();
    let saved_loc = state.monitor_ctrl.local_monitor_gain_db();
    let saved_mst = state.monitor_ctrl.master_monitor_gain_db();
    let saved_hr = state.monitor_ctrl.is_hear_remote();
    let saved_hl = state.monitor_ctrl.is_hear_local();
    state.update_preferences_debounced(|p| {
        p.monitor_mode = saved_mode;
        p.monitor_remote_gain_db = saved_rem;
        p.monitor_local_gain_db = saved_loc;
        p.monitor_master_gain_db = saved_mst;
        p.monitor_hear_remote = saved_hr;
        p.monitor_hear_local = saved_hl;
    });

    // Patch leaf cached_snapshot directly — NEVER locks active_runtime on slider drags!
    Ok(state.patch_cached_monitor_snapshot())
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
