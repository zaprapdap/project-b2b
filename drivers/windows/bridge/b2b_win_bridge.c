/* SPDX-License-Identifier: GPL-3.0-or-later */
/* User-Mode Virtual Audio Bridge for Windows (`b2b_win_bridge.exe`)
 *
 * Reads pre-mixed 48 kHz stereo float32 frames from B2B Connect's shared-memory ring
 * (`drivers/shared/b2b_shm_ring.h`) and feeds them to `\\.\B2BMasterAudio` via
 * `IOCTL_B2B_WRITE_AUDIO_FRAMES`. Automatically recovers across app restart and sleep/wake.
 */

#ifdef _WIN32

#include <windows.h>
#include <stdio.h>
#include <stdint.h>
#include <string.h>

#include "../../shared/b2b_shm_ring.h"
#include "../driver/b2b_master_driver.h"

static volatile LONG g_running = 1;

static BOOL WINAPI ctrl_handler(DWORD ctrl_type) {
    if (ctrl_type == CTRL_C_EVENT || ctrl_type == CTRL_CLOSE_EVENT) {
        InterlockedExchange(&g_running, 0);
        return TRUE;
    }
    return FALSE;
}

int main(int argc, char **argv) {
    const char *shm_path = (argc > 1) ? argv[1] : "b2b_connect_master_v1.shm";
    SetConsoleCtrlHandler(ctrl_handler, TRUE);
    SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS);

    HANDLE h_dev = INVALID_HANDLE_VALUE;
    B2BMasterShmV1 *shm = NULL;
    HANDLE h_file = INVALID_HANDLE_VALUE;
    HANDLE h_map = NULL;
    uint64_t last_epoch = 0;

    float block[480 * 2]; /* 10 ms stereo frames @ 48 kHz */

    while (InterlockedCompareExchange(&g_running, 1, 1) == 1) {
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
                Sleep(500);
                continue;
            }
        }

        if (!shm) {
            h_file = CreateFileA(
                shm_path,
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                NULL,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                NULL
            );
            if (h_file == INVALID_HANDLE_VALUE) {
                Sleep(250);
                continue;
            }
            h_map = CreateFileMappingA(h_file, NULL, PAGE_READWRITE, 0, sizeof(B2BMasterShmV1), NULL);
            if (!h_map) {
                CloseHandle(h_file);
                h_file = INVALID_HANDLE_VALUE;
                Sleep(250);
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
                Sleep(250);
                continue;
            }
            B2B_STORE_REL(&shm->consumer_active, 1u);
        }

        uint64_t cur_epoch = B2B_LOAD_ACQ(&shm->producer_epoch);
        if (cur_epoch != last_epoch) {
            DWORD dummy = 0;
            DeviceIoControl(h_dev, IOCTL_B2B_RESET_RING, NULL, 0, NULL, 0, &dummy, NULL);
            last_epoch = cur_epoch;
        }

        uint32_t read_frames = b2b_shm_read_frames(shm, block, 480);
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
                Sleep(250);
                continue;
            }
        }
        Sleep(5);
    }

    if (shm) {
        B2B_STORE_REL(&shm->consumer_active, 0u);
        UnmapViewOfFile(shm);
    }
    if (h_map) CloseHandle(h_map);
    if (h_file != INVALID_HANDLE_VALUE) CloseHandle(h_file);
    if (h_dev != INVALID_HANDLE_VALUE) CloseHandle(h_dev);
    return 0;
}

#else
int main(void) { return 0; }
#endif
