// SPDX-License-Identifier: GPL-3.0-or-later
pub mod commands;
pub mod driver_installer;
pub mod preferences;
pub mod state;

use state::DesktopEngineState;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let engine_state = DesktopEngineState::new();
    tauri::Builder::default()
        .manage(engine_state)
        .invoke_handler(tauri::generate_handler![
            commands::get_engine_snapshot,
            commands::get_saved_preferences,
            commands::get_signaling_url,
            commands::list_audio_devices,
            commands::run_audio_diagnostics,
            commands::get_dj_compatibility,
            commands::get_driver_installer_status,
            commands::launch_driver_installer,
            commands::open_virtual_cable_website,
            commands::open_vb_cable_website,
            commands::set_audio_devices,
            commands::set_mic_device,
            commands::set_talkback_config,
            commands::panic_mute_talkback,
            commands::set_broadcast_output,
            commands::auto_detect_virtual_cable,
            commands::trigger_broadcast_test_tone,
            commands::set_quality_profile,
            commands::set_signaling_url,
            commands::set_preferred_dj_app,
            commands::set_recording_dir,
            commands::create_b2b_session,
            commands::join_b2b_session,
            commands::disconnect_session,
            commands::set_mixer_channel,
            commands::set_mixer_master,
            commands::set_remote_monitor_gain,
            commands::set_monitor_config,
            commands::clear_clip_indicators,
            commands::start_multitrack_recording,
            commands::stop_multitrack_recording,
            commands::set_sync_config,
            commands::set_ableton_link_enabled,
            commands::handoff_tempo_lead,
            commands::relock_sync_to_partner,
            commands::export_diagnostics_json,
        ])
        .run(tauri::generate_context!())
        .expect("error running B2B Connect desktop application");
}
