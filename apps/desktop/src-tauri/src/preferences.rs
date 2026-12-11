// SPDX-License-Identifier: GPL-3.0-or-later
//! Local-only desktop preferences persistence (zero accounts, zero cloud telemetry).
//!
//! Saves signaling URL, DJ name, preferred DJ app, audio device IDs, recording preferences,
//! and Ableton Link / Sync mode into a plain JSON file inside the OS user-config directory
//! using atomic write-to-temp + rename so sudden crashes never corrupt settings.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopPreferences {
    pub signaling_url: Option<String>,
    pub dj_name: String,
    pub preferred_dj_app: String,
    pub selected_input_id: String,
    pub selected_output_id: String,
    /// Dedicated Master Broadcast Output device ID (`"auto"`, `"none"`, or an OS output ID).
    pub selected_broadcast_output_id: String,
    /// Optional separate DJ Booth Talkback microphone input ID (`"none"` by default).
    pub selected_mic_id: String,
    /// Open-mic noise gate preset (`"quiet_room"`, `"booth"`, `"loud_club"`).
    pub talkback_gate_preset: String,
    /// Smooth -6 dB broadcast music auto-ducking while an On-Air mic speaks.
    pub talkback_ducking_enabled: bool,
    pub talkback_mic_gain_db: f32,
    pub talkback_partner_gain_db: f32,
    /// Local booth monitor source mode: `"partner_only"`, `"master_mix"`, or `"custom_mix"`.
    pub monitor_mode: String,
    pub monitor_remote_gain_db: f32,
    pub monitor_local_gain_db: f32,
    pub monitor_master_gain_db: f32,
    pub monitor_hear_remote: bool,
    pub monitor_hear_local: bool,
    pub quality_profile: String,
    pub recording_dir: Option<String>,
    pub recording_format: String,
    pub ableton_link_enabled: bool,
    pub sync_role: String,
    pub sync_mode: String,
    pub sync_tempo_following: bool,
}

impl Default for DesktopPreferences {
    fn default() -> Self {
        Self {
            signaling_url: None,
            dj_name: "DJ Booth 1".to_string(),
            preferred_dj_app: "djay_pro".to_string(),
            selected_input_id: "default".to_string(),
            selected_output_id: "default".to_string(),
            selected_broadcast_output_id: if cfg!(any(target_os = "windows", target_os = "macos")) {
                "auto".to_string()
            } else {
                "none".to_string()
            },
            selected_mic_id: "none".to_string(),
            talkback_gate_preset: "booth".to_string(),
            talkback_ducking_enabled: true,
            talkback_mic_gain_db: 0.0,
            talkback_partner_gain_db: 0.0,
            monitor_mode: "partner_only".to_string(),
            monitor_remote_gain_db: 0.0,
            monitor_local_gain_db: 0.0,
            monitor_master_gain_db: 0.0,
            monitor_hear_remote: true,
            monitor_hear_local: false,
            quality_profile: "performance".to_string(),
            recording_dir: None,
            recording_format: "wav_float32".to_string(),
            ableton_link_enabled: false,
            sync_role: "off".to_string(),
            sync_mode: "bpm_only".to_string(),
            sync_tempo_following: true,
        }
    }
}

pub fn preferences_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            let trimmed = appdata.trim();
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed).join("B2BConnect").join("preferences.json"));
            }
        }
        return None;
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return Some(
                    PathBuf::from(trimmed)
                        .join("Library")
                        .join("Application Support")
                        .join("org.b2bconnect.desktop")
                        .join("preferences.json"),
                );
            }
        }
        return None;
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            let trimmed = xdg.trim();
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed).join("b2b-connect").join("preferences.json"));
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return Some(
                    PathBuf::from(trimmed)
                        .join(".config")
                        .join("b2b-connect")
                        .join("preferences.json"),
                );
            }
        }
        None
    }
}

pub fn load_preferences() -> DesktopPreferences {
    let Some(path) = preferences_path() else {
        return DesktopPreferences::default();
    };
    let Ok(raw) = fs::read_to_string(&path) else {
        return DesktopPreferences::default();
    };
    serde_json::from_str::<DesktopPreferences>(&raw).unwrap_or_default()
}

#[cfg(target_os = "windows")]
fn replace_file_atomic(tmp_path: &std::path::Path, dst_path: &std::path::Path) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;

    extern "system" {
        fn MoveFileExW(
            lp_existing_file_name: *const u16,
            lp_new_file_name: *const u16,
            dw_flags: u32,
        ) -> i32;
    }

    fn to_wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    let src_w = to_wide(tmp_path.as_os_str());
    let dst_w = to_wide(dst_path.as_os_str());
    let ok = unsafe {
        MoveFileExW(
            src_w.as_ptr(),
            dst_w.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        return Err(format!(
            "failed to atomically replace preferences file: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn replace_file_atomic(tmp_path: &std::path::Path, dst_path: &std::path::Path) -> Result<(), String> {
    fs::rename(tmp_path, dst_path)
        .map_err(|e| format!("failed to commit preferences file: {}", e))
}

pub fn save_preferences(prefs: &DesktopPreferences) -> Result<(), String> {
    use std::io::Write;

    let Some(path) = preferences_path() else {
        return Ok(());
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create preferences directory: {}", e))?;
    }
    let json = serde_json::to_string_pretty(prefs)
        .map_err(|e| format!("failed to serialize preferences: {}", e))?;
    let tmp_path = path.with_extension("json.tmp");
    {
        let mut f = fs::File::create(&tmp_path)
            .map_err(|e| format!("failed to create temporary preferences file: {}", e))?;
        f.write_all(json.as_bytes())
            .map_err(|e| format!("failed to write temporary preferences file: {}", e))?;
        let _ = f.sync_all();
    }
    replace_file_atomic(&tmp_path, &path)
}
