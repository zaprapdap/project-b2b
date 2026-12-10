// SPDX-License-Identifier: GPL-3.0-or-later
//! Cross-platform 1-click `B2B Master` virtual audio driver installer integration
//! and Windows user-mode bridge auto-launcher.
//!
//! Strictly respects OS security models (Windows UAC + Secure Boot driver signing,
//! macOS Installer.app admin prompt) and never attempts to bypass OS protections.

use b2b_telemetry::DiagnosticLog;
use b2b_virtual_audio::is_b2b_master_device_installed;
use serde::{Deserialize, Serialize};
#[cfg(any(target_os = "windows", target_os = "macos"))]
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

#[cfg(target_os = "windows")]
fn find_windows_driver_setup() -> (Option<PathBuf>, bool) {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("driver").join("B2BMaster-Driver-Setup.exe"));
            candidates.push(dir.join("B2BMaster-Driver-Setup.exe"));
        }
    }
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        candidates.push(
            PathBuf::from(pf)
                .join("B2B Connect")
                .join("Driver")
                .join("B2BMaster-Driver-Setup.exe"),
        );
    }

    let mut fallback: Option<PathBuf> = None;
    for setup_exe in candidates {
        if setup_exe.is_file() {
            let dir = setup_exe.parent();
            let has_sys = dir.is_some_and(|d| {
                (d.join("B2BMaster.inf").is_file() && d.join("B2BMaster.sys").is_file())
                    || (d.join("driver").join("B2BMaster.inf").is_file()
                        && d.join("driver").join("B2BMaster.sys").is_file())
            });
            if has_sys {
                return (Some(setup_exe), true);
            }
            if fallback.is_none() {
                fallback = Some(setup_exe);
            }
        }
    }
    (fallback, false)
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

/// Inspect OS, `B2B Master` availability, and bundled 1-click installer readiness honestly.
pub fn inspect_driver_installer() -> DriverInstallerStatusDto {
    let installed = is_b2b_master_device_installed();

    #[cfg(target_os = "windows")]
    {
        let (setup_exe, has_sys) = find_windows_driver_setup();
        let installer_available = setup_exe.is_some();
        let can_install = installer_available && has_sys;
        let can_uninstall = installer_available && installed;

        let message = if installed && can_install {
            "B2B Master is installed and ready for OBS Studio. You can Repair or Uninstall in one click."
                .into()
        } else if installed {
            "B2B Master is installed and ready for OBS Studio.".into()
        } else if can_install {
            "Click 'Install B2B Master Driver' to launch the native 1-click Windows setup (a standard Windows admin prompt will appear)."
                .into()
        } else if installer_available {
            "B2BMaster-Driver-Setup.exe is bundled, but the WDK-built & Microsoft-signed B2BMaster.sys driver package is not yet present alongside it."
                .into()
        } else {
            "Run the B2B Connect Windows installer (.exe) or B2BMaster-Driver-Setup.exe from a signed release package to install B2B Master."
                .into()
        };

        DriverInstallerStatusDto {
            platform: "windows".into(),
            installed,
            installer_available,
            installer_path: setup_exe.map(|p| p.display().to_string()),
            can_install,
            can_uninstall,
            message,
        }
    }

    #[cfg(target_os = "macos")]
    {
        let pkg = find_macos_driver_pkg();
        let installer_available = pkg.is_some();
        let message = if installed {
            "B2B Master Core Audio HAL plug-in is installed and ready for OBS Studio.".into()
        } else if installer_available {
            "Click 'Install B2B Master Driver' to open the macOS installer package (B2BMaster-macOS.pkg)."
                .into()
        } else {
            "Install B2BMaster-macOS.pkg from the signed macOS release (or run drivers/macos/scripts/install_macos_driver.sh in a developer build)."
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

/// Launch the native platform installer (`action`: `"install"`, `"repair"`, or `"uninstall"`).
/// On Windows this runs via `ShellExecuteExW` and waits for completion so the UI surfaces
/// real UAC cancellations / exit codes and refreshes immediately when setup exits.
pub fn launch_driver_installer(action: &str, log: &DiagnosticLog) -> Result<String, String> {
    if !matches!(action, "install" | "repair" | "uninstall") {
        return Err(format!("unsupported driver action '{}'", action));
    }

    #[cfg(target_os = "windows")]
    {
        use std::ffi::c_void;
        use std::os::windows::ffi::OsStrExt;

        const SEE_MASK_NOCLOSEPROCESS: u32 = 0x0000_0040;
        const SW_SHOWNORMAL: i32 = 1;
        const INFINITE: u32 = 0xFFFF_FFFF;
        const ERROR_CANCELLED: u32 = 1223;

        #[repr(C)]
        struct ShellExecuteInfoW {
            cb_size: u32,
            f_mask: u32,
            hwnd: *mut c_void,
            lp_verb: *const u16,
            lp_file: *const u16,
            lp_parameters: *const u16,
            lp_directory: *const u16,
            n_show: i32,
            h_inst_app: *mut c_void,
            lp_id_list: *mut c_void,
            lp_class: *const u16,
            hkey_class: *mut c_void,
            dw_hot_key: u32,
            h_icon_or_monitor: *mut c_void,
            h_process: *mut c_void,
        }

        #[link(name = "shell32")]
        extern "system" {
            fn ShellExecuteExW(p_exec_info: *mut ShellExecuteInfoW) -> i32;
        }

        #[link(name = "kernel32")]
        extern "system" {
            fn GetLastError() -> u32;
            fn WaitForSingleObject(h: *mut c_void, dw_milliseconds: u32) -> u32;
            fn GetExitCodeProcess(h: *mut c_void, lp_exit_code: *mut u32) -> i32;
            fn CloseHandle(h: *mut c_void) -> i32;
        }

        let (Some(setup_exe), has_sys) = find_windows_driver_setup() else {
            return Err(
                "B2BMaster-Driver-Setup.exe was not found next to the application. Download the official Windows installer package."
                    .into(),
            );
        };
        if matches!(action, "install" | "repair") && !has_sys {
            return Err(
                "Signed B2BMaster.sys driver binary is not bundled in this development build. Build & sign B2BMaster.sys via WDK + Microsoft Partner Center first."
                    .into(),
            );
        }

        let flag = match action {
            "install" => "--install",
            "repair" => "--repair",
            "uninstall" => "--uninstall",
            _ => unreachable!(),
        };

        let to_wide = |s: &std::ffi::OsStr| -> Vec<u16> {
            s.encode_wide().chain(std::iter::once(0)).collect()
        };

        let verb_w = to_wide(std::ffi::OsStr::new("runas"));
        let file_w = to_wide(setup_exe.as_os_str());
        let args_w = to_wide(std::ffi::OsStr::new(flag));
        let dir_w = setup_exe
            .parent()
            .map(|d| to_wide(d.as_os_str()))
            .unwrap_or_else(|| vec![0]);

        let mut sei: ShellExecuteInfoW = unsafe { std::mem::zeroed() };
        sei.cb_size = std::mem::size_of::<ShellExecuteInfoW>() as u32;
        sei.f_mask = SEE_MASK_NOCLOSEPROCESS;
        sei.lp_verb = verb_w.as_ptr();
        sei.lp_file = file_w.as_ptr();
        sei.lp_parameters = args_w.as_ptr();
        sei.lp_directory = dir_w.as_ptr();
        sei.n_show = SW_SHOWNORMAL;

        log.info(
            "driver",
            format!("Launching B2BMaster-Driver-Setup.exe {}", flag),
        );

        let ok = unsafe { ShellExecuteExW(&mut sei) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err == ERROR_CANCELLED {
                return Err(
                    "Windows administrator prompt (UAC) was cancelled. Approve the prompt to install, repair, or uninstall B2B Master."
                        .into(),
                );
            }
            return Err(format!(
                "Could not launch B2BMaster-Driver-Setup.exe (Windows error {}).",
                err
            ));
        }

        let mut exit_code: u32 = 0;
        if !sei.h_process.is_null() {
            unsafe {
                WaitForSingleObject(sei.h_process, INFINITE);
                GetExitCodeProcess(sei.h_process, &mut exit_code);
                CloseHandle(sei.h_process);
            }
        }

        if exit_code != 0 {
            log.warn(
                "driver",
                format!(
                    "B2BMaster-Driver-Setup.exe {} exited with code {}",
                    flag, exit_code
                ),
            );
            return Err(format!(
                "B2B Master driver setup ({}) exited with code {}. Review the dialog or %LOCALAPPDATA%\\B2BConnect\\driver-setup.log for details.",
                action, exit_code
            ));
        }

        log.info(
            "driver",
            format!("B2BMaster-Driver-Setup.exe {} completed cleanly", flag),
        );
        Ok(match action {
            "install" => "B2B Master virtual audio device installed successfully.".into(),
            "repair" => "B2B Master virtual audio device repaired successfully.".into(),
            "uninstall" => "B2B Master virtual audio device uninstalled cleanly.".into(),
            _ => unreachable!(),
        })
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
                "B2BMaster-macOS.pkg was not found inside the application bundle. Run drivers/macos/scripts/install_macos_driver.sh in a developer build."
                    .into(),
            );
        };
        std::process::Command::new("open")
            .arg(&pkg)
            .spawn()
            .map_err(|e| format!("failed to open {}: {}", pkg.display(), e))?;
        log.info("driver", format!("Opened macOS driver installer {}", pkg.display()));
        Ok("Opened B2BMaster-macOS.pkg in macOS Installer.".into())
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = log;
        Err("No separate virtual audio driver installer is needed on Linux.".into())
    }
}

/// On Windows, ensure the companion `b2b_win_bridge.exe` process is running under the
/// current DJ's non-elevated user account so `%LOCALAPPDATA%\B2BConnect\b2b_connect_master_v1.shm`
/// matches the desktop app's shared-memory ring file. Skips spawning while
/// `B2BMaster-Driver-Setup.exe` is running so Repair/Uninstall never hits locked handles.
#[cfg(target_os = "windows")]
pub fn ensure_windows_bridge_running(log: &DiagnosticLog) {
    use std::ffi::c_void;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const INVALID_HANDLE_VALUE: *mut c_void = -1isize as *mut c_void;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut c_void;
        fn Process32FirstW(snapshot: *mut c_void, entry: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(snapshot: *mut c_void, entry: *mut ProcessEntry32W) -> i32;
        fn CloseHandle(h: *mut c_void) -> i32;
    }

    let skip_spawn = unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap.is_null() || snap == INVALID_HANDLE_VALUE {
            false
        } else {
            let mut entry: ProcessEntry32W = std::mem::zeroed();
            entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
            let mut skip = false;
            if Process32FirstW(snap, &mut entry) != 0 {
                loop {
                    let end = entry
                        .sz_exe_file
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.sz_exe_file.len());
                    let exe = String::from_utf16_lossy(&entry.sz_exe_file[..end]);
                    if exe.eq_ignore_ascii_case("b2b_win_bridge.exe")
                        || exe.eq_ignore_ascii_case("B2BMaster-Driver-Setup.exe")
                    {
                        skip = true;
                        break;
                    }
                    if Process32NextW(snap, &mut entry) == 0 {
                        break;
                    }
                }
            }
            let _ = CloseHandle(snap);
            skip
        }
    };
    if skip_spawn {
        return;
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("driver").join("b2b_win_bridge.exe"));
            candidates.push(dir.join("b2b_win_bridge.exe"));
        }
    }
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        candidates.push(
            PathBuf::from(pf)
                .join("B2B Connect")
                .join("Driver")
                .join("b2b_win_bridge.exe"),
        );
    }

    if let Some(bridge_exe) = candidates.into_iter().find(|p| p.is_file()) {
        match Command::new(&bridge_exe)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(_) => log.info(
                "driver",
                format!(
                    "Started B2B Master Windows audio bridge ({})",
                    bridge_exe.display()
                ),
            ),
            Err(e) => log.warn(
                "driver",
                format!("Could not start b2b_win_bridge.exe: {}", e),
            ),
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub fn ensure_windows_bridge_running(_log: &DiagnosticLog) {}
