/* SPDX-License-Identifier: GPL-3.0-or-later */
/* User-Mode Virtual Audio Bridge for Windows (`b2b_win_bridge.exe`)
 *
 * Reads pre-mixed 48 kHz stereo float32 frames from B2B Connect's shared-memory ring
 * (`drivers/shared/b2b_shm_ring.h`) and feeds them to `\\.\B2BMasterAudio` via
 * `IOCTL_B2B_WRITE_AUDIO_FRAMES`. Automatically recovers across app restart, sleep/wake,
 * and stale producer heartbeats using unified `%LOCALAPPDATA%\B2BConnect\b2b_connect_master_v1.shm`.
 *
 * Compiled with `/SUBSYSTEM:WINDOWS /ENTRY:mainCRTStartup` so running at login via
 * `HKLM\...\Run` or from B2B Connect never opens a visible console window.
 */

#ifdef _WIN32

#include <windows.h>
#include <stdio.h>
#include <stdint.h>
#include <string.h>

#include "../../shared/b2b_shm_ring.h"
#include "../driver/b2b_master_driver.h"

#define B2B_BRIDGE_MUTEX_NAME_A "Local\\B2BConnectMasterBridgeMutex"
#define B2B_BRIDGE_STOP_EVENT_A "Local\\B2BConnectMasterBridgeStop"

static volatile LONG g_running = 1;
static HANDLE g_stop_event = NULL;

static BOOL WINAPI ctrl_handler(DWORD ctrl_type) {
    if (ctrl_type == CTRL_C_EVENT || ctrl_type == CTRL_CLOSE_EVENT ||
        ctrl_type == CTRL_LOGOFF_EVENT || ctrl_type == CTRL_SHUTDOWN_EVENT) {
        InterlockedExchange(&g_running, 0);
        if (g_stop_event) {
            SetEvent(g_stop_event);
        }
        return TRUE;
    }
    return FALSE;
}

static BOOL should_keep_running(void) {
    if (InterlockedCompareExchange(&g_running, 1, 1) != 1) {
        return FALSE;
    }
    if (g_stop_event && WaitForSingleObject(g_stop_event, 0) == WAIT_OBJECT_0) {
        InterlockedExchange(&g_running, 0);
        return FALSE;
    }
    return TRUE;
}

static void sleep_interruptible(DWORD ms) {
    if (g_stop_event) {
        if (WaitForSingleObject(g_stop_event, ms) == WAIT_OBJECT_0) {
            InterlockedExchange(&g_running, 0);
        }
    } else {
        Sleep(ms);
    }
}

static uint64_t b2b_win_now_unix_ns(void) {
    FILETIME ft;
    GetSystemTimeAsFileTime(&ft);
    ULARGE_INTEGER ui;
    ui.LowPart = ft.dwLowDateTime;
    ui.HighPart = ft.dwHighDateTime;
    /* FILETIME epoch (1601-01-01) to Unix epoch (1970-01-01) in 100 ns ticks */
    const uint64_t EPOCH_DIFF = 116444736000000000ULL;
    if (ui.QuadPart < EPOCH_DIFF) return 0u;
    return (ui.QuadPart - EPOCH_DIFF) * 100ULL;
}

static void resolve_default_shm_path(int argc, char **argv, char *out, size_t cap) {
    if (argc > 1 && argv[1] && argv[1][0] != '\0') {
        snprintf(out, cap, "%s", argv[1]);
        return;
    }
    DWORD env_len = GetEnvironmentVariableA("B2B_SHM_PATH", out, (DWORD)cap);
    if (env_len > 0 && env_len < (DWORD)cap) {
        return;
    }
    char local_app[MAX_PATH];
    DWORD la_len = GetEnvironmentVariableA("LOCALAPPDATA", local_app, MAX_PATH);
    if (la_len > 0 && la_len < MAX_PATH) {
        snprintf(out, cap, "%s\\B2BConnect\\b2b_connect_master_v1.shm", local_app);
        return;
    }
    char temp_dir[MAX_PATH];
    DWORD td_len = GetTempPathA(MAX_PATH, temp_dir);
    if (td_len > 0 && td_len < MAX_PATH) {
        snprintf(out, cap, "%sB2BConnect\\b2b_connect_master_v1.shm", temp_dir);
        return;
    }
    snprintf(out, cap, "b2b_connect_master_v1.shm");
}

int main(int argc, char **argv) {
    /* Enforce single instance per user session so HKLM Run + B2B Connect never race */
    HANDLE h_mutex = CreateMutexA(NULL, FALSE, B2B_BRIDGE_MUTEX_NAME_A);
    if (h_mutex && GetLastError() == ERROR_ALREADY_EXISTS) {
        CloseHandle(h_mutex);
        return 0;
    }

    /* Named stop event allows B2BMaster-Driver-Setup.exe to request graceful shutdown */
    g_stop_event = CreateEventA(NULL, TRUE, FALSE, B2B_BRIDGE_STOP_EVENT_A);
    if (g_stop_event) {
        ResetEvent(g_stop_event);
    }

    char shm_path[MAX_PATH * 2];
    resolve_default_shm_path(argc, argv, shm_path, sizeof(shm_path));
    SetConsoleCtrlHandler(ctrl_handler, TRUE);
    SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS);

    HANDLE h_dev = INVALID_HANDLE_VALUE;
    B2BMasterShmV1 *shm = NULL;
    HANDLE h_file = INVALID_HANDLE_VALUE;
    HANDLE h_map = NULL;
    uint64_t last_epoch = 0;

    float block[480 * 2]; /* 10 ms stereo frames @ 48 kHz */

    while (should_keep_running()) {
        if (h_dev == INVALID_HANDLE_VALUE) {
            h_dev = CreateFileA(
                B2B_WIN_DEVICE_USER_PATH,
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                NULL,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                NULL
            );
            if (h_dev == INVALID_HANDLE_VALUE) {
                sleep_interruptible(500);
                continue;
            }
        }

        if (!shm) {
            h_file = CreateFileA(
                shm_path,
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                NULL,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                NULL
            );
            if (h_file == INVALID_HANDLE_VALUE) {
                sleep_interruptible(250);
                continue;
            }
            LARGE_INTEGER fsz;
            if (!GetFileSizeEx(h_file, &fsz) || (uint64_t)fsz.QuadPart < sizeof(B2BMasterShmV1)) {
                CloseHandle(h_file);
                h_file = INVALID_HANDLE_VALUE;
                sleep_interruptible(250);
                continue;
            }
            h_map = CreateFileMappingA(h_file, NULL, PAGE_READWRITE, 0, (DWORD)sizeof(B2BMasterShmV1), NULL);
            if (!h_map) {
                CloseHandle(h_file);
                h_file = INVALID_HANDLE_VALUE;
                sleep_interruptible(250);
                continue;
            }
            shm = (B2BMasterShmV1 *)MapViewOfFile(h_map, FILE_MAP_ALL_ACCESS, 0, 0, sizeof(B2BMasterShmV1));
            if (!shm || !b2b_shm_validate(shm)) {
                if (shm) UnmapViewOfFile(shm);
                shm = NULL;
                CloseHandle(h_map);
                CloseHandle(h_file);
                h_map = NULL;
                h_file = INVALID_HANDLE_VALUE;
                sleep_interruptible(250);
                continue;
            }
            last_epoch = B2B_LOAD_ACQ(&shm->producer_epoch);
            B2B_STORE_REL(&shm->consumer_active, 1u);
        }

        uint64_t cur_epoch = B2B_LOAD_ACQ(&shm->producer_epoch);
        if (cur_epoch != last_epoch) {
            DWORD dummy = 0;
            DeviceIoControl(h_dev, IOCTL_B2B_RESET_RING, NULL, 0, NULL, 0, &dummy, NULL);
        }

        uint64_t now_ns = b2b_win_now_unix_ns();
        uint32_t read_frames = b2b_shm_read_frames_ex(shm, block, 480, now_ns, &last_epoch);
        if (read_frames > 0) {
            DWORD bytes_out = 0;
            BOOL ok = DeviceIoControl(
                h_dev,
                IOCTL_B2B_WRITE_AUDIO_FRAMES,
                block,
                (DWORD)(read_frames * 2 * sizeof(float)),
                NULL,
                0,
                &bytes_out,
                NULL
            );
            if (!ok) {
                CloseHandle(h_dev);
                h_dev = INVALID_HANDLE_VALUE;
                sleep_interruptible(250);
                continue;
            }
        }
        sleep_interruptible(5);
    }

    if (shm) {
        B2B_STORE_REL(&shm->consumer_active, 0u);
        UnmapViewOfFile(shm);
    }
    if (h_map) CloseHandle(h_map);
    if (h_file != INVALID_HANDLE_VALUE) CloseHandle(h_file);
    if (h_dev != INVALID_HANDLE_VALUE) CloseHandle(h_dev);
    if (g_stop_event) CloseHandle(g_stop_event);
    if (h_mutex) CloseHandle(h_mutex);
    return 0;
}

#else
int main(void) { return 0; }
#endif
