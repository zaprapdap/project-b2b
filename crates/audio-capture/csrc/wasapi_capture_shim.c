/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Native Windows WASAPI (shared mode + render loopback) enumeration & live capture shim. */

#ifdef _WIN32

#define COBJMACROS
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <objbase.h>
#include <mmreg.h>
#include <ks.h>
#include <ksmedia.h>
#include <mmdeviceapi.h>
#include <audioclient.h>
#include <avrt.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* File-local GUIDs/PROPERTYKEY avoid <initguid.h> duplicate-symbol clashes and ksguid.lib dependency. */
static const CLSID B2B_CLSID_MMDeviceEnumerator = {
    0xBCDE0395u, 0xE52Fu, 0x467Cu, {0x8Eu, 0x3Du, 0xC4u, 0x57u, 0x92u, 0x91u, 0x69u, 0x2Eu}
};
static const IID B2B_IID_IMMDeviceEnumerator = {
    0xA95664D2u, 0x9614u, 0x4F35u, {0xA7u, 0x46u, 0xDEu, 0x8Du, 0xB6u, 0x36u, 0x17u, 0xE6u}
};
static const IID B2B_IID_IAudioClient = {
    0x1CB9AD4Cu, 0xDBFAu, 0x4C32u, {0xB1u, 0x78u, 0xC2u, 0xF5u, 0x68u, 0xA7u, 0x03u, 0xB2u}
};
static const IID B2B_IID_IAudioCaptureClient = {
    0xC8ADBD64u, 0xE71Eu, 0x48A0u, {0xA4u, 0xDEu, 0x18u, 0x5Cu, 0x39u, 0x5Cu, 0xD3u, 0x17u}
};
static const GUID B2B_KSDATAFORMAT_SUBTYPE_IEEE_FLOAT = {
    0x00000003u, 0x0000u, 0x0010u, {0x80u, 0x00u, 0x00u, 0xAAu, 0x00u, 0x38u, 0x9Bu, 0x71u}
};
static const PROPERTYKEY B2B_PKEY_Device_FriendlyName = {
    {0xA45C254Eu, 0xDF1Cu, 0x4EFDu, {0x80u, 0x20u, 0x67u, 0xD1u, 0x46u, 0xA8u, 0x50u, 0xE0u}},
    14u
};

typedef struct B2BWasapiDevInfo {
    char id[256];
    char name[256];
    uint32_t sample_rate;
    uint16_t channels;
    uint8_t is_loopback;
    uint8_t is_default;
    uint8_t is_b2b_master;
} B2BWasapiDevInfo;

static void wide_to_utf8(const WCHAR *w, char *out, size_t cap) {
    if (!out || cap == 0) return;
    out[0] = '\0';
    if (!w) return;
    WideCharToMultiByte(CP_UTF8, 0, w, -1, out, (int)cap, NULL, NULL);
    out[cap - 1] = '\0';
}

static int str_contains_ci(const char *hay, const char *needle) {
    if (!hay || !needle) return 0;
    size_t nlen = strlen(needle);
    if (nlen == 0) return 1;
    for (const char *p = hay; *p; p++) {
        size_t i = 0;
        while (i < nlen && p[i]) {
            char a = p[i];
            char b = needle[i];
            if (a >= 'A' && a <= 'Z') a = (char)(a - 'A' + 'a');
            if (b >= 'A' && b <= 'Z') b = (char)(b - 'A' + 'a');
            if (a != b) break;
            i++;
        }
        if (i == nlen) return 1;
    }
    return 0;
}

static void collect_endpoints(
    IMMDeviceEnumerator *enm,
    EDataFlow flow,
    uint8_t is_loopback,
    B2BWasapiDevInfo *out,
    uint32_t max_out,
    uint32_t *count
) {
    WCHAR *def_id = NULL;
    IMMDevice *def_dev = NULL;
    if (SUCCEEDED(IMMDeviceEnumerator_GetDefaultAudioEndpoint(enm, flow, eConsole, &def_dev)) && def_dev) {
        IMMDevice_GetId(def_dev, &def_id);
        IMMDevice_Release(def_dev);
    }

    IMMDeviceCollection *col = NULL;
    if (FAILED(IMMDeviceEnumerator_EnumAudioEndpoints(enm, flow, DEVICE_STATE_ACTIVE, &col)) || !col) {
        if (def_id) CoTaskMemFree(def_id);
        return;
    }

    UINT n = 0;
    IMMDeviceCollection_GetCount(col, &n);
    for (UINT i = 0; i < n && *count < max_out; i++) {
        IMMDevice *dev = NULL;
        if (FAILED(IMMDeviceCollection_Item(col, i, &dev)) || !dev) continue;

        WCHAR *wid = NULL;
        IMMDevice_GetId(dev, &wid);
        char raw_id[220];
        wide_to_utf8(wid, raw_id, sizeof(raw_id));

        char friendly[220];
        friendly[0] = '\0';
        IPropertyStore *props = NULL;
        if (SUCCEEDED(IMMDevice_OpenPropertyStore(dev, STGM_READ, &props)) && props) {
            PROPVARIANT pv;
            PropVariantInit(&pv);
            if (SUCCEEDED(IPropertyStore_GetValue(props, &B2B_PKEY_Device_FriendlyName, &pv))) {
                if (pv.vt == VT_LPWSTR && pv.pwszVal) {
                    wide_to_utf8(pv.pwszVal, friendly, sizeof(friendly));
                }
                PropVariantClear(&pv);
            }
            IPropertyStore_Release(props);
        }
        if (friendly[0] == '\0') {
            snprintf(friendly, sizeof(friendly), "Windows Audio Device %u", i);
        }

        uint32_t sr = 48000;
        uint16_t ch = 2;
        IAudioClient *client = NULL;
        if (SUCCEEDED(IMMDevice_Activate(dev, &B2B_IID_IAudioClient, CLSCTX_ALL, NULL, (void **)&client)) && client) {
            WAVEFORMATEX *wfx = NULL;
            if (SUCCEEDED(IAudioClient_GetMixFormat(client, &wfx)) && wfx) {
                sr = wfx->nSamplesPerSec;
                ch = wfx->nChannels;
                CoTaskMemFree(wfx);
            }
            IAudioClient_Release(client);
        }

        B2BWasapiDevInfo *dst = &out[*count];
        memset(dst, 0, sizeof(*dst));
        if (is_loopback) {
            snprintf(dst->id, sizeof(dst->id), "wasapi:loopback:%s", raw_id);
            snprintf(dst->name, sizeof(dst->name), "%s (Loopback)", friendly);
        } else {
            snprintf(dst->id, sizeof(dst->id), "wasapi:capture:%s", raw_id);
            snprintf(dst->name, sizeof(dst->name), "%s", friendly);
        }
        dst->sample_rate = sr;
        dst->channels = ch;
        dst->is_loopback = is_loopback;
        dst->is_default = (def_id && wid && wcscmp(def_id, wid) == 0) ? 1 : 0;
        dst->is_b2b_master = (!is_loopback && str_contains_ci(friendly, "B2B Master")) ? 1 : 0;
        (*count)++;

        if (wid) CoTaskMemFree(wid);
        IMMDevice_Release(dev);
    }

    IMMDeviceCollection_Release(col);
    if (def_id) CoTaskMemFree(def_id);
}

uint32_t b2b_wasapi_enumerate_inputs(B2BWasapiDevInfo *out, uint32_t max_out) {
    if (!out || max_out == 0) return 0;
    CO_MTA_USAGE_COOKIE mta_cookie = NULL;
    int has_mta = SUCCEEDED(CoIncrementMTAUsage(&mta_cookie));

    IMMDeviceEnumerator *enm = NULL;
    uint32_t count = 0;
    HRESULT hr = CoCreateInstance(
        &B2B_CLSID_MMDeviceEnumerator, NULL, CLSCTX_ALL, &B2B_IID_IMMDeviceEnumerator, (void **)&enm
    );
    if (SUCCEEDED(hr) && enm) {
        collect_endpoints(enm, eCapture, 0, out, max_out, &count);
        collect_endpoints(enm, eRender, 1, out, max_out, &count);
        IMMDeviceEnumerator_Release(enm);
    }

    if (has_mta && mta_cookie) CoDecrementMTAUsage(mta_cookie);
    return count;
}

typedef struct B2BWasapiCapture {
    IMMDevice *device;
    IAudioClient *client;
    IAudioCaptureClient *capture;
    HANDLE event_handle;
    HANDLE mmcss_handle;
    DWORD mmcss_thread_id;
    int mmcss_attempted;
    CO_MTA_USAGE_COOKIE mta_cookie;
    int has_mta_cookie;
    uint32_t sample_rate;
    uint32_t channels;
    uint32_t bits_per_sample;
    int is_float;
    int is_loopback;
    /* Preallocated remainder buffer prevents discarding WASAPI frames when packet > caller buf */
    float *rem_buf;
    uint32_t rem_cap_frames;
    uint32_t rem_read;
    uint32_t rem_count;
} B2BWasapiCapture;

static void convert_wasapi_samples(
    const B2BWasapiCapture *cap,
    const BYTE *src_bytes,
    uint32_t frame_offset,
    uint32_t num_frames,
    DWORD flags,
    float *dst
) {
    uint32_t ch = cap->channels;
    size_t total_samples = (size_t)num_frames * ch;
    if ((flags & AUDCLNT_BUFFERFLAGS_SILENT) || !src_bytes) {
        memset(dst, 0, total_samples * sizeof(float));
    } else if (cap->is_float && cap->bits_per_sample == 32) {
        const float *fsrc = (const float *)src_bytes + (size_t)frame_offset * ch;
        memcpy(dst, fsrc, total_samples * sizeof(float));
    } else if (cap->bits_per_sample == 16) {
        const int16_t *s16 = (const int16_t *)src_bytes + (size_t)frame_offset * ch;
        for (size_t i = 0; i < total_samples; i++) {
            dst[i] = (float)s16[i] / 32768.0f;
        }
    } else if (cap->bits_per_sample == 32) {
        const int32_t *s32 = (const int32_t *)src_bytes + (size_t)frame_offset * ch;
        for (size_t i = 0; i < total_samples; i++) {
            dst[i] = (float)((double)s32[i] / 2147483648.0);
        }
    } else {
        memset(dst, 0, total_samples * sizeof(float));
    }
}

B2BWasapiCapture *b2b_wasapi_capture_open(
    const char *device_id,
    int prefer_loopback,
    uint32_t *out_sample_rate,
    uint32_t *out_channels,
    uint32_t *out_hresult
) {
    if (out_hresult) *out_hresult = 0;

    B2BWasapiCapture *cap = (B2BWasapiCapture *)calloc(1, sizeof(B2BWasapiCapture));
    if (!cap) return NULL;

    /* CoIncrementMTAUsage keeps the COM MTA alive across opener -> worker threads safely. */
    if (SUCCEEDED(CoIncrementMTAUsage(&cap->mta_cookie))) {
        cap->has_mta_cookie = 1;
    }

    IMMDeviceEnumerator *enm = NULL;
    HRESULT hr = CoCreateInstance(
        &B2B_CLSID_MMDeviceEnumerator, NULL, CLSCTX_ALL, &B2B_IID_IMMDeviceEnumerator, (void **)&enm
    );
    if (FAILED(hr) || !enm) goto fail;

    int is_loopback = prefer_loopback ? 1 : 0;
    const char *raw_id = NULL;
    if (device_id) {
        if (strncmp(device_id, "wasapi:loopback:", 16) == 0) {
            is_loopback = 1;
            raw_id = device_id + 16;
        } else if (strncmp(device_id, "wasapi:capture:", 15) == 0) {
            is_loopback = 0;
            raw_id = device_id + 15;
        } else if (strcmp(device_id, "wasapi:default-loopback") == 0) {
            is_loopback = 1;
        } else if (strcmp(device_id, "wasapi:default-capture") == 0 || strcmp(device_id, "default") == 0 || device_id[0] == '\0') {
            /* keep prefer_loopback */
        } else {
            raw_id = device_id;
        }
    }
    cap->is_loopback = is_loopback;

    if (raw_id && raw_id[0] != '\0') {
        WCHAR wid[256];
        MultiByteToWideChar(CP_UTF8, 0, raw_id, -1, wid, 256);
        hr = IMMDeviceEnumerator_GetDevice(enm, wid, &cap->device);
    } else {
        hr = IMMDeviceEnumerator_GetDefaultAudioEndpoint(
            enm, is_loopback ? eRender : eCapture, eConsole, &cap->device
        );
    }
    IMMDeviceEnumerator_Release(enm);
    if (FAILED(hr) || !cap->device) goto fail;

    hr = IMMDevice_Activate(cap->device, &B2B_IID_IAudioClient, CLSCTX_ALL, NULL, (void **)&cap->client);
    if (FAILED(hr) || !cap->client) goto fail;

    WAVEFORMATEX *wfx = NULL;
    hr = IAudioClient_GetMixFormat(cap->client, &wfx);
    if (FAILED(hr) || !wfx) goto fail;

    cap->sample_rate = wfx->nSamplesPerSec;
    cap->channels = wfx->nChannels > 0 ? wfx->nChannels : 2u;
    cap->bits_per_sample = wfx->wBitsPerSample;
    cap->is_float = (wfx->wFormatTag == WAVE_FORMAT_IEEE_FLOAT);
    if (wfx->wFormatTag == WAVE_FORMAT_EXTENSIBLE && wfx->cbSize >= 22) {
        WAVEFORMATEXTENSIBLE *ext = (WAVEFORMATEXTENSIBLE *)wfx;
        if (IsEqualGUID(&ext->SubFormat, &B2B_KSDATAFORMAT_SUBTYPE_IEEE_FLOAT)) {
            cap->is_float = 1;
        }
    }

    cap->rem_cap_frames = 4096u;
    cap->rem_buf = (float *)calloc((size_t)cap->rem_cap_frames * cap->channels, sizeof(float));
    if (!cap->rem_buf) {
        CoTaskMemFree(wfx);
        hr = E_OUTOFMEMORY;
        goto fail;
    }

    DWORD stream_flags = is_loopback ? AUDCLNT_STREAMFLAGS_LOOPBACK : AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
    REFERENCE_TIME hns_dur = 200000; /* 20 ms */
    hr = IAudioClient_Initialize(cap->client, AUDCLNT_SHAREMODE_SHARED, stream_flags, hns_dur, 0, wfx, NULL);
    CoTaskMemFree(wfx);
    if (FAILED(hr)) goto fail;

    if (!is_loopback) {
        cap->event_handle = CreateEventW(NULL, FALSE, FALSE, NULL);
        if (!cap->event_handle) {
            hr = HRESULT_FROM_WIN32(GetLastError());
            goto fail;
        }
        hr = IAudioClient_SetEventHandle(cap->client, cap->event_handle);
        if (FAILED(hr)) goto fail;
    }

    hr = IAudioClient_GetService(cap->client, &B2B_IID_IAudioCaptureClient, (void **)&cap->capture);
    if (FAILED(hr) || !cap->capture) goto fail;

    hr = IAudioClient_Start(cap->client);
    if (FAILED(hr)) goto fail;

    if (out_sample_rate) *out_sample_rate = cap->sample_rate;
    if (out_channels) *out_channels = cap->channels;
    return cap;

fail:
    if (out_hresult) *out_hresult = (uint32_t)hr;
    if (cap->capture) IAudioCaptureClient_Release(cap->capture);
    if (cap->client) IAudioClient_Release(cap->client);
    if (cap->device) IMMDevice_Release(cap->device);
    if (cap->event_handle) CloseHandle(cap->event_handle);
    if (cap->rem_buf) free(cap->rem_buf);
    if (cap->has_mta_cookie && cap->mta_cookie) CoDecrementMTAUsage(cap->mta_cookie);
    free(cap);
    return NULL;
}

/* Returns >= 0 frames read, -1 on error (raw HRESULT written to out_hresult). */
int32_t b2b_wasapi_capture_read(
    B2BWasapiCapture *cap,
    float *dst,
    uint32_t max_frames,
    uint32_t *out_hresult
) {
    if (!cap || !cap->capture || !dst || max_frames == 0) return 0;
    if (out_hresult) *out_hresult = 0;

    /* Lazily register MMCSS "Pro Audio" on the actual capture worker thread */
    if (!cap->mmcss_attempted) {
        DWORD task_idx = 0;
        cap->mmcss_attempted = 1;
        cap->mmcss_handle = AvSetMmThreadCharacteristicsW(L"Pro Audio", &task_idx);
        cap->mmcss_thread_id = GetCurrentThreadId();
    }

    uint32_t ch = cap->channels;
    if (cap->rem_count > 0) {
        uint32_t take = (cap->rem_count < max_frames) ? cap->rem_count : max_frames;
        memcpy(
            dst,
            cap->rem_buf + (size_t)cap->rem_read * ch,
            (size_t)take * ch * sizeof(float)
        );
        cap->rem_read += take;
        cap->rem_count -= take;
        if (cap->rem_count == 0) {
            cap->rem_read = 0;
        }
        return (int32_t)take;
    }

    UINT32 pkt_len = 0;
    HRESULT hr = IAudioCaptureClient_GetNextPacketSize(cap->capture, &pkt_len);
    if (FAILED(hr)) {
        if (out_hresult) *out_hresult = (uint32_t)hr;
        return -1;
    }
    if (pkt_len == 0) {
        if (cap->event_handle) {
            WaitForSingleObject(cap->event_handle, 20);
        } else {
            Sleep(5);
        }
        hr = IAudioCaptureClient_GetNextPacketSize(cap->capture, &pkt_len);
        if (FAILED(hr)) {
            if (out_hresult) *out_hresult = (uint32_t)hr;
            return -1;
        }
        if (pkt_len == 0) return 0;
    }

    BYTE *data = NULL;
    UINT32 num_frames = 0;
    DWORD flags = 0;
    hr = IAudioCaptureClient_GetBuffer(cap->capture, &data, &num_frames, &flags, NULL, NULL);
    if (FAILED(hr)) {
        if (out_hresult) *out_hresult = (uint32_t)hr;
        return -1;
    }

    uint32_t direct_frames = (num_frames < max_frames) ? num_frames : max_frames;
    convert_wasapi_samples(cap, data, 0u, direct_frames, flags, dst);

    if (num_frames > direct_frames) {
        uint32_t extra = num_frames - direct_frames;
        if (extra > cap->rem_cap_frames) {
            extra = cap->rem_cap_frames;
        }
        convert_wasapi_samples(cap, data, direct_frames, extra, flags, cap->rem_buf);
        cap->rem_read = 0;
        cap->rem_count = extra;
    }

    IAudioCaptureClient_ReleaseBuffer(cap->capture, num_frames);
    return (int32_t)direct_frames;
}

void b2b_wasapi_capture_close(B2BWasapiCapture *cap) {
    if (!cap) return;
    if (cap->client) IAudioClient_Stop(cap->client);
    if (cap->mmcss_handle && GetCurrentThreadId() == cap->mmcss_thread_id) {
        AvRevertMmThreadCharacteristics(cap->mmcss_handle);
    }
    if (cap->capture) IAudioCaptureClient_Release(cap->capture);
    if (cap->client) IAudioClient_Release(cap->client);
    if (cap->device) IMMDevice_Release(cap->device);
    if (cap->event_handle) CloseHandle(cap->event_handle);
    if (cap->rem_buf) free(cap->rem_buf);
    if (cap->has_mta_cookie && cap->mta_cookie) CoDecrementMTAUsage(cap->mta_cookie);
    free(cap);
}

#endif /* _WIN32 */
