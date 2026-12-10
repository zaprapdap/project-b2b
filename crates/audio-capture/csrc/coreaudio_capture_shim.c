/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Native macOS Core Audio AUHAL live input capture shim (lock-free SPSC ring, zero RT alloc). */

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

#define B2B_CA_RING_FRAMES 32768u
#define B2B_CA_RING_MASK   (B2B_CA_RING_FRAMES - 1u)
#define B2B_CA_MAX_CH      8u
#define B2B_CA_MAX_IO_FRM  4096u

typedef struct B2BCaCapture {
    AudioUnit unit;
    AudioDeviceID device_id;
    uint32_t sample_rate;
    uint32_t channels;
    int started;
    _Atomic int disconnected;

    /* Preallocated render scratch buffer for RT AudioUnitRender (zero RT heap alloc) */
    float *io_scratch;
    uint32_t io_scratch_frames;

    /* Lock-free SPSC interleaved float ring */
    _Atomic uint64_t write_frame;
    _Atomic uint64_t read_frame;
    float *ring;
} B2BCaCapture;

static OSStatus ca_input_callback(
    void *in_ref_con,
    AudioUnitRenderActionFlags *io_action_flags,
    const AudioTimeStamp *in_time_stamp,
    UInt32 in_bus_number,
    UInt32 in_number_frames,
    AudioBufferList *io_data
) {
    (void)io_data;
    B2BCaCapture *cap = (B2BCaCapture *)in_ref_con;
    if (!cap || !cap->unit || !cap->io_scratch || !cap->ring) {
        return noErr;
    }
    if (in_number_frames == 0 || in_number_frames > cap->io_scratch_frames) {
        return noErr;
    }

    AudioBufferList abl;
    abl.mNumberBuffers = 1;
    abl.mBuffers[0].mNumberChannels = cap->channels;
    abl.mBuffers[0].mDataByteSize = in_number_frames * cap->channels * (UInt32)sizeof(float);
    abl.mBuffers[0].mData = cap->io_scratch;

    OSStatus st = AudioUnitRender(
        cap->unit,
        io_action_flags,
        in_time_stamp,
        in_bus_number,
        in_number_frames,
        &abl
    );
    if (st != noErr) {
        if (st == kAudioHardwareBadDeviceError || st == kAudioHardwareNotRunningError) {
            atomic_store_explicit(&cap->disconnected, 1, memory_order_release);
        }
        return st;
    }

    uint64_t w = atomic_load_explicit(&cap->write_frame, memory_order_relaxed);
    uint64_t r = atomic_load_explicit(&cap->read_frame, memory_order_acquire);
    uint64_t used = (w >= r) ? (w - r) : 0u;
    uint64_t free_frames = (used < B2B_CA_RING_FRAMES) ? (B2B_CA_RING_FRAMES - used) : 0u;
    uint32_t to_write = (in_number_frames < free_frames) ? in_number_frames : (uint32_t)free_frames;

    uint32_t ch = cap->channels;
    for (uint32_t i = 0; i < to_write; i++) {
        uint32_t slot = (uint32_t)((w + i) & B2B_CA_RING_MASK);
        memcpy(
            &cap->ring[(size_t)slot * ch],
            &cap->io_scratch[(size_t)i * ch],
            (size_t)ch * sizeof(float)
        );
    }
    atomic_store_explicit(&cap->write_frame, w + to_write, memory_order_release);
    return noErr;
}

static AudioDeviceID resolve_input_device(const char *uid_str) {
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
            kAudioHardwarePropertyDefaultInputDevice,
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

B2BCaCapture *b2b_ca_capture_open(
    const char *device_uid,
    uint32_t *out_sample_rate,
    uint32_t *out_channels,
    int32_t *out_status
) {
    if (out_status) *out_status = 0;
    AudioDeviceID dev = resolve_input_device(device_uid);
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

    B2BCaCapture *cap = (B2BCaCapture *)calloc(1, sizeof(B2BCaCapture));
    if (!cap) return NULL;
    cap->device_id = dev;

    OSStatus st = AudioComponentInstanceNew(comp, &cap->unit);
    if (st != noErr || !cap->unit) goto fail;

    UInt32 enable_io = 1;
    UInt32 disable_io = 0;
    st = AudioUnitSetProperty(
        cap->unit, kAudioOutputUnitProperty_EnableIO, kAudioUnitScope_Input, 1, &enable_io, sizeof(enable_io)
    );
    if (st != noErr) goto fail;
    st = AudioUnitSetProperty(
        cap->unit, kAudioOutputUnitProperty_EnableIO, kAudioUnitScope_Output, 0, &disable_io, sizeof(disable_io)
    );
    if (st != noErr) goto fail;

    st = AudioUnitSetProperty(
        cap->unit, kAudioOutputUnitProperty_CurrentDevice, kAudioUnitScope_Global, 0, &dev, sizeof(dev)
    );
    if (st != noErr) goto fail;

    AudioStreamBasicDescription hw_fmt;
    UInt32 fmt_sz = (UInt32)sizeof(hw_fmt);
    st = AudioUnitGetProperty(
        cap->unit, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Input, 1, &hw_fmt, &fmt_sz
    );
    if (st != noErr || hw_fmt.mChannelsPerFrame == 0) goto fail;

    uint32_t ch = hw_fmt.mChannelsPerFrame;
    if (ch > B2B_CA_MAX_CH) ch = B2B_CA_MAX_CH;
    double sr = hw_fmt.mSampleRate > 0.0 ? hw_fmt.mSampleRate : 48000.0;

    AudioStreamBasicDescription client_fmt;
    memset(&client_fmt, 0, sizeof(client_fmt));
    client_fmt.mSampleRate = sr;
    client_fmt.mFormatID = kAudioFormatLinearPCM;
    client_fmt.mFormatFlags = kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked;
    client_fmt.mFramesPerPacket = 1;
    client_fmt.mChannelsPerFrame = ch;
    client_fmt.mBitsPerChannel = 32;
    client_fmt.mBytesPerFrame = ch * (UInt32)sizeof(float);
    client_fmt.mBytesPerPacket = client_fmt.mBytesPerFrame;

    st = AudioUnitSetProperty(
        cap->unit, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Output, 1, &client_fmt, sizeof(client_fmt)
    );
    if (st != noErr) goto fail;

    cap->sample_rate = (uint32_t)(sr + 0.5);
    cap->channels = ch;
    cap->io_scratch_frames = B2B_CA_MAX_IO_FRM;
    cap->io_scratch = (float *)calloc((size_t)B2B_CA_MAX_IO_FRM * ch, sizeof(float));
    cap->ring = (float *)calloc((size_t)B2B_CA_RING_FRAMES * ch, sizeof(float));
    if (!cap->io_scratch || !cap->ring) {
        st = -108; /* memFullErr */
        goto fail;
    }

    AURenderCallbackStruct cb;
    cb.inputProc = ca_input_callback;
    cb.inputProcRefCon = cap;
    st = AudioUnitSetProperty(
        cap->unit, kAudioOutputUnitProperty_SetInputCallback, kAudioUnitScope_Global, 0, &cb, sizeof(cb)
    );
    if (st != noErr) goto fail;

    st = AudioUnitInitialize(cap->unit);
    if (st != noErr) goto fail;

    st = AudioOutputUnitStart(cap->unit);
    if (st != noErr) goto fail;
    cap->started = 1;

    if (out_sample_rate) *out_sample_rate = cap->sample_rate;
    if (out_channels) *out_channels = cap->channels;
    return cap;

fail:
    if (out_status) *out_status = (int32_t)st;
    if (cap->unit) {
        AudioUnitUninitialize(cap->unit);
        AudioComponentInstanceDispose(cap->unit);
    }
    free(cap->io_scratch);
    free(cap->ring);
    free(cap);
    return NULL;
}

/* Returns >= 0 frames read, -1 if device disconnected. */
int32_t b2b_ca_capture_read(B2BCaCapture *cap, float *dst, uint32_t max_frames) {
    if (!cap || !dst || max_frames == 0) return 0;
    if (atomic_load_explicit(&cap->disconnected, memory_order_acquire) != 0) {
        return -1;
    }

    for (int wait_iter = 0; wait_iter < 10; wait_iter++) {
        uint64_t r = atomic_load_explicit(&cap->read_frame, memory_order_relaxed);
        uint64_t w = atomic_load_explicit(&cap->write_frame, memory_order_acquire);
        if (w > r) {
            uint64_t avail = w - r;
            uint32_t to_read = (avail < max_frames) ? (uint32_t)avail : max_frames;
            uint32_t ch = cap->channels;
            for (uint32_t i = 0; i < to_read; i++) {
                uint32_t slot = (uint32_t)((r + i) & B2B_CA_RING_MASK);
                memcpy(
                    &dst[(size_t)i * ch],
                    &cap->ring[(size_t)slot * ch],
                    (size_t)ch * sizeof(float)
                );
            }
            atomic_store_explicit(&cap->read_frame, r + to_read, memory_order_release);
            return (int32_t)to_read;
        }
        usleep(2000);
    }
    return 0;
}

void b2b_ca_capture_close(B2BCaCapture *cap) {
    if (!cap) return;
    if (cap->unit) {
        if (cap->started) {
            AudioOutputUnitStop(cap->unit);
        }
        AudioUnitUninitialize(cap->unit);
        AudioComponentInstanceDispose(cap->unit);
    }
    free(cap->io_scratch);
    free(cap->ring);
    free(cap);
}

#endif /* __APPLE__ */
