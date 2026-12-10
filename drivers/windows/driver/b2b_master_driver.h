/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Shared kernel/user-mode IOCTL contract for the Windows B2B Master WaveRT Virtual Audio Driver.
 *
 * All audio mixing, limiting, metering, and networking remain strictly in user-mode Rust.
 * The kernel driver ONLY transfers pre-mixed 48 kHz stereo float32 frames into a
 * minimal WaveRT capture cyclic buffer visible to OBS Studio, Audacity, Reaper, etc.
 */

#ifndef B2B_WINDOWS_MASTER_DRIVER_H
#define B2B_WINDOWS_MASTER_DRIVER_H

#ifdef _KERNEL_MODE
#include <ntddk.h>
#include <wdmsec.h>
#include <portcls.h>
#include <stdunk.h>
#include <ks.h>
#include <ksmedia.h>
#else
#include <windows.h>
#include <winioctl.h>
#include <stdint.h>
#endif

#define B2B_WIN_DEVICE_DOS_NAME     L"\\DosDevices\\B2BMasterAudio"
#define B2B_WIN_DEVICE_NT_NAME      L"\\Device\\B2BMasterAudio"
#define B2B_WIN_DEVICE_USER_PATH    "\\\\.\\B2BMasterAudio"
#define B2B_WIN_FRIENDLY_NAME       L"B2B Master"

#define B2B_WIN_SAMPLE_RATE         48000u
#define B2B_WIN_CHANNELS            2u
#define B2B_WIN_BITS_PER_SAMPLE     32u
#define B2B_WIN_KERNEL_RING_FRAMES  8192u /* power-of-two (~170 ms safety buffer) */
#define B2B_WIN_KERNEL_RING_MASK    (B2B_WIN_KERNEL_RING_FRAMES - 1u)

#define FILE_DEVICE_B2B_AUDIO       0x80B2u

/* User-mode bridge pushes stereo float32 frames into kernel cyclic capture ring */
#define IOCTL_B2B_WRITE_AUDIO_FRAMES \
    CTL_CODE(FILE_DEVICE_B2B_AUDIO, 0x801, METHOD_BUFFERED, FILE_WRITE_DATA)

/* Query driver status, active capture client count, and underrun statistics */
#define IOCTL_B2B_QUERY_STATUS \
    CTL_CODE(FILE_DEVICE_B2B_AUDIO, 0x802, METHOD_BUFFERED, FILE_READ_DATA)

/* Reset kernel ring cursors cleanly on sleep/wake or B2B Connect restart (METHOD_BUFFERED) */
#define IOCTL_B2B_RESET_RING \
    CTL_CODE(FILE_DEVICE_B2B_AUDIO, 0x803, METHOD_BUFFERED, FILE_WRITE_DATA)

typedef struct _B2B_WIN_DRIVER_STATUS {
    unsigned int version;
    unsigned int sample_rate;
    unsigned int channels;
    unsigned int capture_clients_active;
    unsigned long long frames_written;
    unsigned long long frames_read;
    unsigned long long underruns;
    unsigned long long power_wake_count;
} B2B_WIN_DRIVER_STATUS;

#endif /* B2B_WINDOWS_MASTER_DRIVER_H */
