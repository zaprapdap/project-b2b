// SPDX-License-Identifier: GPL-3.0-or-later
//! Platform virtual audio status and installer integration.
//!
//! - **Windows (v0.3.0+):** Retires the unsigned custom `B2BMaster.sys` kernel driver completely.
//!   Windows DJs keep Secure Boot ON with zero driver installs via B2B Connect's built-in
//!   **Master Broadcast Output** (auto-detecting free, Microsoft-signed VB-Cable / VoiceMeeter
//!   or routing to any spare output / OBS Application Audio Capture).
//! - **macOS:** Keeps the native user-space `B2BMaster.driver` Core Audio HAL plug-in (no kernel
//!   extension needed) and its `B2BMaster-macOS.pkg` installer.
//! - **Linux:** Uses the shared-memory ring and PipeWire / ALSA monitor sources without a kernel driver.

use b2b_audio_playback::broadcast::VB_CABLE_OFFICIAL_URL;
use b2b_telemetry::DiagnosticLog;
#[cfg(not(target_os = "windows"))]
use b2b_virtual_audio::is_b2b_master_device_installed;
use serde::{Deserialize, Serialize};
#[cfg(target_os = "macos")]
use std::path::PathBuf;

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

#[cfg(target_os = "macos")]
fn find_macos_driver_pkg() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("..").join("Resources").join("B2BMaster-macOS.pkg"));
            candidates.push(dir.join("B2BMaster-macOS.pkg"));
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Inspect OS virtual audio readiness honestly.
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
            message: "Windows uses B2B Connect's zero-driver Master Broadcast Output (Secure Boot safe — no custom .sys driver required). Select VB-Cable (CABLE Input) or any playback device in Audio Setup Step 5."
                .into(),
        }
    }

    #[cfg(target_os = "macos")]
    {
        let installed = is_b2b_master_device_installed();
        let pkg = find_macos_driver_pkg();
        let installer_available = pkg.is_some();
        let message = if installed {
            "B2B Master Core Audio HAL plug-in is installed and ready for OBS Studio.".into()
        } else if installer_available {
            "Click 'Install B2B Master Driver' to open the macOS installer package (B2BMaster-macOS.pkg)."
                .into()
        } else {
            "Download B2BMaster-driver-macos-universal.tar.gz from the GitHub Release and copy B2BMaster.driver into /Library/Audio/Plug-Ins/HAL/ (or run drivers/macos/scripts/install_macos_driver.sh in a developer build)."
                .into()
        };

        DriverInstallerStatusDto {
            platform: "macos".into(),
            installed,
            installer_available,
            installer_path: pkg.map(|p| p.display().to_string()),
            can_install: installer_available,
            can_uninstall: false,
            message,
        }
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let installed = is_b2b_master_device_installed();
        DriverInstallerStatusDto {
            platform: "linux".into(),
            installed,
            installer_available: false,
            installer_path: None,
            can_install: false,
            can_uninstall: false,
            message: "On Linux, B2B Connect writes to the shared-memory ring and works with PipeWire/ALSA monitor sources without a separate kernel driver installer."
                .into(),
        }
    }
}

/// Launch the native platform virtual audio installer (macOS Core Audio HAL `.pkg` only).
pub fn launch_driver_installer(action: &str, log: &DiagnosticLog) -> Result<String, String> {
    if !matches!(action, "install" | "repair" | "uninstall") {
        return Err(format!("unsupported driver action '{}'", action));
    }

    #[cfg(target_os = "windows")]
    {
        let _ = log;
        Err(
            "Windows no longer requires a custom B2BMaster.sys kernel driver (v0.3.0+). Pick VB-Cable (CABLE Input) or any playback output in Audio & Wizard -> Step 5."
                .into(),
        )
    }

    #[cfg(target_os = "macos")]
    {
        if action == "uninstall" {
            return Err(
                "To uninstall B2B Master on macOS, run drivers/macos/scripts/uninstall_macos_driver.sh."
                    .into(),
            );
        }
        let Some(pkg) = find_macos_driver_pkg() else {
            return Err(
                "B2BMaster-macOS.pkg was not found inside the application bundle. Download B2BMaster-driver-macos-universal.tar.gz from the GitHub Release or run drivers/macos/scripts/install_macos_driver.sh."
                    .into(),
            );
        };
        let status = std::process::Command::new("open")
            .arg(&pkg)
            .status()
            .map_err(|e| format!("failed to open {}: {}", pkg.display(), e))?;
        if !status.success() {
            return Err(format!(
                "macOS Installer launcher exited with status {} for {}",
                status,
                pkg.display()
            ));
        }
        log.info("driver", format!("Opened macOS driver installer {}", pkg.display()));
        Ok("Opened B2BMaster-macOS.pkg in macOS Installer.".into())
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = log;
        Err("No separate virtual audio driver installer is needed on Linux.".into())
    }
}

/// Safely open the hardcoded official VB-Cable download page (`https://vb-audio.com/Cable/`)
/// in the user's default browser. Strictly hardcoded HTTPS URL — never accepts user input.
/// Must be called from a background blocking thread (never the UI thread).
pub fn open_vb_cable_website(log: &DiagnosticLog) -> Result<String, String> {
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
            .arg(VB_CABLE_OFFICIAL_URL)
            .status()
            .map_err(|e| format!("failed to open {}: {}", VB_CABLE_OFFICIAL_URL, e))?;
        if !status.success() {
            return Err(format!(
                "Could not open browser automatically (status {}). Visit {} in your browser.",
                status, VB_CABLE_OFFICIAL_URL
            ));
        }
        log.info("audio", "Opened official VB-Cable download page");
        Ok(format!("Opened {} in your browser.", VB_CABLE_OFFICIAL_URL))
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
        log.info("audio", "Opened official VB-Cable download page");
        Ok(format!("Opened {} in your browser.", VB_CABLE_OFFICIAL_URL))
    }
}
