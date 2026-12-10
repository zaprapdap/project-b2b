/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Native macOS Core Audio AUHAL live stereo monitoring playback shim (lock-free SPSC ring). */

#ifdef __APPLE__

#include <AudioToolbox/AudioToolbox.h>
#include <AudioUnit/AudioUnit.h>
#include <CoreAudio/CoreAudio.h>
#include <CoreFoundation/CoreFoundation.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define B2B_CA_PLAY_RING_FRAMES 2048u
#define B2B_CA_PLAY_RING_MASK   (B2B_CA_PLAY_RING_FRAMES - 1u)
#define B2B_CA_PLAY_TARGET_FILL 1024u /* ~21.3 ms @ 48 kHz */

typedef struct B2BCaPlayback {
    AudioUnit unit;
    uint32_t sample_rate;
    int started;
    _Atomic uint64_t write_frame;
    _Atomic uint64_t read_frame;
    float ring[B2B_CA_PLAY_RING_FRAMES * 2];
} B2BCaPlayback;

static OSStatus ca_render_callback(
    void *in_ref_con,
    AudioUnitRenderActionFlags *io_action_flags,
    const AudioTimeStamp *in_time_stamp,
    UInt32 in_bus_number,
    UInt32 in_number_frames,
    AudioBufferList *io_data
) {
    (void)io_action_flags;
    (void)in_time_stamp;
    (void)in_bus_number;
    B2BCaPlayback *pb = (B2BCaPlayback *)in_ref_con;
    if (!io_data || io_data->mNumberBuffers == 0 || !io_data->mBuffers[0].mData) {
        return noErr;
    }
    float *out = (float *)io_data->mBuffers[0].mData;
    uint32_t max_buf_frames = io_data->mBuffers[0].mDataByteSize / (2u * (uint32_t)sizeof(float));
    uint32_t req = (in_number_frames < max_buf_frames) ? in_number_frames : max_buf_frames;
    if (!pb || req == 0) {
        memset(out, 0, (size_t)req * 2u * sizeof(float));
        return noErr;
    }

    uint64_t r = atomic_load_explicit(&pb->read_frame, memory_order_relaxed);
    uint64_t w = atomic_load_explicit(&pb->write_frame, memory_order_acquire);
    uint64_t avail = (w >= r) ? (w - r) : 0u;
    uint32_t to_read = (avail < req) ? (uint32_t)avail : req;

    for (uint32_t i = 0; i < to_read; i++) {
        uint32_t slot = (uint32_t)((r + i) & B2B_CA_PLAY_RING_MASK);
        out[i * 2u]      = pb->ring[slot * 2u];
        out[i * 2u + 1u] = pb->ring[slot * 2u + 1u];
    }
    if (to_read < req) {
        memset(out + (size_t)to_read * 2u, 0, (size_t)(req - to_read) * 2u * sizeof(float));
    }
    atomic_store_explicit(&pb->read_frame, r + to_read, memory_order_release);
    return noErr;
}

static AudioDeviceID resolve_output_device(const char *uid_str) {
    AudioDeviceID dev = kAudioObjectUnknown;
    if (uid_str && uid_str[0] != '\0' && strcmp(uid_str, "default") != 0) {
        CFStringRef cf_uid = CFStringCreateWithCString(NULL, uid_str, kCFStringEncodingUTF8);
        if (cf_uid) {
            AudioObjectPropertyAddress addr = {
                kAudioHardwarePropertyTranslateUIDToDevice,
                kAudioObjectPropertyScopeGlobal,
                0u
            };
            UInt32 sz = (UInt32)sizeof(AudioDeviceID);
            if (AudioObjectGetPropertyData(
                    kAudioObjectSystemObject,
                    &addr,
                    (UInt32)sizeof(CFStringRef),
                    &cf_uid,
                    &sz,
                    &dev
                ) != noErr) {
                dev = kAudioObjectUnknown;
            }
            CFRelease(cf_uid);
        }
    }
    if (dev == kAudioObjectUnknown) {
        AudioObjectPropertyAddress addr = {
            kAudioHardwarePropertyDefaultOutputDevice,
            kAudioObjectPropertyScopeGlobal,
            0u
        };
        UInt32 sz = (UInt32)sizeof(AudioDeviceID);
        if (AudioObjectGetPropertyData(kAudioObjectSystemObject, &addr, 0, NULL, &sz, &dev) != noErr) {
            return kAudioObjectUnknown;
        }
    }
    return dev;
}

B2BCaPlayback *b2b_ca_playback_open(
    const char *device_uid,
    uint32_t requested_rate,
    uint32_t *out_sample_rate,
    int32_t *out_status
) {
    if (out_status) *out_status = 0;
    AudioDeviceID dev = resolve_output_device(device_uid);
    if (dev == kAudioObjectUnknown) {
        if (out_status) *out_status = kAudioHardwareBadDeviceError;
        return NULL;
    }

    AudioComponentDescription desc;
    memset(&desc, 0, sizeof(desc));
    desc.componentType = kAudioUnitType_Output;
    desc.componentSubType = kAudioUnitSubType_HALOutput;
    desc.componentManufacturer = kAudioUnitManufacturer_Apple;
    AudioComponent comp = AudioComponentFindNext(NULL, &desc);
    if (!comp) {
        if (out_status) *out_status = -1;
        return NULL;
    }

    B2BCaPlayback *pb = (B2BCaPlayback *)calloc(1, sizeof(B2BCaPlayback));
    if (!pb) return NULL;

    OSStatus st = AudioComponentInstanceNew(comp, &pb->unit);
    if (st != noErr || !pb->unit) goto fail;

    st = AudioUnitSetProperty(
        pb->unit, kAudioOutputUnitProperty_CurrentDevice, kAudioUnitScope_Global, 0, &dev, sizeof(dev)
    );
    if (st != noErr) goto fail;

    AudioStreamBasicDescription hw_fmt;
    UInt32 fmt_sz = (UInt32)sizeof(hw_fmt);
    double sr = requested_rate > 0 ? (double)requested_rate : 48000.0;
    if (AudioUnitGetProperty(
            pb->unit, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Output, 0, &hw_fmt, &fmt_sz
        ) == noErr && hw_fmt.mSampleRate > 0.0) {
        sr = hw_fmt.mSampleRate;
    }

    AudioStreamBasicDescription client_fmt;
    memset(&client_fmt, 0, sizeof(client_fmt));
    client_fmt.mSampleRate = sr;
    client_fmt.mFormatID = kAudioFormatLinearPCM;
    client_fmt.mFormatFlags = kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked;
    client_fmt.mFramesPerPacket = 1;
    client_fmt.mChannelsPerFrame = 2;
    client_fmt.mBitsPerChannel = 32;
    client_fmt.mBytesPerFrame = 8;
    client_fmt.mBytesPerPacket = 8;

    st = AudioUnitSetProperty(
        pb->unit, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Input, 0, &client_fmt, sizeof(client_fmt)
    );
    if (st != noErr) goto fail;

    AURenderCallbackStruct cb;
    cb.inputProc = ca_render_callback;
    cb.inputProcRefCon = pb;
    st = AudioUnitSetProperty(
        pb->unit, kAudioUnitProperty_SetRenderCallback, kAudioUnitScope_Input, 0, &cb, sizeof(cb)
    );
    if (st != noErr) goto fail;

    st = AudioUnitInitialize(pb->unit);
    if (st != noErr) goto fail;

    st = AudioOutputUnitStart(pb->unit);
    if (st != noErr) goto fail;

    pb->started = 1;
    pb->sample_rate = (uint32_t)(sr + 0.5);
    if (out_sample_rate) *out_sample_rate = pb->sample_rate;
    return pb;

fail:
    if (out_status) *out_status = (int32_t)st;
    if (pb->unit) {
        AudioUnitUninitialize(pb->unit);
        AudioComponentInstanceDispose(pb->unit);
    }
    free(pb);
    return NULL;
}

int32_t b2b_ca_playback_write(B2BCaPlayback *pb, const float *stereo, uint32_t num_frames) {
    if (!pb || !stereo || num_frames == 0) return 0;
    uint32_t written_total = 0;
    for (int iter = 0; iter < 40 && written_total < num_frames; iter++) {
        uint64_t w = atomic_load_explicit(&pb->write_frame, memory_order_relaxed);
        uint64_t r = atomic_load_explicit(&pb->read_frame, memory_order_acquire);
        uint64_t used = (w >= r) ? (w - r) : 0u;
        uint64_t free_frames = (used < B2B_CA_PLAY_TARGET_FILL) ? (B2B_CA_PLAY_TARGET_FILL - used) : 0u;
        if (free_frames == 0) {
            usleep(1500);
            continue;
        }
        uint32_t rem = num_frames - written_total;
        uint32_t to_write = (rem < free_frames) ? rem : (uint32_t)free_frames;
        for (uint32_t i = 0; i < to_write; i++) {
            uint32_t slot = (uint32_t)((w + i) & B2B_CA_PLAY_RING_MASK);
            pb->ring[slot * 2u]      = stereo[(size_t)(written_total + i) * 2u];
            pb->ring[slot * 2u + 1u] = stereo[(size_t)(written_total + i) * 2u + 1u];
        }
        atomic_store_explicit(&pb->write_frame, w + to_write, memory_order_release);
        written_total += to_write;
    }
    return (int32_t)written_total;
}

void b2b_ca_playback_close(B2BCaPlayback *pb) {
    if (!pb) return;
    if (pb->unit) {
        if (pb->started) {
            AudioOutputUnitStop(pb->unit);
        }
        AudioUnitUninitialize(pb->unit);
        AudioComponentInstanceDispose(pb->unit);
    }
    free(pb);
}

#endif /* __APPLE__ */
