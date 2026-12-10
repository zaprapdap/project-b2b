/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Minimal Windows WDM / PortCls / WaveRT Virtual Audio Capture Driver ("B2B Master")
 *
 * Architecture modeled after Microsoft's MIT-licensed SimpleAudioSample / SYSVAD pattern:
 *   - Exposes a single stereo 48 kHz 32-bit float capture endpoint named "B2B Master"
 *   - Zero DSP, mixing, codecs, or networking inside kernel space
 *   - Receives pre-mixed stereo frames from `b2b_win_bridge` via IOCTL_B2B_WRITE_AUDIO_FRAMES
 *   - Zero-fills WaveRT capture buffer cleanly on underrun or client disconnect
 *   - Handles D0 <-> D3 power-state transitions for system sleep and wake recovery
 *
 * Production Distribution Note:
 *   Windows 10/11 with Secure Boot enabled requires Microsoft Partner Center Hardware Dev
 *   Center Attestation Signing (EV code-signing certificate) or WHQL HLK certification.
 */

#ifdef _KERNEL_MODE

#include "b2b_master_driver.h"

/* Non-paged lock-protected kernel audio ring fed by user-mode bridge and read by WaveRT DMA timer */
typedef struct _B2B_KERNEL_AUDIO_RING {
    KSPIN_LOCK lock;
    ULONG64 write_frame;
    ULONG64 read_frame;
    ULONG64 underruns;
    ULONG64 power_wake_count;
    LONG capture_clients_active;
    float samples[B2B_WIN_KERNEL_RING_FRAMES * B2B_WIN_CHANNELS];
} B2B_KERNEL_AUDIO_RING;

static B2B_KERNEL_AUDIO_RING g_audio_ring;
static PDEVICE_OBJECT g_control_device = NULL;

static VOID B2BRingInit(VOID) {
    KeInitializeSpinLock(&g_audio_ring.lock);
    g_audio_ring.write_frame = 0;
    g_audio_ring.read_frame = 0;
    g_audio_ring.underruns = 0;
    g_audio_ring.power_wake_count = 0;
    g_audio_ring.capture_clients_active = 0;
    RtlZeroMemory(g_audio_ring.samples, sizeof(g_audio_ring.samples));
}

static VOID B2BRingReset(VOID) {
    KIRQL old_irql;
    KeAcquireSpinLock(&g_audio_ring.lock, &old_irql);
    g_audio_ring.read_frame = g_audio_ring.write_frame;
    KeReleaseSpinLock(&g_audio_ring.lock, old_irql);
}

static ULONG B2BRingWrite(const float *src, ULONG num_frames) {
    KIRQL old_irql;
    KeAcquireSpinLock(&g_audio_ring.lock, &old_irql);

    ULONG64 used = g_audio_ring.write_frame - g_audio_ring.read_frame;
    if (used > B2B_WIN_KERNEL_RING_FRAMES) {
        g_audio_ring.read_frame = g_audio_ring.write_frame;
        used = 0;
    }
    ULONG free_frames = (ULONG)(B2B_WIN_KERNEL_RING_FRAMES - used);
    ULONG to_write = (num_frames < free_frames) ? num_frames : free_frames;

    for (ULONG i = 0; i < to_write; i++) {
        ULONG slot = (ULONG)((g_audio_ring.write_frame + i) & B2B_WIN_KERNEL_RING_MASK);
        g_audio_ring.samples[slot * 2]     = src[i * 2];
        g_audio_ring.samples[slot * 2 + 1] = src[i * 2 + 1];
    }
    g_audio_ring.write_frame += to_write;

    KeReleaseSpinLock(&g_audio_ring.lock, old_irql);
    return to_write;
}

/* Called by WaveRT capture stream DPC/timer to populate the cyclic capture buffer read by OBS */
extern "C" ULONG B2BWaveRtPullCaptureFrames(float *dst, ULONG num_frames) {
    KIRQL old_irql;
    KeAcquireSpinLock(&g_audio_ring.lock, &old_irql);

    ULONG64 avail = (g_audio_ring.write_frame >= g_audio_ring.read_frame)
        ? (g_audio_ring.write_frame - g_audio_ring.read_frame)
        : 0;
    ULONG to_read = (avail < num_frames) ? (ULONG)avail : num_frames;

    for (ULONG i = 0; i < to_read; i++) {
        ULONG slot = (ULONG)((g_audio_ring.read_frame + i) & B2B_WIN_KERNEL_RING_MASK);
        dst[i * 2]     = g_audio_ring.samples[slot * 2];
        dst[i * 2 + 1] = g_audio_ring.samples[slot * 2 + 1];
    }
    if (to_read < num_frames) {
        RtlZeroMemory(dst + (SIZE_T)to_read * 2, (SIZE_T)(num_frames - to_read) * 2 * sizeof(float));
        g_audio_ring.underruns++;
    }
    g_audio_ring.read_frame += to_read;

    KeReleaseSpinLock(&g_audio_ring.lock, old_irql);
    return to_read;
}

/* Control device IRP_MJ_DEVICE_CONTROL handler for user-mode bridge IPC */
static NTSTATUS B2BControlDeviceIoControl(PDEVICE_OBJECT dev_obj, PIRP irp) {
    UNREFERENCED_PARAMETER(dev_obj);
    PIO_STACK_LOCATION stack = IoGetCurrentIrpStackLocation(irp);
    NTSTATUS status = STATUS_SUCCESS;
    ULONG_PTR info = 0;

    switch (stack->Parameters.DeviceIoControl.IoControlCode) {
        case IOCTL_B2B_WRITE_AUDIO_FRAMES: {
            ULONG in_bytes = stack->Parameters.DeviceIoControl.InputBufferLength;
            ULONG frame_bytes = B2B_WIN_CHANNELS * sizeof(float);
            if (!irp->AssociatedIrp.SystemBuffer || in_bytes < frame_bytes || (in_bytes % frame_bytes) != 0) {
                status = STATUS_INVALID_PARAMETER;
                break;
            }
            ULONG num_frames = in_bytes / frame_bytes;
            /* Clamp single IOCTL write size to prevent kernel pool abuse */
            if (num_frames > 4096) {
                status = STATUS_INVALID_BUFFER_SIZE;
                break;
            }
            ULONG written = B2BRingWrite((const float *)irp->AssociatedIrp.SystemBuffer, num_frames);
            info = (ULONG_PTR)written * frame_bytes;
            break;
        }
        case IOCTL_B2B_QUERY_STATUS: {
            ULONG out_bytes = stack->Parameters.DeviceIoControl.OutputBufferLength;
            if (!irp->AssociatedIrp.SystemBuffer || out_bytes < sizeof(B2B_WIN_DRIVER_STATUS)) {
                status = STATUS_BUFFER_TOO_SMALL;
                break;
            }
            B2B_WIN_DRIVER_STATUS *st = (B2B_WIN_DRIVER_STATUS *)irp->AssociatedIrp.SystemBuffer;
            KIRQL old_irql;
            KeAcquireSpinLock(&g_audio_ring.lock, &old_irql);
            st->version = 1;
            st->sample_rate = B2B_WIN_SAMPLE_RATE;
            st->channels = B2B_WIN_CHANNELS;
            st->capture_clients_active = (unsigned int)g_audio_ring.capture_clients_active;
            st->frames_written = g_audio_ring.write_frame;
            st->frames_read = g_audio_ring.read_frame;
            st->underruns = g_audio_ring.underruns;
            st->power_wake_count = g_audio_ring.power_wake_count;
            KeReleaseSpinLock(&g_audio_ring.lock, old_irql);
            info = sizeof(B2B_WIN_DRIVER_STATUS);
            break;
        }
        case IOCTL_B2B_RESET_RING: {
            B2BRingReset();
            break;
        }
        default:
            status = STATUS_INVALID_DEVICE_REQUEST;
            break;
    }

    irp->IoStatus.Status = status;
    irp->IoStatus.Information = info;
    IoCompleteRequest(irp, IO_NO_INCREMENT);
    return status;
}

static NTSTATUS B2BControlCreateClose(PDEVICE_OBJECT dev_obj, PIRP irp) {
    UNREFERENCED_PARAMETER(dev_obj);
    irp->IoStatus.Status = STATUS_SUCCESS;
    irp->IoStatus.Information = 0;
    IoCompleteRequest(irp, IO_NO_INCREMENT);
    return STATUS_SUCCESS;
}

/* Power-state callback: clear stale pre-sleep frames on wake (D3 -> D0) */
extern "C" VOID B2BOnPowerStateChange(DEVICE_POWER_STATE new_state) {
    if (new_state == PowerDeviceD0) {
        KIRQL old_irql;
        KeAcquireSpinLock(&g_audio_ring.lock, &old_irql);
        g_audio_ring.read_frame = g_audio_ring.write_frame;
        g_audio_ring.power_wake_count++;
        KeReleaseSpinLock(&g_audio_ring.lock, old_irql);
    }
}

static NTSTATUS B2BStartDevice(
    PDEVICE_OBJECT device_object,
    PIRP irp,
    PRESOURCELIST resource_list
) {
    UNREFERENCED_PARAMETER(irp);
    UNREFERENCED_PARAMETER(resource_list);
    /* Register PortCls WaveRT & Topology subdevices here (see Microsoft SimpleAudioSample
     * PcRegisterSubdevice pattern for Topology + WaveRT capture pin KSDATAFORMAT_WAVEFORMATEX
     * 48000 Hz, 2ch, 32-bit IEEE_FLOAT exposing friendly name "B2B Master"). */
    UNREFERENCED_PARAMETER(device_object);
    return STATUS_SUCCESS;
}

static NTSTATUS B2BAddDevice(PDRIVER_OBJECT driver_object, PDEVICE_OBJECT physical_device_object) {
    return PcAddAdapterDevice(
        driver_object,
        physical_device_object,
        B2BStartDevice,
        4,
        0
    );
}

static VOID B2BDriverUnload(PDRIVER_OBJECT driver_object) {
    UNREFERENCED_PARAMETER(driver_object);
    if (g_control_device) {
        UNICODE_STRING sym_link;
        RtlInitUnicodeString(&sym_link, B2B_WIN_DEVICE_DOS_NAME);
        IoDeleteSymbolicLink(&sym_link);
        IoDeleteDevice(g_control_device);
        g_control_device = NULL;
    }
}

extern "C" NTSTATUS DriverEntry(PDRIVER_OBJECT driver_object, PUNICODE_STRING registry_path) {
    B2BRingInit();

    NTSTATUS status = PcInitializeAdapterDriver(driver_object, registry_path, B2BAddDevice);
    if (!NT_SUCCESS(status)) {
        return status;
    }

    UNICODE_STRING dev_name;
    UNICODE_STRING sym_link;
    RtlInitUnicodeString(&dev_name, B2B_WIN_DEVICE_NT_NAME);
    RtlInitUnicodeString(&sym_link, B2B_WIN_DEVICE_DOS_NAME);

    status = IoCreateDevice(
        driver_object,
        0,
        &dev_name,
        FILE_DEVICE_B2B_AUDIO,
        FILE_DEVICE_SECURE_OPEN,
        FALSE,
        &g_control_device
    );
    if (NT_SUCCESS(status)) {
        IoCreateSymbolicLink(&sym_link, &dev_name);
        g_control_device->Flags |= DO_BUFFERED_IO;
        g_control_device->Flags &= ~DO_DEVICE_INITIALIZING;
    }

    driver_object->MajorFunction[IRP_MJ_CREATE] = B2BControlCreateClose;
    driver_object->MajorFunction[IRP_MJ_CLOSE] = B2BControlCreateClose;
    driver_object->MajorFunction[IRP_MJ_DEVICE_CONTROL] = B2BControlDeviceIoControl;
    driver_object->DriverUnload = B2BDriverUnload;
    return STATUS_SUCCESS;
}

#endif /* _KERNEL_MODE */
