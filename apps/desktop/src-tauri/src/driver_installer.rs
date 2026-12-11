// SPDX-License-Identifier: GPL-3.0-or-later
//! Platform virtual cable helper & clean, jargon-free OBS routing status.
//!
//! - **Windows:** Guides DJs to free **VB-Cable** (`https://vb-audio.com/Cable/`) or OBS Studio's
//!   built-in Application Audio Capture.
//! - **macOS:** Guides DJs to free **BlackHole 2ch** (`https://existential.audio/blackhole/`) or
//!   OBS Studio's built-in Application Audio Capture.
//! - **Linux:** Works with PipeWire / ALSA virtual outputs or monitor sources.

#[cfg(target_os = "macos")]
use b2b_audio_playback::broadcast::BLACKHOLE_OFFICIAL_URL;
#[cfg(not(target_os = "macos"))]
use b2b_audio_playback::broadcast::VB_CABLE_OFFICIAL_URL;
use b2b_telemetry::DiagnosticLog;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriverInstallerStatusDto {
    pub platform: String,
    pub installed: bool,
    pub installer_available: bool,
    pub installer_path: Option<String>,
    pub can_install: bool,
    pub can_uninstall: bool,
    pub message: String,
}

/// Inspect platform virtual-cable guidance cleanly without OS/driver jargon.
pub fn inspect_driver_installer() -> DriverInstallerStatusDto {
    #[cfg(target_os = "windows")]
    {
        DriverInstallerStatusDto {
            platform: "windows".into(),
            installed: false,
            installer_available: false,
            installer_path: None,
            can_install: false,
            can_uninstall: false,
            message: "For OBS Studio or Streamlabs, install free VB-Cable and pick 'CABLE Input' in Audio Setup Step 5 — or use OBS Application Audio Capture directly."
                .into(),
        }
    }

    #[cfg(target_os = "macos")]
    {
        DriverInstallerStatusDto {
            platform: "macos".into(),
            installed: false,
            installer_available: false,
            installer_path: None,
            can_install: false,
            can_uninstall: false,
            message: "For OBS Studio or Streamlabs, install free BlackHole 2ch and pick 'BlackHole 2ch' in Audio Setup Step 5 — or use OBS Application Audio Capture directly."
                .into(),
        }
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        DriverInstallerStatusDto {
            platform: "linux".into(),
            installed: false,
            installer_available: false,
            installer_path: None,
            can_install: false,
            can_uninstall: false,
            message: "Select a PipeWire / ALSA virtual output or monitor source in Audio Setup Step 5 to feed OBS Studio."
                .into(),
        }
    }
}

/// Legacy command stub kept for backwards compatibility; virtual audio routing now uses
/// VB-Cable (Windows), BlackHole 2ch (macOS), or OBS Application Audio Capture.
pub fn launch_driver_installer(action: &str, log: &DiagnosticLog) -> Result<String, String> {
    let _ = log;
    if !matches!(action, "install" | "repair" | "uninstall") {
        return Err(format!("unsupported action '{}'", action));
    }

    #[cfg(target_os = "macos")]
    {
        Err(
            "Install free BlackHole 2ch and select it in Audio & Wizard -> Step 5, or use OBS Application Audio Capture."
                .into(),
        )
    }

    #[cfg(target_os = "windows")]
    {
        Err(
            "Install free VB-Cable and select 'CABLE Input' in Audio & Wizard -> Step 5, or use OBS Application Audio Capture."
                .into(),
        )
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        Err("Select a PipeWire or ALSA virtual output in Audio & Wizard -> Step 5.".into())
    }
}

/// Safely open the platform's official free virtual audio cable website in the user's default browser:
/// - Windows: `https://vb-audio.com/Cable/` (VB-Cable)
/// - macOS: `https://existential.audio/blackhole/` (BlackHole 2ch)
/// - Linux: `https://vb-audio.com/Cable/`
///
/// Strictly hardcoded HTTPS URLs — never accepts arbitrary user input.
/// Must be called from a background blocking thread (never the UI thread).
pub fn open_virtual_cable_website(log: &DiagnosticLog) -> Result<String, String> {
    #[cfg(target_os = "windows")]
    {
        use std::ffi::c_void;
        use std::os::windows::ffi::OsStrExt;

        const SW_SHOWNORMAL: i32 = 1;
        const COINIT_APARTMENTTHREADED: u32 = 0x2;
        const COINIT_DISABLE_OLE1DDE: u32 = 0x4;
        const S_OK: i32 = 0;
        const S_FALSE: i32 = 1;

        #[link(name = "ole32")]
        extern "system" {
            fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> i32;
            fn CoUninitialize();
        }

        #[link(name = "shell32")]
        extern "system" {
            fn ShellExecuteW(
                hwnd: *mut c_void,
                lp_operation: *const u16,
                lp_file: *const u16,
                lp_parameters: *const u16,
                lp_directory: *const u16,
                n_show_cmd: i32,
            ) -> *mut c_void;
        }

        struct ComGuard(bool);
        impl Drop for ComGuard {
            fn drop(&mut self) {
                if self.0 {
                    unsafe {
                        CoUninitialize();
                    }
                }
            }
        }

        let com_hr = unsafe {
            CoInitializeEx(
                std::ptr::null_mut(),
                COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE,
            )
        };
        let _com_guard = ComGuard(com_hr == S_OK || com_hr == S_FALSE);

        let to_wide = |s: &str| -> Vec<u16> {
            std::ffi::OsStr::new(s)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        };
        let op = to_wide("open");
        let url = to_wide(VB_CABLE_OFFICIAL_URL);
        let rc = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                op.as_ptr(),
                url.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        } as usize;
        if rc <= 32 {
            return Err(format!(
                "Could not open browser automatically (code {}). Visit {} in your browser.",
                rc, VB_CABLE_OFFICIAL_URL
            ));
        }
        log.info("audio", "Opened official VB-Cable download page");
        Ok(format!("Opened {} in your browser.", VB_CABLE_OFFICIAL_URL))
    }

    #[cfg(target_os = "macos")]
    {
        let status = std::process::Command::new("open")
            .arg(BLACKHOLE_OFFICIAL_URL)
            .status()
            .map_err(|e| format!("failed to open {}: {}", BLACKHOLE_OFFICIAL_URL, e))?;
        if !status.success() {
            return Err(format!(
                "Could not open browser automatically (status {}). Visit {} in your browser.",
                status, BLACKHOLE_OFFICIAL_URL
            ));
        }
        log.info("audio", "Opened official BlackHole 2ch download page");
        Ok(format!(
            "Opened {} in your browser.",
            BLACKHOLE_OFFICIAL_URL
        ))
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let status = std::process::Command::new("xdg-open")
            .arg(VB_CABLE_OFFICIAL_URL)
            .status()
            .map_err(|e| format!("failed to open {}: {}", VB_CABLE_OFFICIAL_URL, e))?;
        if !status.success() {
            return Err(format!(
                "Could not open browser automatically (status {}). Visit {} in your browser.",
                status, VB_CABLE_OFFICIAL_URL
            ));
        }
        log.info("audio", "Opened official virtual cable download page");
        Ok(format!("Opened {} in your browser.", VB_CABLE_OFFICIAL_URL))
    }
}

/// Alias kept for backwards compatibility with v0.3.0 command callers.
pub fn open_vb_cable_website(log: &DiagnosticLog) -> Result<String, String> {
    open_virtual_cable_website(log)
}
