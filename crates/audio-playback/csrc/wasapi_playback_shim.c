/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Native Windows WASAPI output enumeration & event-driven shared-mode stereo playback shim. */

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

#ifndef AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
#define AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM 0x80000000u
#endif
#ifndef AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
#define AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY 0x08000000u
#endif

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
static const IID B2B_IID_IAudioRenderClient = {
    0xF294ACFCu, 0x3146u, 0x4483u, {0xA7u, 0xBFu, 0xADu, 0xDCu, 0xA7u, 0xC2u, 0x60u, 0xE2u}
};
static const GUID B2B_KSDATAFORMAT_SUBTYPE_IEEE_FLOAT = {
    0x00000003u, 0x0000u, 0x0010u, {0x80u, 0x00u, 0x00u, 0xAAu, 0x00u, 0x38u, 0x9Bu, 0x71u}
};
static const PROPERTYKEY B2B_PKEY_Device_FriendlyName = {
    {0xA45C254Eu, 0xDF1Cu, 0x4EFDu, {0x80u, 0x20u, 0x67u, 0xD1u, 0x46u, 0xA8u, 0x50u, 0xE0u}},
    14u
};

typedef struct B2BWasapiOutDevInfo {
    char id[256];
    char name[256];
    uint32_t sample_rate;
    uint16_t channels;
    uint8_t is_default;
} B2BWasapiOutDevInfo;

static void wide_to_utf8(const WCHAR *w, char *out, size_t cap) {
    if (!out || cap == 0) return;
    out[0] = '\0';
    if (!w) return;
    WideCharToMultiByte(CP_UTF8, 0, w, -1, out, (int)cap, NULL, NULL);
    out[cap - 1] = '\0';
}

uint32_t b2b_wasapi_enumerate_outputs(B2BWasapiOutDevInfo *out, uint32_t max_out) {
    if (!out || max_out == 0) return 0;
    CO_MTA_USAGE_COOKIE mta_cookie = NULL;
    int has_mta = SUCCEEDED(CoIncrementMTAUsage(&mta_cookie));

    IMMDeviceEnumerator *enm = NULL;
    uint32_t count = 0;
    if (SUCCEEDED(CoCreateInstance(
            &B2B_CLSID_MMDeviceEnumerator, NULL, CLSCTX_ALL, &B2B_IID_IMMDeviceEnumerator, (void **)&enm
        )) && enm) {
        WCHAR *def_id = NULL;
        IMMDevice *def_dev = NULL;
        if (SUCCEEDED(IMMDeviceEnumerator_GetDefaultAudioEndpoint(enm, eRender, eConsole, &def_dev)) && def_dev) {
            IMMDevice_GetId(def_dev, &def_id);
            IMMDevice_Release(def_dev);
        }

        IMMDeviceCollection *col = NULL;
        if (SUCCEEDED(IMMDeviceEnumerator_EnumAudioEndpoints(enm, eRender, DEVICE_STATE_ACTIVE, &col)) && col) {
            UINT n = 0;
            IMMDeviceCollection_GetCount(col, &n);
            for (UINT i = 0; i < n && count < max_out; i++) {
                IMMDevice *dev = NULL;
                if (FAILED(IMMDeviceCollection_Item(col, i, &dev)) || !dev) continue;

                WCHAR *wid = NULL;
                IMMDevice_GetId(dev, &wid);
                B2BWasapiOutDevInfo *dst = &out[count];
                memset(dst, 0, sizeof(*dst));
                wide_to_utf8(wid, dst->id, sizeof(dst->id));

                IPropertyStore *props = NULL;
                if (SUCCEEDED(IMMDevice_OpenPropertyStore(dev, STGM_READ, &props)) && props) {
                    PROPVARIANT pv;
                    PropVariantInit(&pv);
                    if (SUCCEEDED(IPropertyStore_GetValue(props, &B2B_PKEY_Device_FriendlyName, &pv))) {
                        if (pv.vt == VT_LPWSTR && pv.pwszVal) {
                            wide_to_utf8(pv.pwszVal, dst->name, sizeof(dst->name));
                        }
                        PropVariantClear(&pv);
                    }
                    IPropertyStore_Release(props);
                }
                if (dst->name[0] == '\0') {
                    snprintf(dst->name, sizeof(dst->name), "Windows Audio Output %u", i);
                }

                dst->sample_rate = 48000;
                dst->channels = 2;
                IAudioClient *client = NULL;
                if (SUCCEEDED(IMMDevice_Activate(dev, &B2B_IID_IAudioClient, CLSCTX_ALL, NULL, (void **)&client)) && client) {
                    WAVEFORMATEX *wfx = NULL;
                    if (SUCCEEDED(IAudioClient_GetMixFormat(client, &wfx)) && wfx) {
                        dst->sample_rate = wfx->nSamplesPerSec;
                        dst->channels = wfx->nChannels;
                        CoTaskMemFree(wfx);
                    }
                    IAudioClient_Release(client);
                }
                dst->is_default = (def_id && wid && wcscmp(def_id, wid) == 0) ? 1 : 0;
                count++;

                if (wid) CoTaskMemFree(wid);
                IMMDevice_Release(dev);
            }
            IMMDeviceCollection_Release(col);
        }
        if (def_id) CoTaskMemFree(def_id);
        IMMDeviceEnumerator_Release(enm);
    }

    if (has_mta && mta_cookie) CoDecrementMTAUsage(mta_cookie);
    return count;
}

typedef struct B2BWasapiPlayback {
    IMMDevice *device;
    IAudioClient *client;
    IAudioRenderClient *render;
    HANDLE event_handle;
    HANDLE mmcss_handle;
    DWORD mmcss_thread_id;
    int mmcss_attempted;
    CO_MTA_USAGE_COOKIE mta_cookie;
    int has_mta_cookie;
    uint32_t sample_rate;
    uint32_t channels;
    uint32_t bits_per_sample;
    uint32_t buffer_frames;
    int is_float;
} B2BWasapiPlayback;

B2BWasapiPlayback *b2b_wasapi_playback_open(
    const char *device_id,
    uint32_t requested_rate,
    uint32_t *out_sample_rate,
    uint32_t *out_hresult
) {
    if (out_hresult) *out_hresult = 0;

    B2BWasapiPlayback *pb = (B2BWasapiPlayback *)calloc(1, sizeof(B2BWasapiPlayback));
    if (!pb) return NULL;

    /* CoIncrementMTAUsage keeps the COM MTA alive across opener -> worker threads safely. */
    if (SUCCEEDED(CoIncrementMTAUsage(&pb->mta_cookie))) {
        pb->has_mta_cookie = 1;
    }

    IMMDeviceEnumerator *enm = NULL;
    HRESULT hr = CoCreateInstance(
        &B2B_CLSID_MMDeviceEnumerator, NULL, CLSCTX_ALL, &B2B_IID_IMMDeviceEnumerator, (void **)&enm
    );
    if (FAILED(hr) || !enm) goto fail;

    if (device_id && device_id[0] != '\0' && strcmp(device_id, "default") != 0) {
        WCHAR wid[256];
        MultiByteToWideChar(CP_UTF8, 0, device_id, -1, wid, 256);
        hr = IMMDeviceEnumerator_GetDevice(enm, wid, &pb->device);
    } else {
        hr = IMMDeviceEnumerator_GetDefaultAudioEndpoint(enm, eRender, eConsole, &pb->device);
    }
    IMMDeviceEnumerator_Release(enm);
    if (FAILED(hr) || !pb->device) goto fail;

    hr = IMMDevice_Activate(pb->device, &B2B_IID_IAudioClient, CLSCTX_ALL, NULL, (void **)&pb->client);
    if (FAILED(hr) || !pb->client) goto fail;

    /* Prefer canonical 48 kHz stereo float32 with Windows AUTOCONVERTPCM; fall back to native mix format */
    WAVEFORMATEXTENSIBLE req_fmt;
    memset(&req_fmt, 0, sizeof(req_fmt));
    req_fmt.Format.wFormatTag = WAVE_FORMAT_EXTENSIBLE;
    req_fmt.Format.nChannels = 2;
    req_fmt.Format.nSamplesPerSec = requested_rate > 0 ? requested_rate : 48000;
    req_fmt.Format.wBitsPerSample = 32;
    req_fmt.Format.nBlockAlign = 8;
    req_fmt.Format.nAvgBytesPerSec = req_fmt.Format.nSamplesPerSec * 8;
    req_fmt.Format.cbSize = 22;
    req_fmt.Samples.wValidBitsPerSample = 32;
    req_fmt.dwChannelMask = SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT;
    req_fmt.SubFormat = B2B_KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;

    DWORD flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    REFERENCE_TIME dur = 200000; /* 20 ms */
    hr = IAudioClient_Initialize(pb->client, AUDCLNT_SHAREMODE_SHARED, flags, dur, 0, &req_fmt.Format, NULL);
    if (SUCCEEDED(hr)) {
        pb->sample_rate = req_fmt.Format.nSamplesPerSec;
        pb->channels = 2;
        pb->bits_per_sample = 32;
        pb->is_float = 1;
    } else {
        WAVEFORMATEX *wfx = NULL;
        hr = IAudioClient_GetMixFormat(pb->client, &wfx);
        if (FAILED(hr) || !wfx) goto fail;
        pb->sample_rate = wfx->nSamplesPerSec;
        pb->channels = wfx->nChannels > 0 ? wfx->nChannels : 2u;
        pb->bits_per_sample = wfx->wBitsPerSample;
        pb->is_float = (wfx->wFormatTag == WAVE_FORMAT_IEEE_FLOAT);
        if (wfx->wFormatTag == WAVE_FORMAT_EXTENSIBLE && wfx->cbSize >= 22) {
            WAVEFORMATEXTENSIBLE *ext = (WAVEFORMATEXTENSIBLE *)wfx;
            if (IsEqualGUID(&ext->SubFormat, &B2B_KSDATAFORMAT_SUBTYPE_IEEE_FLOAT)) {
                pb->is_float = 1;
            }
        }
        hr = IAudioClient_Initialize(
            pb->client, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, dur, 0, wfx, NULL
        );
        CoTaskMemFree(wfx);
        if (FAILED(hr)) goto fail;
    }

    pb->event_handle = CreateEventW(NULL, FALSE, FALSE, NULL);
    if (!pb->event_handle) {
        hr = HRESULT_FROM_WIN32(GetLastError());
        goto fail;
    }
    hr = IAudioClient_SetEventHandle(pb->client, pb->event_handle);
    if (FAILED(hr)) goto fail;

    hr = IAudioClient_GetBufferSize(pb->client, &pb->buffer_frames);
    if (FAILED(hr)) goto fail;

    hr = IAudioClient_GetService(pb->client, &B2B_IID_IAudioRenderClient, (void **)&pb->render);
    if (FAILED(hr) || !pb->render) goto fail;

    hr = IAudioClient_Start(pb->client);
    if (FAILED(hr)) goto fail;

    if (out_sample_rate) *out_sample_rate = pb->sample_rate;
    return pb;

fail:
    if (out_hresult) *out_hresult = (uint32_t)hr;
    if (pb->render) IAudioRenderClient_Release(pb->render);
    if (pb->client) IAudioClient_Release(pb->client);
    if (pb->device) IMMDevice_Release(pb->device);
    if (pb->event_handle) CloseHandle(pb->event_handle);
    if (pb->has_mta_cookie && pb->mta_cookie) CoDecrementMTAUsage(pb->mta_cookie);
    free(pb);
    return NULL;
}

int32_t b2b_wasapi_playback_write(
    B2BWasapiPlayback *pb,
    const float *stereo,
    uint32_t num_frames,
    uint32_t *out_hresult
) {
    if (!pb || !pb->client || !pb->render || !stereo || num_frames == 0) return 0;
    if (out_hresult) *out_hresult = 0;

    /* Lazily register MMCSS "Pro Audio" on the actual playback worker thread */
    if (!pb->mmcss_attempted) {
        DWORD task_idx = 0;
        pb->mmcss_attempted = 1;
        pb->mmcss_handle = AvSetMmThreadCharacteristicsW(L"Pro Audio", &task_idx);
        pb->mmcss_thread_id = GetCurrentThreadId();
    }

    uint32_t written = 0;
    for (int iter = 0; iter < 15 && written < num_frames; iter++) {
        UINT32 padding = 0;
        HRESULT hr = IAudioClient_GetCurrentPadding(pb->client, &padding);
        if (FAILED(hr)) {
            if (out_hresult) *out_hresult = (uint32_t)hr;
            return -1;
        }
        uint32_t avail = (pb->buffer_frames > padding) ? (pb->buffer_frames - padding) : 0;
        if (avail == 0) {
            WaitForSingleObject(pb->event_handle, 20);
            continue;
        }
        uint32_t rem = num_frames - written;
        uint32_t chunk = (rem < avail) ? rem : avail;

        BYTE *dst = NULL;
        hr = IAudioRenderClient_GetBuffer(pb->render, chunk, &dst);
        if (FAILED(hr) || !dst) {
            if (out_hresult) *out_hresult = (uint32_t)hr;
            return -1;
        }

        uint32_t ch = pb->channels;
        if (pb->is_float && pb->bits_per_sample == 32 && ch == 2) {
            memcpy(dst, stereo + (size_t)written * 2u, (size_t)chunk * 2u * sizeof(float));
        } else if (pb->is_float && pb->bits_per_sample == 32) {
            float *fout = (float *)dst;
            memset(fout, 0, (size_t)chunk * ch * sizeof(float));
            for (uint32_t f = 0; f < chunk; f++) {
                fout[(size_t)f * ch] = stereo[(size_t)(written + f) * 2u];
                if (ch > 1) fout[(size_t)f * ch + 1u] = stereo[(size_t)(written + f) * 2u + 1u];
            }
        } else if (pb->bits_per_sample == 16) {
            int16_t *sout = (int16_t *)dst;
            memset(sout, 0, (size_t)chunk * ch * sizeof(int16_t));
            for (uint32_t f = 0; f < chunk; f++) {
                float l = stereo[(size_t)(written + f) * 2u];
                float r = stereo[(size_t)(written + f) * 2u + 1u];
                if (l > 1.0f) l = 1.0f; else if (l < -1.0f) l = -1.0f;
                if (r > 1.0f) r = 1.0f; else if (r < -1.0f) r = -1.0f;
                sout[(size_t)f * ch] = (int16_t)(l * 32767.0f);
                if (ch > 1) sout[(size_t)f * ch + 1u] = (int16_t)(r * 32767.0f);
            }
        } else if (pb->bits_per_sample == 32) {
            int32_t *iout = (int32_t *)dst;
            memset(iout, 0, (size_t)chunk * ch * sizeof(int32_t));
            for (uint32_t f = 0; f < chunk; f++) {
                double l = (double)stereo[(size_t)(written + f) * 2u];
                double r = (double)stereo[(size_t)(written + f) * 2u + 1u];
                if (l > 1.0) l = 1.0; else if (l < -1.0) l = -1.0;
                if (r > 1.0) r = 1.0; else if (r < -1.0) r = -1.0;
                iout[(size_t)f * ch] = (int32_t)(l * 2147483647.0);
                if (ch > 1) iout[(size_t)f * ch + 1u] = (int32_t)(r * 2147483647.0);
            }
        } else {
            memset(dst, 0, (size_t)chunk * ch * (pb->bits_per_sample / 8u));
        }

        hr = IAudioRenderClient_ReleaseBuffer(pb->render, chunk, 0);
        if (FAILED(hr)) {
            if (out_hresult) *out_hresult = (uint32_t)hr;
            return -1;
        }
        written += chunk;
    }
    return (int32_t)written;
}

void b2b_wasapi_playback_close(B2BWasapiPlayback *pb) {
    if (!pb) return;
    if (pb->client) IAudioClient_Stop(pb->client);
    if (pb->mmcss_handle && GetCurrentThreadId() == pb->mmcss_thread_id) {
        AvRevertMmThreadCharacteristics(pb->mmcss_handle);
    }
    if (pb->render) IAudioRenderClient_Release(pb->render);
    if (pb->client) IAudioClient_Release(pb->client);
    if (pb->device) IMMDevice_Release(pb->device);
    if (pb->event_handle) CloseHandle(pb->event_handle);
    if (pb->has_mta_cookie && pb->mta_cookie) CoDecrementMTAUsage(pb->mta_cookie);
    free(pb);
}

#endif /* _WIN32 */
