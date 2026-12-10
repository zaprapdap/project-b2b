/* SPDX-License-Identifier: GPL-3.0-or-later */
/* B2B Connect - Native 1-Click Windows Virtual Audio Driver Installer (`B2BMaster-Driver-Setup.exe`)
 *
 * Implements Section 7.4 (Driver Installation Experience) on Windows 10 & 11 (x64 / ARM64):
 *   1. Runs natively with an embedded UAC `requireAdministrator` manifest (zero PowerShell needed)
 *   2. Properly creates and updates the root-enumerated `ROOT\B2BMasterAudio` virtual audio device
 *      via official Windows SetupAPI / NewDev APIs so "B2B Master" appears immediately in OBS Studio
 *   3. Installs and registers headless `b2b_win_bridge.exe` for user-mode SHM -> WaveRT audio bridging
 *   4. Verifies device health via Configuration Manager (`CM_Get_DevNode_Status`)
 *   5. Offers friendly interactive Install / Repair / Uninstall dialogs AND silent CLI switches
 *      (`--install`, `--repair`, `--uninstall`, `--verify`, `--stop-bridge`, `--silent`, `--inf <path>`)
 *   6. Never disables Secure Boot or bypasses Windows driver signature enforcement
 */

#ifdef _WIN32

#define _CRT_SECURE_NO_WARNINGS
#define UNICODE
#define _UNICODE
#define WIN32_LEAN_AND_MEAN

#include <windows.h>
#include <setupapi.h>
#include <newdev.h>
#include <cfgmgr32.h>
#include <shellapi.h>
#include <tlhelp32.h>
#include <wchar.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define B2B_HWID_W              L"ROOT\\B2BMasterAudio"
#define B2B_APP_TITLE_W         L"B2B Connect - B2B Master Audio Driver Setup"
#define B2B_BRIDGE_EXE_W        L"b2b_win_bridge.exe"
#define B2B_BRIDGE_STOP_EVENT_W L"Local\\B2BConnectMasterBridgeStop"
#define B2B_RUN_REG_PATH_W      L"SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Run"
#define B2B_RUN_VALUE_NAME_W    L"B2BConnectMasterBridge"

/* Standard Windows MEDIA device setup class GUID {4d36e96c-e325-11ce-bfc1-08002be10318} */
static const GUID B2B_GUID_DEVCLASS_MEDIA = {
    0x4d36e96cu, 0xe325u, 0x11ceu, {0xbfu, 0xc1u, 0x08u, 0x00u, 0x2bu, 0xe1u, 0x03u, 0x18u}
};

typedef enum B2BAction {
    ACTION_INTERACTIVE = 0,
    ACTION_INSTALL,
    ACTION_REPAIR,
    ACTION_UNINSTALL,
    ACTION_VERIFY,
    ACTION_STOP_BRIDGE
} B2BAction;

typedef struct B2BDeviceCheck {
    BOOL present;
    BOOL started;
    BOOL needs_restart;
    ULONG problem_code;
    DWORD instance_count;
} B2BDeviceCheck;

static FILE *g_log_file = NULL;
static wchar_t g_log_path[MAX_PATH] = L"";

static void open_log_file(void) {
    wchar_t local_app[MAX_PATH];
    DWORD len = GetEnvironmentVariableW(L"LOCALAPPDATA", local_app, MAX_PATH);
    if (len == 0 || len >= MAX_PATH - 48) return;

    wchar_t dir[MAX_PATH];
    _snwprintf(dir, MAX_PATH - 1, L"%ls\\B2BConnect", local_app);
    dir[MAX_PATH - 1] = L'\0';
    CreateDirectoryW(dir, NULL);

    _snwprintf(g_log_path, MAX_PATH - 1, L"%ls\\driver-setup.log", dir);
    g_log_path[MAX_PATH - 1] = L'\0';
    g_log_file = _wfopen(g_log_path, L"a, ccs=UTF-8");
}

static void log_line(const wchar_t *msg) {
    if (!g_log_file || !msg) return;
    SYSTEMTIME st;
    GetLocalTime(&st);
    fwprintf(
        g_log_file,
        L"[%04u-%02u-%02u %02u:%02u:%02u] %ls\n",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, msg
    );
    fflush(g_log_file);
}

static void show_message(BOOL silent, UINT flags, const wchar_t *text) {
    log_line(text);
    if (!silent) {
        MessageBoxW(NULL, text, B2B_APP_TITLE_W, flags);
    }
}

static BOOL is_process_elevated(void) {
    HANDLE token = NULL;
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token)) {
        return FALSE;
    }
    TOKEN_ELEVATION elev;
    DWORD cb = sizeof(elev);
    BOOL ok = GetTokenInformation(token, TokenElevation, &elev, sizeof(elev), &cb);
    CloseHandle(token);
    return (ok && elev.TokenIsElevated != 0) ? TRUE : FALSE;
}

static BOOL file_exists_w(const wchar_t *path) {
    DWORD attr = GetFileAttributesW(path);
    return (attr != INVALID_FILE_ATTRIBUTES && (attr & FILE_ATTRIBUTE_DIRECTORY) == 0) ? TRUE : FALSE;
}

static void get_exe_dir(wchar_t *out, size_t cap) {
    out[0] = L'\0';
    DWORD n = GetModuleFileNameW(NULL, out, (DWORD)cap);
    if (n == 0 || n >= cap) {
        out[0] = L'\0';
        return;
    }
    wchar_t *slash = wcsrchr(out, L'\\');
    if (slash) *slash = L'\0';
}

static BOOL is_same_path_ci(const wchar_t *a, const wchar_t *b) {
    if (!a || !b || a[0] == L'\0' || b[0] == L'\0') return FALSE;
    wchar_t fa[MAX_PATH];
    wchar_t fb[MAX_PATH];
    DWORD na = GetFullPathNameW(a, MAX_PATH, fa, NULL);
    DWORD nb = GetFullPathNameW(b, MAX_PATH, fb, NULL);
    if (na == 0 || na >= MAX_PATH || nb == 0 || nb >= MAX_PATH) {
        return (_wcsicmp(a, b) == 0) ? TRUE : FALSE;
    }
    while (na > 3 && (fa[na - 1] == L'\\' || fa[na - 1] == L'/')) {
        fa[--na] = L'\0';
    }
    while (nb > 3 && (fb[nb - 1] == L'\\' || fb[nb - 1] == L'/')) {
        fb[--nb] = L'\0';
    }
    return (_wcsicmp(fa, fb) == 0) ? TRUE : FALSE;
}

static BOOL get_program_files_driver_dir(wchar_t *out, size_t cap) {
    wchar_t pf[MAX_PATH];
    DWORD n = GetEnvironmentVariableW(L"ProgramFiles", pf, MAX_PATH);
    if (n == 0 || n >= MAX_PATH - 40) return FALSE;
    _snwprintf(out, cap - 1, L"%ls\\B2B Connect\\Driver", pf);
    out[cap - 1] = L'\0';
    return TRUE;
}

static void ensure_dir_recursive(const wchar_t *dir_path) {
    if (!dir_path || dir_path[0] == L'\0') return;
    wchar_t tmp[MAX_PATH];
    wcsncpy(tmp, dir_path, MAX_PATH - 1);
    tmp[MAX_PATH - 1] = L'\0';
    if (wcslen(tmp) <= 3) return;
    for (wchar_t *p = tmp + 3; *p; p++) {
        if (*p == L'\\' || *p == L'/') {
            wchar_t saved = *p;
            *p = L'\0';
            CreateDirectoryW(tmp, NULL);
            *p = saved;
        }
    }
    CreateDirectoryW(tmp, NULL);
}

static BOOL is_safe_cli_path(const wchar_t *path) {
    if (!path || path[0] == L'\0') return FALSE;
    size_t len = wcslen(path);
    if (len >= MAX_PATH) return FALSE;
    if (path[len - 1] == L'\\') return FALSE;
    for (size_t i = 0; i < len; i++) {
        if (path[i] == L'"' || path[i] == L'\r' || path[i] == L'\n') {
            return FALSE;
        }
    }
    return TRUE;
}

static BOOL find_driver_inf(const wchar_t *explicit_inf, wchar_t *out_inf, size_t cap) {
    if (explicit_inf && explicit_inf[0] != L'\0') {
        DWORD full_n = GetFullPathNameW(explicit_inf, (DWORD)cap, out_inf, NULL);
        if (full_n > 0 && full_n < cap && file_exists_w(out_inf)) {
            return TRUE;
        }
        return FALSE;
    }

    wchar_t exe_dir[MAX_PATH];
    get_exe_dir(exe_dir, MAX_PATH);
    if (exe_dir[0] == L'\0') return FALSE;

    const wchar_t *rel_candidates[] = {
        L"%ls\\B2BMaster.inf",
        L"%ls\\driver\\B2BMaster.inf",
        L"%ls\\..\\driver\\x64\\Release\\B2BMaster.inf",
        L"%ls\\..\\driver\\ARM64\\Release\\B2BMaster.inf",
        L"%ls\\..\\driver\\B2BMaster.inf"
    };
    for (size_t i = 0; i < sizeof(rel_candidates) / sizeof(rel_candidates[0]); i++) {
        wchar_t cand[MAX_PATH];
        _snwprintf(cand, MAX_PATH - 1, rel_candidates[i], exe_dir);
        cand[MAX_PATH - 1] = L'\0';
        DWORD full_n = GetFullPathNameW(cand, (DWORD)cap, out_inf, NULL);
        if (full_n > 0 && full_n < cap && file_exists_w(out_inf)) {
            return TRUE;
        }
    }
    return FALSE;
}

static BOOL verify_sys_next_to_inf(const wchar_t *inf_path, wchar_t *out_sys, size_t cap) {
    wcsncpy(out_sys, inf_path, cap - 1);
    out_sys[cap - 1] = L'\0';
    wchar_t *slash = wcsrchr(out_sys, L'\\');
    if (!slash) return FALSE;
    *(slash + 1) = L'\0';
    size_t used = wcslen(out_sys);
    if (used + 16 >= cap) return FALSE;
    wcscat(out_sys, L"B2BMaster.sys");
    return file_exists_w(out_sys);
}

static BOOL find_bridge_exe(wchar_t *out_bridge, size_t cap) {
    wchar_t exe_dir[MAX_PATH];
    get_exe_dir(exe_dir, MAX_PATH);
    if (exe_dir[0] == L'\0') return FALSE;

    const wchar_t *rel_candidates[] = {
        L"%ls\\b2b_win_bridge.exe",
        L"%ls\\driver\\b2b_win_bridge.exe",
        L"%ls\\..\\b2b_win_bridge.exe",
        L"%ls\\..\\bridge\\b2b_win_bridge.exe"
    };
    for (size_t i = 0; i < sizeof(rel_candidates) / sizeof(rel_candidates[0]); i++) {
        wchar_t cand[MAX_PATH];
        _snwprintf(cand, MAX_PATH - 1, rel_candidates[i], exe_dir);
        cand[MAX_PATH - 1] = L'\0';
        DWORD full_n = GetFullPathNameW(cand, (DWORD)cap, out_bridge, NULL);
        if (full_n > 0 && full_n < cap && file_exists_w(out_bridge)) {
            return TRUE;
        }
    }
    return FALSE;
}

static BOOL is_running_inside_installed_app_dir(const wchar_t *exe_dir) {
    if (!exe_dir || exe_dir[0] == L'\0') return FALSE;
    wchar_t parent_app[MAX_PATH];
    _snwprintf(parent_app, MAX_PATH - 1, L"%ls\\..\\B2B Connect.exe", exe_dir);
    parent_app[MAX_PATH - 1] = L'\0';
    if (file_exists_w(parent_app)) return TRUE;

    wchar_t parent_app_alt[MAX_PATH];
    _snwprintf(parent_app_alt, MAX_PATH - 1, L"%ls\\..\\b2b-connect-desktop.exe", exe_dir);
    parent_app_alt[MAX_PATH - 1] = L'\0';
    if (file_exists_w(parent_app_alt)) return TRUE;

    wchar_t pf_dir[MAX_PATH];
    if (get_program_files_driver_dir(pf_dir, MAX_PATH) && is_same_path_ci(exe_dir, pf_dir)) {
        return TRUE;
    }
    return FALSE;
}

static BOOL multi_sz_contains_ci(const wchar_t *multi_sz, size_t char_count, const wchar_t *needle) {
    if (!multi_sz || !needle || char_count == 0) return FALSE;
    const wchar_t *p = multi_sz;
    const wchar_t *end = multi_sz + char_count;
    while (p < end && *p != L'\0') {
        size_t rem = (size_t)(end - p);
        size_t seg = wcsnlen(p, rem);
        if (_wcsicmp(p, needle) == 0) {
            return TRUE;
        }
        if (seg >= rem) break;
        p += seg + 1;
    }
    return FALSE;
}

static BOOL is_b2b_devnode(HDEVINFO dev_info, PSP_DEVINFO_DATA dev_data) {
    wchar_t hwids[1024];
    memset(hwids, 0, sizeof(hwids));
    DWORD req_bytes = 0;
    DWORD reg_type = 0;
    if (!SetupDiGetDeviceRegistryPropertyW(
            dev_info,
            dev_data,
            SPDRP_HARDWAREID,
            &reg_type,
            (PBYTE)hwids,
            (DWORD)(sizeof(hwids) - 2 * sizeof(wchar_t)),
            &req_bytes
        )) {
        return FALSE;
    }
    size_t count = (size_t)(req_bytes / sizeof(wchar_t));
    if (count > 1022) count = 1022;
    hwids[count] = L'\0';
    hwids[count + 1] = L'\0';
    return multi_sz_contains_ci(hwids, count, B2B_HWID_W);
}

static B2BDeviceCheck inspect_b2b_device_ex(DWORD flags) {
    B2BDeviceCheck chk;
    memset(&chk, 0, sizeof(chk));

    HDEVINFO dev_info = SetupDiGetClassDevsW(
        &B2B_GUID_DEVCLASS_MEDIA,
        NULL,
        NULL,
        flags
    );
    if (dev_info == INVALID_HANDLE_VALUE) {
        return chk;
    }

    SP_DEVINFO_DATA dev_data;
    memset(&dev_data, 0, sizeof(dev_data));
    dev_data.cbSize = sizeof(dev_data);

    for (DWORD idx = 0; SetupDiEnumDeviceInfo(dev_info, idx, &dev_data); idx++) {
        if (!is_b2b_devnode(dev_info, &dev_data)) continue;
        chk.present = TRUE;
        chk.instance_count++;

        ULONG status = 0;
        ULONG problem = 0;
        if (CM_Get_DevNode_Status(&status, &problem, dev_data.DevInst, 0) == CR_SUCCESS) {
            if (!chk.started) {
                chk.problem_code = problem;
            }
            if ((status & DN_NEED_RESTART) != 0) {
                chk.needs_restart = TRUE;
            }
            if ((status & DN_STARTED) != 0 && problem == 0) {
                chk.started = TRUE;
                chk.problem_code = 0;
            }
        }
    }

    SetupDiDestroyDeviceInfoList(dev_info);
    return chk;
}

static B2BDeviceCheck inspect_b2b_device(void) {
    return inspect_b2b_device_ex(DIGCF_PRESENT);
}

static void stop_bridge_processes(void) {
    /* Request clean shutdown first so b2b_win_bridge.exe clears consumer_active = 0 */
    HANDLE stop_ev = OpenEventW(EVENT_MODIFY_STATE, FALSE, B2B_BRIDGE_STOP_EVENT_W);
    if (stop_ev) {
        SetEvent(stop_ev);
        CloseHandle(stop_ev);
    }

    HANDLE snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    if (snap == INVALID_HANDLE_VALUE) return;

    PROCESSENTRY32W pe;
    memset(&pe, 0, sizeof(pe));
    pe.dwSize = sizeof(pe);

    if (Process32FirstW(snap, &pe)) {
        do {
            if (_wcsicmp(pe.szExeFile, B2B_BRIDGE_EXE_W) == 0) {
                HANDLE proc = OpenProcess(PROCESS_TERMINATE | SYNCHRONIZE, FALSE, pe.th32ProcessID);
                if (proc) {
                    /* Give the bridge 1 s to exit cleanly via stop event before hard kill */
                    if (WaitForSingleObject(proc, 1000) == WAIT_TIMEOUT) {
                        TerminateProcess(proc, 0);
                        WaitForSingleObject(proc, 3000);
                    }
                    CloseHandle(proc);
                }
            }
        } while (Process32NextW(snap, &pe));
    }
    CloseHandle(snap);
}

static BOOL install_bridge_component(void) {
    wchar_t src_bridge[MAX_PATH];
    if (!find_bridge_exe(src_bridge, MAX_PATH)) {
        log_line(L"ERROR: b2b_win_bridge.exe was not found next to B2BMaster-Driver-Setup.exe.");
        return FALSE;
    }

    stop_bridge_processes();

    wchar_t exe_dir[MAX_PATH];
    get_exe_dir(exe_dir, MAX_PATH);

    wchar_t target_bridge[MAX_PATH];
    if (is_running_inside_installed_app_dir(exe_dir)) {
        /* Keep bridge in-place inside the installed app folder (supports custom $INSTDIR) */
        wcsncpy(target_bridge, src_bridge, MAX_PATH - 1);
        target_bridge[MAX_PATH - 1] = L'\0';
    } else {
        wchar_t dst_dir[MAX_PATH];
        if (!get_program_files_driver_dir(dst_dir, MAX_PATH)) {
            log_line(L"ERROR: Could not resolve Program Files directory for b2b_win_bridge.exe.");
            return FALSE;
        }
        ensure_dir_recursive(dst_dir);
        _snwprintf(target_bridge, MAX_PATH - 1, L"%ls\\%ls", dst_dir, B2B_BRIDGE_EXE_W);
        target_bridge[MAX_PATH - 1] = L'\0';

        if (!is_same_path_ci(src_bridge, target_bridge)) {
            if (!CopyFileW(src_bridge, target_bridge, FALSE)) {
                log_line(L"ERROR: Failed to copy b2b_win_bridge.exe into Program Files.");
                return FALSE;
            }
        }
    }

    /* Register HKLM Run key so headless b2b_win_bridge.exe starts under each DJ's user token */
    HKEY hkey = NULL;
    LSTATUS st = RegOpenKeyExW(HKEY_LOCAL_MACHINE, B2B_RUN_REG_PATH_W, 0, KEY_SET_VALUE, &hkey);
    if (st != ERROR_SUCCESS) {
        log_line(L"ERROR: Failed to open HKLM Run registry key for b2b_win_bridge.exe.");
        return FALSE;
    }
    wchar_t cmd_val[MAX_PATH + 8];
    _snwprintf(cmd_val, MAX_PATH + 7, L"\"%ls\"", target_bridge);
    cmd_val[MAX_PATH + 7] = L'\0';
    st = RegSetValueExW(
        hkey,
        B2B_RUN_VALUE_NAME_W,
        0,
        REG_SZ,
        (const BYTE *)cmd_val,
        (DWORD)((wcslen(cmd_val) + 1) * sizeof(wchar_t))
    );
    RegCloseKey(hkey);
    if (st != ERROR_SUCCESS) {
        log_line(L"ERROR: Failed to register b2b_win_bridge.exe in HKLM Run key.");
        return FALSE;
    }

    log_line(L"Installed and registered b2b_win_bridge.exe.");
    return TRUE;
}

static void uninstall_bridge_component(void) {
    stop_bridge_processes();

    HKEY hkey = NULL;
    if (RegOpenKeyExW(HKEY_LOCAL_MACHINE, B2B_RUN_REG_PATH_W, 0, KEY_SET_VALUE, &hkey) == ERROR_SUCCESS) {
        RegDeleteValueW(hkey, B2B_RUN_VALUE_NAME_W);
        RegCloseKey(hkey);
    }

    /* Never delete the desktop app's own bundled b2b_win_bridge.exe during in-app Uninstall,
     * otherwise a subsequent in-app Reinstall would lose the bridge binary. Full app uninstall
     * via NSIS removes $INSTDIR\driver\* cleanly on its own. */
    wchar_t exe_dir[MAX_PATH];
    get_exe_dir(exe_dir, MAX_PATH);
    wchar_t dst_dir[MAX_PATH];
    if (get_program_files_driver_dir(dst_dir, MAX_PATH) &&
        !is_same_path_ci(exe_dir, dst_dir) &&
        !is_running_inside_installed_app_dir(exe_dir)) {
        wchar_t dst_bridge[MAX_PATH];
        _snwprintf(dst_bridge, MAX_PATH - 1, L"%ls\\%ls", dst_dir, B2B_BRIDGE_EXE_W);
        dst_bridge[MAX_PATH - 1] = L'\0';
        DeleteFileW(dst_bridge);
    }
    log_line(L"Removed b2b_win_bridge.exe startup registration.");
}

static BOOL ascii_contains_ci(const char *buf, size_t len, const char *needle) {
    size_t nlen = strlen(needle);
    if (nlen == 0 || len < nlen) return FALSE;
    for (size_t i = 0; i <= len - nlen; i++) {
        size_t j = 0;
        while (j < nlen) {
            char a = buf[i + j];
            char b = needle[j];
            if (a >= 'A' && a <= 'Z') a = (char)(a - 'A' + 'a');
            if (b >= 'A' && b <= 'Z') b = (char)(b - 'A' + 'a');
            if (a != b) break;
            j++;
        }
        if (j == nlen) return TRUE;
    }
    return FALSE;
}

static BOOL inf_file_matches_b2b(const wchar_t *inf_full_path) {
    HANDLE hf = CreateFileW(inf_full_path, GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING, 0, NULL);
    if (hf == INVALID_HANDLE_VALUE) return FALSE;

    LARGE_INTEGER sz;
    if (!GetFileSizeEx(hf, &sz) || sz.QuadPart <= 0 || sz.QuadPart > 512 * 1024) {
        CloseHandle(hf);
        return FALSE;
    }

    size_t len = (size_t)sz.QuadPart;
    char *buf = (char *)malloc(len + 2);
    if (!buf) {
        CloseHandle(hf);
        return FALSE;
    }

    DWORD bytes_read = 0;
    BOOL ok = ReadFile(hf, buf, (DWORD)len, &bytes_read, NULL);
    CloseHandle(hf);
    if (!ok || bytes_read == 0) {
        free(buf);
        return FALSE;
    }
    buf[bytes_read] = '\0';
    buf[bytes_read + 1] = '\0';

    BOOL matched = FALSE;
    /* Handle UTF-16LE INF files (BOM 0xFF 0xFE) as well as standard ANSI/UTF-8 INF files */
    if (bytes_read >= 2 && (unsigned char)buf[0] == 0xFF && (unsigned char)buf[1] == 0xFE) {
        const wchar_t *wbuf = (const wchar_t *)(buf + 2);
        size_t wlen = (bytes_read - 2) / sizeof(wchar_t);
        size_t nlen = wcslen(B2B_HWID_W);
        if (wlen >= nlen) {
            for (size_t i = 0; i <= wlen - nlen; i++) {
                if (_wcsnicmp(wbuf + i, B2B_HWID_W, nlen) == 0) {
                    matched = TRUE;
                    break;
                }
            }
        }
    } else {
        matched = ascii_contains_ci(buf, bytes_read, "ROOT\\B2BMasterAudio");
    }

    free(buf);
    return matched;
}

static BOOL uninstall_oem_inf_packages(void) {
    wchar_t win_dir[MAX_PATH];
    UINT n = GetWindowsDirectoryW(win_dir, MAX_PATH);
    if (n == 0 || n >= MAX_PATH - 24) return FALSE;

    wchar_t pattern[MAX_PATH];
    _snwprintf(pattern, MAX_PATH - 1, L"%ls\\INF\\oem*.inf", win_dir);
    pattern[MAX_PATH - 1] = L'\0';

    WIN32_FIND_DATAW fd;
    HANDLE hfind = FindFirstFileW(pattern, &fd);
    if (hfind == INVALID_HANDLE_VALUE) return TRUE;

    BOOL all_ok = TRUE;
    do {
        wchar_t full_path[MAX_PATH];
        _snwprintf(full_path, MAX_PATH - 1, L"%ls\\INF\\%ls", win_dir, fd.cFileName);
        full_path[MAX_PATH - 1] = L'\0';
        if (inf_file_matches_b2b(full_path)) {
            wchar_t log_buf[MAX_PATH + 96];
            if (SetupUninstallOEMInfW(fd.cFileName, SUOI_FORCEDELETE, NULL)) {
                _snwprintf(log_buf, MAX_PATH + 95, L"Removed OEM driver package %ls from DriverStore.", fd.cFileName);
            } else {
                DWORD err = GetLastError();
                all_ok = FALSE;
                _snwprintf(
                    log_buf,
                    MAX_PATH + 95,
                    L"WARNING: SetupUninstallOEMInfW(%ls) failed (0x%08lX).",
                    fd.cFileName,
                    (unsigned long)err
                );
            }
            log_buf[MAX_PATH + 95] = L'\0';
            log_line(log_buf);
        }
    } while (FindNextFileW(hfind, &fd));

    FindClose(hfind);
    return all_ok;
}

static BOOL remove_single_devnode(HDEVINFO dev_info, PSP_DEVINFO_DATA dev_data, BOOL *out_reboot) {
    SP_REMOVEDEVICE_PARAMS rmd;
    memset(&rmd, 0, sizeof(rmd));
    rmd.ClassInstallHeader.cbSize = sizeof(SP_CLASSINSTALL_HEADER);
    rmd.ClassInstallHeader.InstallFunction = DIF_REMOVE;
    rmd.Scope = DI_REMOVEDEVICE_GLOBAL;
    rmd.HwProfile = 0;

    if (!SetupDiSetClassInstallParamsW(
            dev_info,
            dev_data,
            &rmd.ClassInstallHeader,
            (DWORD)sizeof(rmd)
        )) {
        return FALSE;
    }

    if (!SetupDiCallClassInstaller(DIF_REMOVE, dev_info, dev_data)) {
        return FALSE;
    }

    if (out_reboot) {
        SP_DEVINSTALL_PARAMS_W params;
        memset(&params, 0, sizeof(params));
        params.cbSize = sizeof(params);
        if (SetupDiGetDeviceInstallParamsW(dev_info, dev_data, &params)) {
            if ((params.Flags & (DI_NEEDREBOOT | DI_NEEDRESTART)) != 0) {
                *out_reboot = TRUE;
            }
        }
    }
    return TRUE;
}

static BOOL remove_all_b2b_devnodes(BOOL *out_reboot) {
    if (out_reboot) *out_reboot = FALSE;

    HDEVINFO dev_info = SetupDiGetClassDevsW(
        &B2B_GUID_DEVCLASS_MEDIA,
        NULL,
        NULL,
        0 /* include non-present phantom instances too */
    );
    if (dev_info == INVALID_HANDLE_VALUE) {
        return FALSE;
    }

    SP_DEVINFO_DATA dev_data;
    memset(&dev_data, 0, sizeof(dev_data));
    dev_data.cbSize = sizeof(dev_data);

    BOOL ok = TRUE;
    for (DWORD idx = 0; SetupDiEnumDeviceInfo(dev_info, idx, &dev_data); idx++) {
        if (!is_b2b_devnode(dev_info, &dev_data)) continue;
        if (!remove_single_devnode(dev_info, &dev_data, out_reboot)) {
            ok = FALSE;
        }
    }

    SetupDiDestroyDeviceInfoList(dev_info);
    return ok;
}

static void format_driver_error_w(DWORD err, wchar_t *buf, size_t cap) {
    const wchar_t *log_hint = g_log_path[0] ? g_log_path : L"%LOCALAPPDATA%\\B2BConnect\\driver-setup.log";
    switch (err) {
        case 0xE000022Fu: /* ERROR_NO_CATALOG_FOR_OEM_INF */
        case 0xE0000232u: /* ERROR_INVALID_CATALOG_DATA */
        case 0xE0000243u: /* ERROR_AUTHENTICODE_TRUST_NOT_ESTABLISHED */
        case 0xE0000244u: /* ERROR_SIGNATURE_OSATTRIBUTE_MISMATCH */
        case 0x800B0100u: /* TRUST_E_NOSIGNATURE */
        case 0x800B0109u: /* CERT_E_UNTRUSTEDROOT */
            _snwprintf(
                buf,
                cap - 1,
                L"Windows blocked the driver because it is not counter-signed by Microsoft "
                L"(Windows error 0x%08lX).\n\n"
                L"B2B Connect never disables Secure Boot. For public Windows 10/11 PCs, "
                L"B2BMaster.sys must be signed via Microsoft Partner Center Attestation Signing.",
                (unsigned long)err
            );
            break;
        case ERROR_ACCESS_DENIED:
            _snwprintf(
                buf,
                cap - 1,
                L"Administrator permission was denied (error 0x%08lX). "
                L"Please approve the Windows UAC administrator prompt and try again.",
                (unsigned long)err
            );
            break;
        default:
            _snwprintf(
                buf,
                cap - 1,
                L"Windows returned error code 0x%08lX while installing 'B2B Master'.\n\n"
                L"Check log file for details:\n%ls",
                (unsigned long)err,
                log_hint
            );
            break;
    }
    buf[cap - 1] = L'\0';
}

static int do_install_or_repair(BOOL is_repair, BOOL silent, const wchar_t *explicit_inf) {
    wchar_t inf_path[MAX_PATH];
    if (!find_driver_inf(explicit_inf, inf_path, MAX_PATH)) {
        show_message(
            silent,
            MB_OK | MB_ICONERROR,
            L"Could not locate B2BMaster.inf next to B2BMaster-Driver-Setup.exe.\n\n"
            L"Keep B2BMaster.inf, B2BMaster.sys, and B2BMaster.cat in the same folder "
            L"(or inside the 'driver' subfolder) and try again."
        );
        return 2;
    }

    wchar_t sys_path[MAX_PATH];
    if (!verify_sys_next_to_inf(inf_path, sys_path, MAX_PATH)) {
        show_message(
            silent,
            MB_OK | MB_ICONWARNING,
            L"The compiled & Microsoft-signed B2BMaster.sys driver binary is not present "
            L"next to B2BMaster.inf.\n\n"
            L"To install 'B2B Master' on Windows 10/11 with Secure Boot enabled, build "
            L"B2BMaster.sys with the Windows Driver Kit (WDK), counter-sign it via "
            L"Microsoft Partner Center Attestation Signing, and place B2BMaster.sys + "
            L"B2BMaster.cat alongside B2BMaster.inf."
        );
        return 3;
    }

    /* Always stop any running bridge before updating/installing so \\.\B2BMasterAudio isn't locked */
    stop_bridge_processes();

    if (is_repair) {
        log_line(L"Repair mode: removing existing B2B Master devnodes before clean reinstall.");
        BOOL dummy_reboot = FALSE;
        remove_all_b2b_devnodes(&dummy_reboot);
        uninstall_oem_inf_packages();
    } else {
        /* Remove stale phantom/non-present or duplicate devnodes so Windows never creates "2- B2B Master" */
        B2BDeviceCheck present_chk = inspect_b2b_device_ex(DIGCF_PRESENT);
        B2BDeviceCheck all_chk = inspect_b2b_device_ex(0);
        if ((all_chk.present && !present_chk.present) || all_chk.instance_count > 1) {
            log_line(L"Cleaning stale or duplicate ROOT\\B2BMasterAudio devnodes before install.");
            BOOL dummy_reboot = FALSE;
            remove_all_b2b_devnodes(&dummy_reboot);
        }
    }

    GUID class_guid;
    wchar_t class_name[MAX_CLASS_NAME_LEN];
    if (!SetupDiGetINFClassW(inf_path, &class_guid, class_name, MAX_CLASS_NAME_LEN, NULL)) {
        DWORD err = GetLastError();
        wchar_t msg[640];
        format_driver_error_w(err, msg, 640);
        show_message(silent, MB_OK | MB_ICONERROR, msg);
        return 4;
    }

    B2BDeviceCheck existing = inspect_b2b_device_ex(0);
    HDEVINFO created_set = INVALID_HANDLE_VALUE;
    SP_DEVINFO_DATA created_dev;
    memset(&created_dev, 0, sizeof(created_dev));
    created_dev.cbSize = sizeof(created_dev);
    BOOL created_new_devnode = FALSE;

    if (!existing.present) {
        created_set = SetupDiCreateDeviceInfoList(&class_guid, NULL);
        if (created_set == INVALID_HANDLE_VALUE) {
            DWORD err = GetLastError();
            wchar_t msg[640];
            format_driver_error_w(err, msg, 640);
            show_message(silent, MB_OK | MB_ICONERROR, msg);
            return 5;
        }

        if (!SetupDiCreateDeviceInfoW(
                created_set,
                class_name,
                &class_guid,
                L"B2B Master Virtual Audio Device",
                NULL,
                DICD_GENERATE_ID,
                &created_dev
            )) {
            DWORD err = GetLastError();
            SetupDiDestroyDeviceInfoList(created_set);
            wchar_t msg[640];
            format_driver_error_w(err, msg, 640);
            show_message(silent, MB_OK | MB_ICONERROR, msg);
            return 6;
        }

        /* Double-NUL-terminated REG_MULTI_SZ hardware ID list */
        wchar_t hw_multi[64];
        memset(hw_multi, 0, sizeof(hw_multi));
        wcsncpy(hw_multi, B2B_HWID_W, 60);
        DWORD hw_bytes = (DWORD)((wcslen(B2B_HWID_W) + 2) * sizeof(wchar_t));

        if (!SetupDiSetDeviceRegistryPropertyW(
                created_set,
                &created_dev,
                SPDRP_HARDWAREID,
                (const BYTE *)hw_multi,
                hw_bytes
            ) ||
            !SetupDiCallClassInstaller(DIF_REGISTERDEVICE, created_set, &created_dev)) {
            DWORD err = GetLastError();
            SetupDiDestroyDeviceInfoList(created_set);
            wchar_t msg[640];
            format_driver_error_w(err, msg, 640);
            show_message(silent, MB_OK | MB_ICONERROR, msg);
            return 7;
        }
        created_new_devnode = TRUE;
    }

    BOOL reboot_required = FALSE;
    if (!UpdateDriverForPlugAndPlayDevicesW(
            NULL,
            B2B_HWID_W,
            inf_path,
            INSTALLFLAG_FORCE,
            &reboot_required
        )) {
        DWORD err = GetLastError();
        if (created_new_devnode && created_set != INVALID_HANDLE_VALUE) {
            /* Clean rollback so Device Manager never keeps an orphaned yellow-bang device */
            remove_single_devnode(created_set, &created_dev, NULL);
        }
        if (created_set != INVALID_HANDLE_VALUE) {
            SetupDiDestroyDeviceInfoList(created_set);
        }
        wchar_t msg[640];
        format_driver_error_w(err, msg, 640);
        show_message(silent, MB_OK | MB_ICONERROR, msg);
        return 8;
    }

    if (created_set != INVALID_HANDLE_VALUE) {
        SetupDiDestroyDeviceInfoList(created_set);
    }

    if (!install_bridge_component()) {
        show_message(
            silent,
            MB_OK | MB_ICONWARNING,
            L"The 'B2B Master' audio driver was registered, but the companion audio bridge "
            L"(b2b_win_bridge.exe) could not be installed or registered.\n\n"
            L"Keep b2b_win_bridge.exe alongside B2BMaster-Driver-Setup.exe and run Repair "
            L"so OBS Studio receives live audio."
        );
        return 11;
    }

    B2BDeviceCheck post = inspect_b2b_device();
    if (reboot_required || post.needs_restart) {
        show_message(
            silent,
            MB_OK | MB_ICONINFORMATION,
            L"'B2B Master' virtual audio device was installed, and Windows requested a "
            L"restart to finish activating the audio driver.\n\n"
            L"Please restart your computer, then open OBS Studio and select 'B2B Master' "
            L"as an Audio Input Capture device."
        );
        return 0;
    }

    if (post.present && post.started) {
        show_message(
            silent,
            MB_OK | MB_ICONINFORMATION,
            L"SUCCESS! 'B2B Master' virtual audio device is installed, active, and ready.\n\n"
            L"Next step in OBS Studio:\n"
            L"  1. Add -> Audio Input Capture\n"
            L"  2. Select 'B2B Master' (48 kHz Stereo)\n\n"
            L"No restart is required."
        );
        return 0;
    }

    wchar_t warn_buf[512];
    _snwprintf(
        warn_buf,
        511,
        L"'B2B Master' was registered, but Windows has not started the device yet "
        L"(status code: %lu).\n\n"
        L"Try restarting Windows once, or re-run this installer and choose Repair.",
        (unsigned long)post.problem_code
    );
    warn_buf[511] = L'\0';
    show_message(silent, MB_OK | MB_ICONWARNING, warn_buf);
    return 9;
}

static int do_uninstall(BOOL silent) {
    uninstall_bridge_component();
    BOOL reboot_required = FALSE;
    BOOL dev_ok = remove_all_b2b_devnodes(&reboot_required);
    BOOL oem_ok = uninstall_oem_inf_packages();

    if (!dev_ok || !oem_ok) {
        wchar_t msg[640];
        const wchar_t *log_hint = g_log_path[0] ? g_log_path : L"%LOCALAPPDATA%\\B2BConnect\\driver-setup.log";
        _snwprintf(
            msg,
            639,
            L"'B2B Master' uninstall finished with warnings (some device or DriverStore "
            L"entries could not be removed while in use).\n\n"
            L"Close OBS Studio and audio apps, restart Windows if needed, or inspect:\n%ls",
            log_hint
        );
        msg[639] = L'\0';
        show_message(silent, MB_OK | MB_ICONWARNING, msg);
        return 12;
    }

    if (reboot_required) {
        show_message(
            silent,
            MB_OK | MB_ICONINFORMATION,
            L"'B2B Master' virtual audio device has been uninstalled.\n\n"
            L"Windows requested a restart to complete cleanup."
        );
    } else {
        show_message(
            silent,
            MB_OK | MB_ICONINFORMATION,
            L"'B2B Master' virtual audio device and its audio bridge have been cleanly removed."
        );
    }
    return 0;
}

static int do_verify(BOOL silent) {
    B2BDeviceCheck chk = inspect_b2b_device();
    if (chk.present && chk.started) {
        show_message(
            silent,
            MB_OK | MB_ICONINFORMATION,
            L"'B2B Master' virtual audio device is installed, healthy, and ready for OBS Studio."
        );
        return 0;
    }
    if (chk.present) {
        wchar_t msg[384];
        _snwprintf(
            msg,
            383,
            L"'B2B Master' is installed but not active yet (Windows problem code %lu). "
            L"Restart Windows or run Repair.",
            (unsigned long)chk.problem_code
        );
        msg[383] = L'\0';
        show_message(silent, MB_OK | MB_ICONWARNING, msg);
        return 1;
    }
    show_message(
        silent,
        MB_OK | MB_ICONINFORMATION,
        L"'B2B Master' virtual audio device is not currently installed."
    );
    return 1;
}

int WINAPI wWinMain(HINSTANCE hInst, HINSTANCE hPrev, PWSTR cmdLine, int showCmd) {
    (void)hInst;
    (void)hPrev;
    (void)cmdLine;
    (void)showCmd;

    open_log_file();

    int argc = 0;
    LPWSTR *argv = CommandLineToArgvW(GetCommandLineW(), &argc);
    B2BAction action = ACTION_INTERACTIVE;
    BOOL silent = FALSE;
    wchar_t explicit_inf[MAX_PATH];
    explicit_inf[0] = L'\0';

    if (argv) {
        for (int i = 1; i < argc; i++) {
            if (_wcsicmp(argv[i], L"--install") == 0) {
                action = ACTION_INSTALL;
            } else if (_wcsicmp(argv[i], L"--repair") == 0) {
                action = ACTION_REPAIR;
            } else if (_wcsicmp(argv[i], L"--uninstall") == 0) {
                action = ACTION_UNINSTALL;
            } else if (_wcsicmp(argv[i], L"--verify") == 0) {
                action = ACTION_VERIFY;
            } else if (_wcsicmp(argv[i], L"--stop-bridge") == 0) {
                action = ACTION_STOP_BRIDGE;
            } else if (_wcsicmp(argv[i], L"--silent") == 0) {
                silent = TRUE;
            } else if (_wcsicmp(argv[i], L"--inf") == 0 && i + 1 < argc) {
                const wchar_t *cand_inf = argv[++i];
                if (is_safe_cli_path(cand_inf)) {
                    wcsncpy(explicit_inf, cand_inf, MAX_PATH - 1);
                    explicit_inf[MAX_PATH - 1] = L'\0';
                } else {
                    LocalFree(argv);
                    show_message(
                        silent,
                        MB_OK | MB_ICONERROR,
                        L"Invalid --inf path provided to B2BMaster-Driver-Setup.exe."
                    );
                    if (g_log_file) fclose(g_log_file);
                    return 2;
                }
            }
        }
        LocalFree(argv);
    }

    int rc = 0;
    if (action == ACTION_VERIFY) {
        rc = do_verify(silent);
        if (g_log_file) fclose(g_log_file);
        return rc;
    }
    if (action == ACTION_STOP_BRIDGE) {
        stop_bridge_processes();
        if (g_log_file) fclose(g_log_file);
        return 0;
    }

    /* Require Administrator rights for install / repair / uninstall */
    if (!is_process_elevated()) {
        if (silent) {
            log_line(L"ERROR: Administrator privileges required in --silent mode.");
            if (g_log_file) fclose(g_log_file);
            return 10;
        }
        /* Re-launch self with Windows UAC elevation prompt and propagate child exit code */
        wchar_t self_path[MAX_PATH];
        DWORD self_n = GetModuleFileNameW(NULL, self_path, MAX_PATH);
        if (self_n > 0 && self_n < MAX_PATH) {
            wchar_t relaunch_args[MAX_PATH + 64];
            relaunch_args[0] = L'\0';
            const wchar_t *verb_flag = L"";
            if (action == ACTION_INSTALL) verb_flag = L"--install";
            else if (action == ACTION_REPAIR) verb_flag = L"--repair";
            else if (action == ACTION_UNINSTALL) verb_flag = L"--uninstall";
            if (explicit_inf[0] != L'\0') {
                _snwprintf(
                    relaunch_args,
                    MAX_PATH + 63,
                    L"%ls --inf \"%ls\"",
                    verb_flag,
                    explicit_inf
                );
            } else {
                _snwprintf(relaunch_args, MAX_PATH + 63, L"%ls", verb_flag);
            }
            relaunch_args[MAX_PATH + 63] = L'\0';

            SHELLEXECUTEINFOW sei;
            memset(&sei, 0, sizeof(sei));
            sei.cbSize = sizeof(sei);
            sei.fMask = SEE_MASK_NOCLOSEPROCESS;
            sei.lpVerb = L"runas";
            sei.lpFile = self_path;
            sei.lpParameters = relaunch_args[0] ? relaunch_args : NULL;
            sei.nShow = SW_SHOWNORMAL;

            if (ShellExecuteExW(&sei)) {
                DWORD child_rc = 0;
                if (sei.hProcess) {
                    WaitForSingleObject(sei.hProcess, INFINITE);
                    GetExitCodeProcess(sei.hProcess, &child_rc);
                    CloseHandle(sei.hProcess);
                }
                if (g_log_file) fclose(g_log_file);
                return (int)child_rc;
            }
        }
        show_message(
            FALSE,
            MB_OK | MB_ICONERROR,
            L"Administrator permission is required to install or remove the 'B2B Master' audio device."
        );
        if (g_log_file) fclose(g_log_file);
        return 10;
    }

    if (action == ACTION_INTERACTIVE) {
        B2BDeviceCheck chk = inspect_b2b_device();
        if (chk.present) {
            wchar_t prompt[512];
            _snwprintf(
                prompt,
                511,
                L"'B2B Master' virtual audio device is already installed (%ls).\n\n"
                L"  - Click YES to Repair / Reinstall 'B2B Master'\n"
                L"  - Click NO to Uninstall 'B2B Master'\n"
                L"  - Click CANCEL to exit without making changes",
                chk.started ? L"Active & Ready for OBS" : L"Needs Repair / Restart"
            );
            prompt[511] = L'\0';
            int choice = MessageBoxW(NULL, prompt, B2B_APP_TITLE_W, MB_YESNOCANCEL | MB_ICONQUESTION);
            if (choice == IDYES) {
                action = ACTION_REPAIR;
            } else if (choice == IDNO) {
                action = ACTION_UNINSTALL;
            } else {
                if (g_log_file) fclose(g_log_file);
                return 0;
            }
        } else {
            int choice = MessageBoxW(
                NULL,
                L"This will install the 'B2B Master' 48 kHz Stereo virtual audio device "
                L"and its lightweight audio bridge so OBS Studio and recording apps can "
                L"capture your combined B2B Connect Master Mix directly.\n\n"
                L"B2B Connect never modifies Windows Secure Boot or driver-signing security.\n\n"
                L"Click OK to install 'B2B Master'.",
                B2B_APP_TITLE_W,
                MB_OKCANCEL | MB_ICONINFORMATION
            );
            if (choice != IDOK) {
                if (g_log_file) fclose(g_log_file);
                return 0;
            }
            action = ACTION_INSTALL;
        }
    }

    if (action == ACTION_INSTALL) {
        rc = do_install_or_repair(FALSE, silent, explicit_inf);
    } else if (action == ACTION_REPAIR) {
        rc = do_install_or_repair(TRUE, silent, explicit_inf);
    } else if (action == ACTION_UNINSTALL) {
        rc = do_uninstall(silent);
    }

    if (g_log_file) fclose(g_log_file);
    return rc;
}

#endif /* _WIN32 */
