/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Minimal Windows WDM / PortCls / WaveRT Virtual Audio Capture Driver ("B2B Master")
 *
 * Hardening (H6):
 *   - Full PortCls IMiniportWaveRT + IMiniportWaveRTStream + IMiniportTopology + IPowerNotify
 *     subdevices registered in B2BStartDevice via PcRegisterSubdevice + PcRegisterPhysicalConnection
 *   - Chains PortCls MajorFunction[IRP_MJ_CREATE/CLOSE/DEVICE_CONTROL] and DriverUnload, handling
 *     ONLY IRPs targeted at g_control_device so KS WaveRT pins operate normally
 *   - Secures control device with IoCreateDeviceSecure + explicit SDDL ACL (SYSTEM + Admins +
 *     Authenticated local users, blocking anonymous/network remote access)
 *   - Strict METHOD_BUFFERED IOCTL size validation & integer bit-level IEEE-754 NaN/Inf sanitization
 *     (zero floating-point instructions at DISPATCH_LEVEL!)
 *
 * Production Distribution Note:
 *   Windows 10/11 with Secure Boot enabled requires Microsoft Partner Center Hardware Dev
 *   Center Attestation Signing (EV code-signing certificate) or WHQL HLK certification.
 */

#ifdef _KERNEL_MODE

#include "b2b_master_driver.h"

/* Unique GUID for IoCreateDeviceSecure device class */
// {7E8B42B1-9A24-4B56-8F11-B2BC0AAEC703}
static const GUID GUID_DEVCLASS_B2B_CTRL = {
    0x7e8b42b1, 0x9a24, 0x4b56, { 0x8f, 0x11, 0xb2, 0xbc, 0x0a, 0xae, 0xc7, 0x03 }
};

/* SDDL: SYSTEM=GA, Administrators=GA, Authenticated Users (local)=GRGW */
DECLARE_CONST_UNICODE_STRING(
    B2B_CTRL_SDDL,
    L"D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;AU)"
);

#define B2B_POOL_TAG 'B2BM'

/* Bit-level IEEE-754 finite sanitizer (zero FPU/SSE instructions in kernel mode!) */
static __forceinline UINT32 B2BSanitizeFloatBits(UINT32 bits) {
    return ((bits & 0x7F800000u) == 0x7F800000u) ? 0u : bits;
}

/* Non-paged lock-protected kernel audio ring fed by user-mode bridge and read by WaveRT DPC */
typedef struct _B2B_KERNEL_AUDIO_RING {
    KSPIN_LOCK lock;
    ULONG64 write_frame;
    ULONG64 read_frame;
    ULONG64 underruns;
    ULONG64 power_wake_count;
    LONG capture_clients_active;
    UINT32 sample_bits[B2B_WIN_KERNEL_RING_FRAMES * B2B_WIN_CHANNELS];
} B2B_KERNEL_AUDIO_RING;

static B2B_KERNEL_AUDIO_RING g_audio_ring;
static PDEVICE_OBJECT g_control_device = NULL;

/* Saved PortCls dispatch handlers so non-control IRPs chain cleanly to PortCls */
static PDRIVER_DISPATCH g_pc_create = NULL;
static PDRIVER_DISPATCH g_pc_cleanup = NULL;
static PDRIVER_DISPATCH g_pc_close = NULL;
static PDRIVER_DISPATCH g_pc_device_control = NULL;
static PDRIVER_UNLOAD g_pc_unload = NULL;

static VOID B2BRingInit(VOID) {
    KeInitializeSpinLock(&g_audio_ring.lock);
    g_audio_ring.write_frame = 0;
    g_audio_ring.read_frame = 0;
    g_audio_ring.underruns = 0;
    g_audio_ring.power_wake_count = 0;
    g_audio_ring.capture_clients_active = 0;
    RtlZeroMemory(g_audio_ring.sample_bits, sizeof(g_audio_ring.sample_bits));
}

static VOID B2BRingReset(VOID) {
    KIRQL old_irql;
    KeAcquireSpinLock(&g_audio_ring.lock, &old_irql);
    g_audio_ring.read_frame = g_audio_ring.write_frame;
    KeReleaseSpinLock(&g_audio_ring.lock, old_irql);
}

static ULONG B2BRingWrite(const UINT32 *src_bits, ULONG num_frames) {
    KIRQL old_irql;
    KeAcquireSpinLock(&g_audio_ring.lock, &old_irql);

    ULONG64 used = (g_audio_ring.write_frame >= g_audio_ring.read_frame)
        ? (g_audio_ring.write_frame - g_audio_ring.read_frame)
        : 0;
    if (used > B2B_WIN_KERNEL_RING_FRAMES) {
        g_audio_ring.read_frame = g_audio_ring.write_frame;
        used = 0;
    }
    ULONG free_frames = (ULONG)(B2B_WIN_KERNEL_RING_FRAMES - used);
    ULONG to_write = (num_frames < free_frames) ? num_frames : free_frames;

    for (ULONG i = 0; i < to_write; i++) {
        ULONG slot = (ULONG)((g_audio_ring.write_frame + i) & B2B_WIN_KERNEL_RING_MASK);
        g_audio_ring.sample_bits[slot * 2]     = B2BSanitizeFloatBits(src_bits[i * 2]);
        g_audio_ring.sample_bits[slot * 2 + 1] = B2BSanitizeFloatBits(src_bits[i * 2 + 1]);
    }
    g_audio_ring.write_frame += to_write;

    KeReleaseSpinLock(&g_audio_ring.lock, old_irql);
    return to_write;
}

extern "C" ULONG B2BWaveRtPullCaptureFrames(UINT32 *dst_bits, ULONG num_frames) {
    KIRQL old_irql;
    KeAcquireSpinLock(&g_audio_ring.lock, &old_irql);

    ULONG64 avail = (g_audio_ring.write_frame >= g_audio_ring.read_frame)
        ? (g_audio_ring.write_frame - g_audio_ring.read_frame)
        : 0;
    ULONG to_read = (avail < num_frames) ? (ULONG)avail : num_frames;

    for (ULONG i = 0; i < to_read; i++) {
        ULONG slot = (ULONG)((g_audio_ring.read_frame + i) & B2B_WIN_KERNEL_RING_MASK);
        dst_bits[i * 2]     = g_audio_ring.sample_bits[slot * 2];
        dst_bits[i * 2 + 1] = g_audio_ring.sample_bits[slot * 2 + 1];
    }
    if (to_read < num_frames) {
        RtlZeroMemory(
            dst_bits + (SIZE_T)to_read * B2B_WIN_CHANNELS,
            (SIZE_T)(num_frames - to_read) * B2B_WIN_CHANNELS * sizeof(UINT32)
        );
        g_audio_ring.underruns++;
    }
    g_audio_ring.read_frame += to_read;

    KeReleaseSpinLock(&g_audio_ring.lock, old_irql);
    return to_read;
}

extern "C" VOID B2BOnPowerStateChange(DEVICE_POWER_STATE new_state) {
    if (new_state == PowerDeviceD0) {
        KIRQL old_irql;
        KeAcquireSpinLock(&g_audio_ring.lock, &old_irql);
        g_audio_ring.read_frame = g_audio_ring.write_frame;
        g_audio_ring.power_wake_count++;
        KeReleaseSpinLock(&g_audio_ring.lock, old_irql);
    }
}

/* ---------------- PortCls WaveRT Capture Stream ---------------- */

class CB2BMiniportWaveRTStream : public IMiniportWaveRTStream, public CUnknown {
public:
    DECLARE_STD_UNKNOWN();
    DEFINE_STD_CONSTRUCTOR(CB2BMiniportWaveRTStream);

    ~CB2BMiniportWaveRTStream() {
        SetState(KSSTATE_STOP);
        if (m_mapped_buf && m_mdl && m_port_stream) {
            m_port_stream->UnmapAllocatedPages(m_mapped_buf, m_mdl);
            m_port_stream->FreePagesFromMdl(m_mdl);
        }
        if (m_port_stream) {
            m_port_stream->Release();
            m_port_stream = NULL;
        }
    }

    NTSTATUS Init(PPORTWAVERTSTREAM port_stream) {
        m_port_stream = port_stream;
        if (m_port_stream) m_port_stream->AddRef();
        m_mdl = NULL;
        m_mapped_buf = NULL;
        m_buf_bytes = 0;
        m_write_offset = 0;
        m_state = KSSTATE_STOP;
        KeInitializeTimer(&m_timer);
        KeInitializeDpc(&m_dpc, DpcRoutine, this);
        return STATUS_SUCCESS;
    }

    STDMETHODIMP AllocateAudioBuffer(
        _In_ ULONG requested_size,
        _Out_ PMDL *audio_buffer_mdl,
        _Out_ ULONG *actual_size,
        _Out_ ULONG *offset_from_first_page,
        _Out_ MEMORY_CACHING_TYPE *cache_type
    ) override {
        if (!m_port_stream || !audio_buffer_mdl || !actual_size || !offset_from_first_page || !cache_type) {
            return STATUS_INVALID_PARAMETER;
        }
        ULONG frame_bytes = B2B_WIN_CHANNELS * sizeof(UINT32);
        ULONG aligned_size = (requested_size < 4096) ? 4096 : requested_size;
        aligned_size = (aligned_size / frame_bytes) * frame_bytes;
        if (aligned_size == 0) aligned_size = 4096;

        PHYSICAL_ADDRESS high_addr;
        high_addr.QuadPart = MAXULONG64;
        PMDL mdl = m_port_stream->AllocatePagesForMdl(high_addr, aligned_size);
        if (!mdl) return STATUS_INSUFFICIENT_RESOURCES;

        PVOID mapped = m_port_stream->MapAllocatedPages(mdl, MmCached);
        if (!mapped) {
            m_port_stream->FreePagesFromMdl(mdl);
            return STATUS_INSUFFICIENT_RESOURCES;
        }
        RtlZeroMemory(mapped, aligned_size);

        m_mdl = mdl;
        m_mapped_buf = (PUCHAR)mapped;
        m_buf_bytes = aligned_size;
        m_write_offset = 0;

        *audio_buffer_mdl = mdl;
        *actual_size = aligned_size;
        *offset_from_first_page = 0;
        *cache_type = MmCached;
        return STATUS_SUCCESS;
    }

    STDMETHODIMP_(VOID) FreeAudioBuffer(_In_opt_ PMDL mdl, _In_ ULONG size) override {
        UNREFERENCED_PARAMETER(size);
        if (m_mapped_buf && mdl && m_port_stream) {
            m_port_stream->UnmapAllocatedPages(m_mapped_buf, mdl);
            m_port_stream->FreePagesFromMdl(mdl);
            m_mapped_buf = NULL;
            m_mdl = NULL;
            m_buf_bytes = 0;
        }
    }

    STDMETHODIMP_(VOID) GetHWLatency(_Out_ KSRTAUDIO_HWLATENCY *hw_latency) override {
        if (hw_latency) {
            hw_latency->FifoSize = 0;
            hw_latency->ChipsetDelay = 0;
            hw_latency->CodecDelay = 0;
        }
    }

    STDMETHODIMP GetPositionRegister(_Out_ KSRTAUDIO_HWREGISTER *reg) override {
        UNREFERENCED_PARAMETER(reg);
        return STATUS_UNSUCCESSFUL;
    }

    STDMETHODIMP GetClockRegister(_Out_ KSRTAUDIO_HWREGISTER *reg) override {
        UNREFERENCED_PARAMETER(reg);
        return STATUS_UNSUCCESSFUL;
    }

    STDMETHODIMP SetFormat(_In_ PKSDATAFORMAT format) override {
        UNREFERENCED_PARAMETER(format);
        return STATUS_SUCCESS;
    }

    STDMETHODIMP SetState(_In_ KSSTATE state) override {
        if (state == m_state) return STATUS_SUCCESS;
        if (state == KSSTATE_RUN) {
            InterlockedIncrement(&g_audio_ring.capture_clients_active);
            LARGE_INTEGER due;
            due.QuadPart = -100000LL; /* 10 ms periodic pull */
            KeSetTimerEx(&m_timer, due, 10, &m_dpc);
        } else if (m_state == KSSTATE_RUN) {
            KeCancelTimer(&m_timer);
            KeFlushQueuedDpcs();
            InterlockedDecrement(&g_audio_ring.capture_clients_active);
            if (m_mapped_buf && m_buf_bytes > 0) {
                RtlZeroMemory(m_mapped_buf, m_buf_bytes);
            }
        }
        m_state = state;
        return STATUS_SUCCESS;
    }

    STDMETHODIMP GetPosition(_Out_ PKSAUDIO_POSITION pos) override {
        if (!pos) return STATUS_INVALID_PARAMETER;
        ULONG cur = ReadULongAcquire(&m_write_offset);
        pos->PlayOffset = cur;
        pos->WriteOffset = cur;
        return STATUS_SUCCESS;
    }

private:
    static VOID DpcRoutine(PKDPC dpc, PVOID ctx, PVOID arg1, PVOID arg2) {
        UNREFERENCED_PARAMETER(dpc); UNREFERENCED_PARAMETER(arg1); UNREFERENCED_PARAMETER(arg2);
        CB2BMiniportWaveRTStream *self = (CB2BMiniportWaveRTStream *)ctx;
        if (!self || !self->m_mapped_buf || self->m_buf_bytes == 0) return;

        const ULONG frames_10ms = B2B_WIN_SAMPLE_RATE / 100u; /* 480 frames @ 48 kHz */
        const ULONG frame_bytes = B2B_WIN_CHANNELS * sizeof(UINT32);
        ULONG remaining = frames_10ms;
        ULONG cur_off = ReadULongAcquire(&self->m_write_offset);

        while (remaining > 0) {
            ULONG space_bytes = self->m_buf_bytes - cur_off;
            ULONG space_frames = space_bytes / frame_bytes;
            ULONG chunk = (remaining < space_frames) ? remaining : space_frames;
            if (chunk == 0) {
                cur_off = 0;
                WriteULongRelease(&self->m_write_offset, cur_off);
                continue;
            }
            UINT32 *dst = (UINT32 *)(self->m_mapped_buf + cur_off);
            B2BWaveRtPullCaptureFrames(dst, chunk);
            cur_off = (cur_off + chunk * frame_bytes) % self->m_buf_bytes;
            WriteULongRelease(&self->m_write_offset, cur_off);
            remaining -= chunk;
        }
    }

    PPORTWAVERTSTREAM m_port_stream;
    PMDL m_mdl;
    PUCHAR m_mapped_buf;
    ULONG m_buf_bytes;
    volatile ULONG m_write_offset;
    KSSTATE m_state;
    KTIMER m_timer;
    KDPC m_dpc;
};

STDMETHODIMP CB2BMiniportWaveRTStream::NonDelegatingQueryInterface(REFIID riid, PVOID *ppv) {
    if (IsEqualGUIDAligned(riid, IID_IUnknown) || IsEqualGUIDAligned(riid, IID_IMiniportWaveRTStream)) {
        *ppv = (PVOID)(IMiniportWaveRTStream *)this;
        AddRef();
        return STATUS_SUCCESS;
    }
    *ppv = NULL;
    return STATUS_NOINTERFACE;
}

/* ---------------- PortCls WaveRT & Topology Descriptors ---------------- */

static KSDATARANGE_AUDIO g_b2b_capture_data_range = {
    {
        sizeof(KSDATARANGE_AUDIO),
        0,
        0,
        0,
        STATICGUIDOF(KSDATAFORMAT_TYPE_AUDIO),
        STATICGUIDOF(KSDATAFORMAT_SUBTYPE_IEEE_FLOAT),
        STATICGUIDOF(KSDATAFORMAT_SPECIFIER_WAVEFORMATEX)
    },
    B2B_WIN_CHANNELS,
    B2B_WIN_BITS_PER_SAMPLE,
    B2B_WIN_BITS_PER_SAMPLE,
    B2B_WIN_SAMPLE_RATE,
    B2B_WIN_SAMPLE_RATE
};

static PKSDATARANGE g_b2b_capture_ranges[] = { (PKSDATARANGE)&g_b2b_capture_data_range };

static KSDATARANGE g_b2b_bridge_data_range = {
    sizeof(KSDATARANGE),
    0,
    0,
    0,
    STATICGUIDOF(KSDATAFORMAT_TYPE_AUDIO),
    STATICGUIDOF(KSDATAFORMAT_SUBTYPE_ANALOG),
    STATICGUIDOF(KSDATAFORMAT_SPECIFIER_NONE)
};

static PKSDATARANGE g_b2b_bridge_ranges[] = { &g_b2b_bridge_data_range };

static PCPIN_DESCRIPTOR g_wave_pins[] = {
    /* Pin 0: WaveRT Host Capture Pin */
    {
        1, 1, 0,
        NULL,
        {
            0, NULL, 0, NULL,
            SIZEOF_ARRAY(g_b2b_capture_ranges), g_b2b_capture_ranges,
            KSPIN_DATAFLOW_OUT,
            KSPIN_COMMUNICATION_SINK,
            &KSCATEGORY_AUDIO,
            NULL,
            0
        }
    },
    /* Pin 1: WaveRT Bridge Pin (from Topology) */
    {
        0, 0, 0,
        NULL,
        {
            0, NULL, 0, NULL,
            SIZEOF_ARRAY(g_b2b_bridge_ranges), g_b2b_bridge_ranges,
            KSPIN_DATAFLOW_IN,
            KSPIN_COMMUNICATION_NONE,
            &KSCATEGORY_AUDIO,
            NULL,
            0
        }
    }
};

static PCCONNECTION_DESCRIPTOR g_wave_connections[] = {
    { PCFILTER_NODE, 1, PCFILTER_NODE, 0 }
};

static PCFILTER_DESCRIPTOR g_wave_filter_desc = {
    0, NULL,
    sizeof(PCPIN_DESCRIPTOR), SIZEOF_ARRAY(g_wave_pins), g_wave_pins,
    sizeof(PCNODE_DESCRIPTOR), 0, NULL,
    SIZEOF_ARRAY(g_wave_connections), g_wave_connections,
    0, NULL
};

class CB2BMiniportWaveRT : public IMiniportWaveRT, public IPowerNotify, public CUnknown {
public:
    DECLARE_STD_UNKNOWN();
    DEFINE_STD_CONSTRUCTOR(CB2BMiniportWaveRT);

    ~CB2BMiniportWaveRT() {
        if (m_port) { m_port->Release(); m_port = NULL; }
    }

    STDMETHODIMP Init(
        _In_ PUNKNOWN unknown_adapter,
        _In_ PRESOURCELIST resource_list,
        _In_ PPORTWAVERT port
    ) override {
        UNREFERENCED_PARAMETER(unknown_adapter);
        UNREFERENCED_PARAMETER(resource_list);
        m_port = port;
        if (m_port) m_port->AddRef();
        return STATUS_SUCCESS;
    }

    STDMETHODIMP GetDescription(_Out_ PPCFILTER_DESCRIPTOR *desc) override {
        if (!desc) return STATUS_INVALID_PARAMETER;
        *desc = &g_wave_filter_desc;
        return STATUS_SUCCESS;
    }

    STDMETHODIMP DataRangeIntersection(
        _In_ ULONG pin_id, _In_ PKSDATARANGE client_range, _In_ PKSDATARANGE my_range,
        _In_ ULONG output_buf_len, _Out_opt_ PVOID result_format, _Out_ PULONG result_len
    ) override {
        UNREFERENCED_PARAMETER(pin_id); UNREFERENCED_PARAMETER(client_range);
        UNREFERENCED_PARAMETER(my_range); UNREFERENCED_PARAMETER(output_buf_len);
        UNREFERENCED_PARAMETER(result_format); UNREFERENCED_PARAMETER(result_len);
        return STATUS_NOT_IMPLEMENTED; /* PortCls default intersection handles WAVEFORMATEX */
    }

    STDMETHODIMP GetDeviceDescription(_Out_ PDEVICE_DESCRIPTION dev_desc) override {
        if (!dev_desc) return STATUS_INVALID_PARAMETER;
        RtlZeroMemory(dev_desc, sizeof(DEVICE_DESCRIPTION));
        dev_desc->Master = TRUE;
        dev_desc->ScatterGather = TRUE;
        dev_desc->Dma32BitAddresses = TRUE;
        dev_desc->Dma64BitAddresses = TRUE;
        dev_desc->InterfaceType = Internal;
        dev_desc->MaximumLength = 0x10000;
        return STATUS_SUCCESS;
    }

    STDMETHODIMP NewStream(
        _Out_ PMINIPORTWAVERTSTREAM *out_stream,
        _In_ PPORTWAVERTSTREAM port_stream,
        _In_ ULONG pin,
        _In_ BOOLEAN capture,
        _In_ PKSDATAFORMAT data_format
    ) override {
        UNREFERENCED_PARAMETER(pin);
        UNREFERENCED_PARAMETER(data_format);
        if (!capture || !out_stream) return STATUS_INVALID_PARAMETER;
        CB2BMiniportWaveRTStream *s = new (NonPagedPoolNx, B2B_POOL_TAG) CB2BMiniportWaveRTStream(NULL);
        if (!s) return STATUS_INSUFFICIENT_RESOURCES;
        s->AddRef();
        NTSTATUS st = s->Init(port_stream);
        if (!NT_SUCCESS(st)) {
            s->Release();
            return st;
        }
        *out_stream = s;
        return STATUS_SUCCESS;
    }

    STDMETHODIMP_(VOID) PowerChangeNotify(_In_ POWER_STATE new_state) override {
        B2BOnPowerStateChange(new_state.DeviceState);
    }

private:
    PPORTWAVERT m_port;
};

STDMETHODIMP CB2BMiniportWaveRT::NonDelegatingQueryInterface(REFIID riid, PVOID *ppv) {
    if (IsEqualGUIDAligned(riid, IID_IUnknown) ||
        IsEqualGUIDAligned(riid, IID_IMiniport) ||
        IsEqualGUIDAligned(riid, IID_IMiniportWaveRT)) {
        *ppv = (PVOID)(IMiniportWaveRT *)this;
        AddRef();
        return STATUS_SUCCESS;
    }
    if (IsEqualGUIDAligned(riid, IID_IPowerNotify)) {
        *ppv = (PVOID)(IPowerNotify *)this;
        AddRef();
        return STATUS_SUCCESS;
    }
    *ppv = NULL;
    return STATUS_NOINTERFACE;
}

/* ---------------- PortCls Topology Filter (Exposes "B2B Master" Line-In Endpoint) ---------------- */

static PCPIN_DESCRIPTOR g_topo_pins[] = {
    /* Pin 0: Physical Line-In Virtual Input */
    {
        0, 0, 0,
        NULL,
        {
            0, NULL, 0, NULL,
            SIZEOF_ARRAY(g_b2b_bridge_ranges), g_b2b_bridge_ranges,
            KSPIN_DATAFLOW_IN,
            KSPIN_COMMUNICATION_NONE,
            &KSNODETYPE_LINE_CONNECTOR,
            NULL,
            0
        }
    },
    /* Pin 1: Bridge Out -> WaveRT Pin 1 */
    {
        0, 0, 0,
        NULL,
        {
            0, NULL, 0, NULL,
            SIZEOF_ARRAY(g_b2b_bridge_ranges), g_b2b_bridge_ranges,
            KSPIN_DATAFLOW_OUT,
            KSPIN_COMMUNICATION_NONE,
            &KSCATEGORY_AUDIO,
            NULL,
            0
        }
    }
};

static PCCONNECTION_DESCRIPTOR g_topo_connections[] = {
    { PCFILTER_NODE, 0, PCFILTER_NODE, 1 }
};

static PCFILTER_DESCRIPTOR g_topo_filter_desc = {
    0, NULL,
    sizeof(PCPIN_DESCRIPTOR), SIZEOF_ARRAY(g_topo_pins), g_topo_pins,
    sizeof(PCNODE_DESCRIPTOR), 0, NULL,
    SIZEOF_ARRAY(g_topo_connections), g_topo_connections,
    0, NULL
};

class CB2BMiniportTopology : public IMiniportTopology, public CUnknown {
public:
    DECLARE_STD_UNKNOWN();
    DEFINE_STD_CONSTRUCTOR(CB2BMiniportTopology);

    STDMETHODIMP Init(
        _In_ PUNKNOWN unknown_adapter,
        _In_ PRESOURCELIST resource_list,
        _In_ PPORTTOPOLOGY port
    ) override {
        UNREFERENCED_PARAMETER(unknown_adapter);
        UNREFERENCED_PARAMETER(resource_list);
        UNREFERENCED_PARAMETER(port);
        return STATUS_SUCCESS;
    }

    STDMETHODIMP GetDescription(_Out_ PPCFILTER_DESCRIPTOR *desc) override {
        if (!desc) return STATUS_INVALID_PARAMETER;
        *desc = &g_topo_filter_desc;
        return STATUS_SUCCESS;
    }

    STDMETHODIMP DataRangeIntersection(
        _In_ ULONG pin_id, _In_ PKSDATARANGE client_range, _In_ PKSDATARANGE my_range,
        _In_ ULONG output_buf_len, _Out_opt_ PVOID result_format, _Out_ PULONG result_len
    ) override {
        UNREFERENCED_PARAMETER(pin_id); UNREFERENCED_PARAMETER(client_range);
        UNREFERENCED_PARAMETER(my_range); UNREFERENCED_PARAMETER(output_buf_len);
        UNREFERENCED_PARAMETER(result_format); UNREFERENCED_PARAMETER(result_len);
        return STATUS_NOT_IMPLEMENTED;
    }
};

STDMETHODIMP CB2BMiniportTopology::NonDelegatingQueryInterface(REFIID riid, PVOID *ppv) {
    if (IsEqualGUIDAligned(riid, IID_IUnknown) ||
        IsEqualGUIDAligned(riid, IID_IMiniport) ||
        IsEqualGUIDAligned(riid, IID_IMiniportTopology)) {
        *ppv = (PVOID)(IMiniportTopology *)this;
        AddRef();
        return STATUS_SUCCESS;
    }
    *ppv = NULL;
    return STATUS_NOINTERFACE;
}

/* ---------------- Control Device IRP Handlers (Chained with PortCls!) ---------------- */

static NTSTATUS B2BControlDeviceIoControl(PDEVICE_OBJECT dev_obj, PIRP irp) {
    if (dev_obj != g_control_device) {
        return g_pc_device_control ? g_pc_device_control(dev_obj, irp) : STATUS_INVALID_DEVICE_REQUEST;
    }

    PIO_STACK_LOCATION stack = IoGetCurrentIrpStackLocation(irp);
    NTSTATUS status = STATUS_SUCCESS;
    ULONG_PTR info = 0;

    switch (stack->Parameters.DeviceIoControl.IoControlCode) {
        case IOCTL_B2B_WRITE_AUDIO_FRAMES: {
            ULONG in_bytes = stack->Parameters.DeviceIoControl.InputBufferLength;
            ULONG frame_bytes = B2B_WIN_CHANNELS * sizeof(UINT32);
            if (!irp->AssociatedIrp.SystemBuffer || in_bytes < frame_bytes || (in_bytes % frame_bytes) != 0) {
                status = STATUS_INVALID_PARAMETER;
                break;
            }
            ULONG num_frames = in_bytes / frame_bytes;
            if (num_frames > 4096) {
                status = STATUS_INVALID_BUFFER_SIZE;
                break;
            }
            ULONG written = B2BRingWrite((const UINT32 *)irp->AssociatedIrp.SystemBuffer, num_frames);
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

static NTSTATUS B2BControlCreate(PDEVICE_OBJECT dev_obj, PIRP irp) {
    if (dev_obj != g_control_device) {
        return g_pc_create ? g_pc_create(dev_obj, irp) : STATUS_SUCCESS;
    }
    irp->IoStatus.Status = STATUS_SUCCESS;
    irp->IoStatus.Information = 0;
    IoCompleteRequest(irp, IO_NO_INCREMENT);
    return STATUS_SUCCESS;
}

static NTSTATUS B2BControlCleanup(PDEVICE_OBJECT dev_obj, PIRP irp) {
    if (dev_obj != g_control_device) {
        return g_pc_cleanup ? g_pc_cleanup(dev_obj, irp) : STATUS_SUCCESS;
    }
    irp->IoStatus.Status = STATUS_SUCCESS;
    irp->IoStatus.Information = 0;
    IoCompleteRequest(irp, IO_NO_INCREMENT);
    return STATUS_SUCCESS;
}

static NTSTATUS B2BControlClose(PDEVICE_OBJECT dev_obj, PIRP irp) {
    if (dev_obj != g_control_device) {
        return g_pc_close ? g_pc_close(dev_obj, irp) : STATUS_SUCCESS;
    }
    irp->IoStatus.Status = STATUS_SUCCESS;
    irp->IoStatus.Information = 0;
    IoCompleteRequest(irp, IO_NO_INCREMENT);
    return STATUS_SUCCESS;
}

/* ---------------- PortCls Adapter Start / Add / Unload / Entry ---------------- */

static NTSTATUS B2BStartDevice(
    PDEVICE_OBJECT device_object,
    PIRP irp,
    PRESOURCELIST resource_list
) {
    UNREFERENCED_PARAMETER(irp);
    PPORT wave_port = NULL;
    PPORT topo_port = NULL;
    CB2BMiniportWaveRT *wave_miniport = NULL;
    CB2BMiniportTopology *topo_miniport = NULL;
    NTSTATUS status;

    /* 1. Create & register WaveRT capture subdevice */
    status = PcNewPort(&wave_port, CLSID_PortWaveRT);
    if (!NT_SUCCESS(status)) goto cleanup;
    wave_miniport = new (NonPagedPoolNx, B2B_POOL_TAG) CB2BMiniportWaveRT(NULL);
    if (!wave_miniport) { status = STATUS_INSUFFICIENT_RESOURCES; goto cleanup; }
    wave_miniport->AddRef();
    status = wave_port->Init(device_object, irp, (PMINIPORT)wave_miniport, NULL, resource_list);
    if (!NT_SUCCESS(status)) goto cleanup;
    status = PcRegisterSubdevice(device_object, L"Wave", wave_port);
    if (!NT_SUCCESS(status)) goto cleanup;

    /* Register IPowerNotify on WaveRT miniport so D3->D0 wake resets stale buffers */
    (void)PcRegisterAdapterPowerManagement((PUNKNOWN)(IPowerNotify *)wave_miniport, device_object);

    /* 2. Create & register Topology subdevice */
    status = PcNewPort(&topo_port, CLSID_PortTopology);
    if (!NT_SUCCESS(status)) goto cleanup;
    topo_miniport = new (NonPagedPoolNx, B2B_POOL_TAG) CB2BMiniportTopology(NULL);
    if (!topo_miniport) { status = STATUS_INSUFFICIENT_RESOURCES; goto cleanup; }
    topo_miniport->AddRef();
    status = topo_port->Init(device_object, irp, (PMINIPORT)topo_miniport, NULL, resource_list);
    if (!NT_SUCCESS(status)) goto cleanup;
    status = PcRegisterSubdevice(device_object, L"Topology", topo_port);
    if (!NT_SUCCESS(status)) goto cleanup;

    /* 3. Connect Topology Pin 1 -> WaveRT Pin 1 so Windows Audio Engine exposes "B2B Master" */
    status = PcRegisterPhysicalConnection(
        device_object,
        (PUNKNOWN)topo_port,
        1,
        (PUNKNOWN)wave_port,
        1
    );

cleanup:
    if (topo_miniport) topo_miniport->Release();
    if (topo_port) topo_port->Release();
    if (wave_miniport) wave_miniport->Release();
    if (wave_port) wave_port->Release();
    return status;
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
    if (g_control_device) {
        UNICODE_STRING sym_link;
        RtlInitUnicodeString(&sym_link, B2B_WIN_DEVICE_DOS_NAME);
        IoDeleteSymbolicLink(&sym_link);
        IoDeleteDevice(g_control_device);
        g_control_device = NULL;
    }
    if (g_pc_unload) {
        g_pc_unload(driver_object);
    }
}

extern "C" NTSTATUS DriverEntry(PDRIVER_OBJECT driver_object, PUNICODE_STRING registry_path) {
    B2BRingInit();

    NTSTATUS status = PcInitializeAdapterDriver(driver_object, registry_path, B2BAddDevice);
    if (!NT_SUCCESS(status)) {
        return status;
    }

    /* Save PortCls dispatch pointers BEFORE wrapping so WaveRT/Topology KS IRPs chain intact */
    g_pc_create = driver_object->MajorFunction[IRP_MJ_CREATE];
    g_pc_cleanup = driver_object->MajorFunction[IRP_MJ_CLEANUP];
    g_pc_close = driver_object->MajorFunction[IRP_MJ_CLOSE];
    g_pc_device_control = driver_object->MajorFunction[IRP_MJ_DEVICE_CONTROL];
    g_pc_unload = driver_object->DriverUnload;

    UNICODE_STRING dev_name;
    UNICODE_STRING sym_link;
    RtlInitUnicodeString(&dev_name, B2B_WIN_DEVICE_NT_NAME);
    RtlInitUnicodeString(&sym_link, B2B_WIN_DEVICE_DOS_NAME);

    status = IoCreateDeviceSecure(
        driver_object,
        0,
        &dev_name,
        FILE_DEVICE_B2B_AUDIO,
        FILE_DEVICE_SECURE_OPEN,
        FALSE,
        &B2B_CTRL_SDDL,
        &GUID_DEVCLASS_B2B_CTRL,
        &g_control_device
    );
    if (!NT_SUCCESS(status)) {
        return status;
    }

    status = IoCreateSymbolicLink(&sym_link, &dev_name);
    if (!NT_SUCCESS(status)) {
        IoDeleteDevice(g_control_device);
        g_control_device = NULL;
        return status;
    }
    g_control_device->Flags |= DO_BUFFERED_IO;
    g_control_device->Flags &= ~DO_DEVICE_INITIALIZING;

    driver_object->MajorFunction[IRP_MJ_CREATE] = B2BControlCreate;
    driver_object->MajorFunction[IRP_MJ_CLEANUP] = B2BControlCleanup;
    driver_object->MajorFunction[IRP_MJ_CLOSE] = B2BControlClose;
    driver_object->MajorFunction[IRP_MJ_DEVICE_CONTROL] = B2BControlDeviceIoControl;
    driver_object->DriverUnload = B2BDriverUnload;
    return STATUS_SUCCESS;
}

#endif /* _KERNEL_MODE */
