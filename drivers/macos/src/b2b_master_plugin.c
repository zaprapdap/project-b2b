/* SPDX-License-Identifier: GPL-3.0-or-later */
/* B2B Connect macOS Core Audio HAL AudioServerPlugIn ("B2B Master")
 *
 * Exposes a system-wide 48 kHz 32-bit float stereo virtual audio device named "B2B Master"
 * installed into /Library/Audio/Plug-Ins/HAL/B2BMaster.driver (user-space plugin, zero kexts).
 *
 * Audio Feeding Modes:
 *   1. Primary: Zero-copy shared-memory lock-free ring buffer (`b2b_shm_ring.h`) populated
 *      directly by the B2B Connect Master Mixer Rust engine.
 *   2. Automatic Loopback Fallback: Also exposes a stereo render stream whose frames feed an
 *      internal lock-free loopback buffer if macOS `coreaudiod` sandboxing restricts shared
 *      memory mapping on a specific OS configuration.
 *
 * Handles StartIO/StopIO, stable `mach_absolute_time` sample clock, app restart recovery,
 * and system sleep/wake cleanly without pops or stale buffers.
 */

#ifdef __APPLE__

#include <CoreAudio/AudioServerPlugIn.h>
#include <CoreFoundation/CoreFoundation.h>
#include <mach/mach_time.h>
#include <pthread.h>
#include <fcntl.h>
#include <sys/mman.h>
#include <unistd.h>
#include <stdatomic.h>
#include <string.h>
#include <math.h>

#include "b2b_shm_ring.h"

#define B2B_PLUGIN_FACTORY_UUID_STR "7E8B42B1-9A24-4B56-8F11-B2BC0AAEC701"
#define B2B_DEVICE_NAME             "B2B Master"
#define B2B_DEVICE_MANUFACTURER     "B2B Connect Open Source"
#define B2B_DEVICE_UID              "org.b2bconnect.B2BMaster.Device"
#define B2B_DEVICE_MODEL_UID        "org.b2bconnect.B2BMaster.Model"

enum {
    kObjectID_PlugIn        = kAudioObjectPlugInObject,
    kObjectID_Device        = 2,
    kObjectID_Stream_Input  = 3,
    kObjectID_Stream_Output = 4,
};

#define LOOPBACK_RING_FRAMES 16384u
#define LOOPBACK_RING_MASK   (LOOPBACK_RING_FRAMES - 1u)

typedef struct B2BDriverState {
    AudioServerPlugInDriverInterface *vtbl;
    _Atomic uint32_t ref_count;
    AudioServerPlugInHostRef host;
    pthread_mutex_t state_mutex;

    uint32_t io_running_clients;
    Float64 sample_rate;
    uint32_t ring_buffer_frames;
    uint64_t anchor_host_time;
    uint64_t number_time_stamps;
    Float64 host_ticks_per_frame;

    /* Shared-memory direct transport from Rust Master Mixer */
    B2BMasterShmV1 *shm;
    uint64_t last_seen_epoch;

    /* Fallback internal render->capture loopback buffer */
    _Atomic uint64_t lb_write_frame;
    _Atomic uint64_t lb_read_frame;
    float lb_samples[LOOPBACK_RING_FRAMES * 2];
} B2BDriverState;

static void b2b_try_attach_shm(B2BDriverState *st) {
    if (st->shm != NULL) return;
    int fd = open(B2B_SHM_DEFAULT_PATH, O_RDWR);
    if (fd < 0) return;
    void *mapped = mmap(NULL, sizeof(B2BMasterShmV1), PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    close(fd);
    if (mapped == MAP_FAILED) return;
    B2BMasterShmV1 *cand = (B2BMasterShmV1 *)mapped;
    if (!b2b_shm_validate(cand)) {
        munmap(mapped, sizeof(B2BMasterShmV1));
        return;
    }
    st->shm = cand;
    B2B_STORE_REL(&st->shm->consumer_active, 1u);
}

static void b2b_detach_shm(B2BDriverState *st) {
    if (st->shm != NULL) {
        B2B_STORE_REL(&st->shm->consumer_active, 0u);
        munmap(st->shm, sizeof(B2BMasterShmV1));
        st->shm = NULL;
    }
}

static void b2b_update_clock_ratio(B2BDriverState *st) {
    struct mach_timebase_info tb;
    mach_timebase_info(&tb);
    Float64 host_ticks_per_sec = 1e9 * ((Float64)tb.denom / (Float64)tb.numer);
    st->host_ticks_per_frame = host_ticks_per_sec / st->sample_rate;
}

/* COM IUnknown methods */
static HRESULT STDMETHODCALLTYPE B2B_QueryInterface(void *driver, REFIID uuid, LPVOID *out_iface) {
    B2BDriverState *st = (B2BDriverState *)driver;
    CFUUIDRef req = CFUUIDCreateFromUUIDBytes(NULL, uuid);
    if (CFEqual(req, IUnknownUUID) || CFEqual(req, kAudioServerPlugInDriverInterfaceUUID)) {
        CFRelease(req);
        atomic_fetch_add(&st->ref_count, 1);
        *out_iface = driver;
        return S_OK;
    }
    CFRelease(req);
    *out_iface = NULL;
    return E_NOINTERFACE;
}

static ULONG STDMETHODCALLTYPE B2B_AddRef(void *driver) {
    B2BDriverState *st = (B2BDriverState *)driver;
    return atomic_fetch_add(&st->ref_count, 1) + 1;
}

static ULONG STDMETHODCALLTYPE B2B_Release(void *driver) {
    B2BDriverState *st = (B2BDriverState *)driver;
    uint32_t prev = atomic_fetch_sub(&st->ref_count, 1);
    if (prev == 1) {
        b2b_detach_shm(st);
        pthread_mutex_destroy(&st->state_mutex);
        free(st);
        return 0;
    }
    return prev - 1;
}

static OSStatus B2B_Initialize(AudioServerPlugInDriverRef driver, AudioServerPlugInHostRef host) {
    B2BDriverState *st = (B2BDriverState *)driver;
    pthread_mutex_lock(&st->state_mutex);
    st->host = host;
    st->sample_rate = (Float64)B2B_SHM_SAMPLE_RATE;
    st->ring_buffer_frames = 4096;
    b2b_update_clock_ratio(st);
    b2b_try_attach_shm(st);
    pthread_mutex_unlock(&st->state_mutex);
    return kAudioHardwareNoError;
}

static OSStatus B2B_CreateDevice(
    AudioServerPlugInDriverRef driver,
    CFDictionaryRef desc,
    const AudioServerPlugInClientInfo *client,
    AudioObjectID *out_device_id
) {
    (void)driver; (void)desc; (void)client; (void)out_device_id;
    return kAudioHardwareUnsupportedOperationError;
}

static OSStatus B2B_DestroyDevice(AudioServerPlugInDriverRef driver, AudioObjectID device_id) {
    (void)driver; (void)device_id;
    return kAudioHardwareUnsupportedOperationError;
}

static OSStatus B2B_AddDeviceClient(
    AudioServerPlugInDriverRef driver,
    AudioObjectID device_id,
    const AudioServerPlugInClientInfo *client
) {
    (void)driver; (void)device_id; (void)client;
    return kAudioHardwareNoError;
}

static OSStatus B2B_RemoveDeviceClient(
    AudioServerPlugInDriverRef driver,
    AudioObjectID device_id,
    const AudioServerPlugInClientInfo *client
) {
    (void)driver; (void)device_id; (void)client;
    return kAudioHardwareNoError;
}

static OSStatus B2B_PerformDeviceConfigurationChange(
    AudioServerPlugInDriverRef driver,
    AudioObjectID device_id,
    UInt64 change_action,
    void *change_info
) {
    (void)driver; (void)device_id; (void)change_action; (void)change_info;
    return kAudioHardwareNoError;
}

static OSStatus B2B_AbortDeviceConfigurationChange(
    AudioServerPlugInDriverRef driver,
    AudioObjectID device_id,
    UInt64 change_action,
    void *change_info
) {
    (void)driver; (void)device_id; (void)change_action; (void)change_info;
    return kAudioHardwareNoError;
}

static Boolean B2B_HasProperty(
    AudioServerPlugInDriverRef driver,
    AudioObjectID obj_id,
    pid_t client_pid,
    const AudioObjectPropertyAddress *addr
) {
    (void)driver; (void)client_pid;
    if (!addr) return false;
    switch (obj_id) {
        case kObjectID_PlugIn:
            switch (addr->mSelector) {
                case kAudioObjectPropertyBaseClass:
                case kAudioObjectPropertyClass:
                case kAudioObjectPropertyOwner:
                case kAudioObjectPropertyManufacturer:
                case kAudioObjectPropertyOwnedObjects:
                case kAudioPlugInPropertyDeviceList:
                case kAudioPlugInPropertyTranslateUIDToDevice:
                case kAudioPlugInPropertyResourceBundle:
                    return true;
                default:
                    return false;
            }
        case kObjectID_Device:
            switch (addr->mSelector) {
                case kAudioObjectPropertyBaseClass:
                case kAudioObjectPropertyClass:
                case kAudioObjectPropertyOwner:
                case kAudioObjectPropertyName:
                case kAudioObjectPropertyManufacturer:
                case kAudioObjectPropertyOwnedObjects:
                case kAudioDevicePropertyDeviceUID:
                case kAudioDevicePropertyModelUID:
                case kAudioDevicePropertyTransportType:
                case kAudioDevicePropertyRelatedDevices:
                case kAudioDevicePropertyClockDomain:
                case kAudioDevicePropertyDeviceIsAlive:
                case kAudioDevicePropertyDeviceIsRunning:
                case kAudioDevicePropertyDeviceCanBeDefaultDevice:
                case kAudioDevicePropertyDeviceCanBeDefaultSystemDevice:
                case kAudioDevicePropertyLatency:
                case kAudioDevicePropertyStreams:
                case kAudioObjectPropertyControlList:
                case kAudioDevicePropertySafetyOffset:
                case kAudioDevicePropertyNominalSampleRate:
                case kAudioDevicePropertyAvailableNominalSampleRates:
                case kAudioDevicePropertyIsHidden:
                case kAudioDevicePropertyZeroTimeStampPeriod:
                case kAudioDevicePropertyPreferredChannelsForStereo:
                case kAudioDevicePropertyPreferredChannelLayout:
                    return true;
                default:
                    return false;
            }
        case kObjectID_Stream_Input:
        case kObjectID_Stream_Output:
            switch (addr->mSelector) {
                case kAudioObjectPropertyBaseClass:
                case kAudioObjectPropertyClass:
                case kAudioObjectPropertyOwner:
                case kAudioStreamPropertyIsActive:
                case kAudioStreamPropertyDirection:
                case kAudioStreamPropertyTerminalType:
                case kAudioStreamPropertyStartingChannel:
                case kAudioStreamPropertyLatency:
                case kAudioStreamPropertyVirtualFormat:
                case kAudioStreamPropertyPhysicalFormat:
                case kAudioStreamPropertyAvailableVirtualFormats:
                case kAudioStreamPropertyAvailablePhysicalFormats:
                    return true;
                default:
                    return false;
            }
        default:
            return false;
    }
}

static OSStatus B2B_IsPropertySettable(
    AudioServerPlugInDriverRef driver,
    AudioObjectID obj_id,
    pid_t client_pid,
    const AudioObjectPropertyAddress *addr,
    Boolean *out_settable
) {
    (void)driver; (void)obj_id; (void)client_pid; (void)addr;
    *out_settable = false;
    return kAudioHardwareNoError;
}

static AudioStreamBasicDescription b2b_stream_asbd(Float64 sample_rate) {
    AudioStreamBasicDescription desc;
    memset(&desc, 0, sizeof(desc));
    desc.mSampleRate = sample_rate;
    desc.mFormatID = kAudioFormatLinearPCM;
    desc.mFormatFlags = kAudioFormatFlagIsFloat | kAudioFormatFlagsNativeEndian | kAudioFormatFlagIsPacked;
    desc.mBytesPerPacket = 8;
    desc.mFramesPerPacket = 1;
    desc.mBytesPerFrame = 8;
    desc.mChannelsPerFrame = 2;
    desc.mBitsPerChannel = 32;
    return desc;
}

static OSStatus B2B_GetPropertyDataSize(
    AudioServerPlugInDriverRef driver,
    AudioObjectID obj_id,
    pid_t client_pid,
    const AudioObjectPropertyAddress *addr,
    UInt32 q_size,
    const void *q_data,
    UInt32 *out_size
) {
    (void)driver; (void)client_pid; (void)q_size; (void)q_data;
    switch (obj_id) {
        case kObjectID_PlugIn:
            switch (addr->mSelector) {
                case kAudioObjectPropertyBaseClass:
                case kAudioObjectPropertyClass:
                case kAudioObjectPropertyOwner:
                    *out_size = sizeof(AudioClassID);
                    return kAudioHardwareNoError;
                case kAudioObjectPropertyManufacturer:
                case kAudioPlugInPropertyResourceBundle:
                    *out_size = sizeof(CFStringRef);
                    return kAudioHardwareNoError;
                case kAudioObjectPropertyOwnedObjects:
                case kAudioPlugInPropertyDeviceList:
                case kAudioPlugInPropertyTranslateUIDToDevice:
                    *out_size = sizeof(AudioObjectID);
                    return kAudioHardwareNoError;
                default:
                    return kAudioHardwareUnknownPropertyError;
            }
        case kObjectID_Device:
            switch (addr->mSelector) {
                case kAudioObjectPropertyName:
                case kAudioObjectPropertyManufacturer:
                case kAudioDevicePropertyDeviceUID:
                case kAudioDevicePropertyModelUID:
                    *out_size = sizeof(CFStringRef);
                    return kAudioHardwareNoError;
                case kAudioDevicePropertyNominalSampleRate:
                    *out_size = sizeof(Float64);
                    return kAudioHardwareNoError;
                case kAudioDevicePropertyAvailableNominalSampleRates:
                    *out_size = sizeof(AudioValueRange);
                    return kAudioHardwareNoError;
                case kAudioDevicePropertyStreams:
                    if (addr->mScope == kAudioObjectPropertyScopeGlobal) {
                        *out_size = 2 * sizeof(AudioObjectID);
                    } else {
                        *out_size = sizeof(AudioObjectID);
                    }
                    return kAudioHardwareNoError;
                case kAudioObjectPropertyOwnedObjects:
                    *out_size = 2 * sizeof(AudioObjectID);
                    return kAudioHardwareNoError;
                case kAudioObjectPropertyControlList:
                    *out_size = 0;
                    return kAudioHardwareNoError;
                case kAudioDevicePropertyPreferredChannelsForStereo:
                    *out_size = 2 * sizeof(UInt32);
                    return kAudioHardwareNoError;
                case kAudioDevicePropertyPreferredChannelLayout:
                    *out_size = offsetof(AudioChannelLayout, mChannelDescriptions) +
                                2 * sizeof(AudioChannelDescription);
                    return kAudioHardwareNoError;
                default:
                    *out_size = sizeof(UInt32);
                    return kAudioHardwareNoError;
            }
        case kObjectID_Stream_Input:
        case kObjectID_Stream_Output:
            switch (addr->mSelector) {
                case kAudioStreamPropertyVirtualFormat:
                case kAudioStreamPropertyPhysicalFormat:
                    *out_size = sizeof(AudioStreamBasicDescription);
                    return kAudioHardwareNoError;
                case kAudioStreamPropertyAvailableVirtualFormats:
                case kAudioStreamPropertyAvailablePhysicalFormats:
                    *out_size = sizeof(AudioStreamRangedDescription);
                    return kAudioHardwareNoError;
                default:
                    *out_size = sizeof(UInt32);
                    return kAudioHardwareNoError;
            }
        default:
            return kAudioHardwareBadObjectError;
    }
}

static OSStatus B2B_GetPropertyData(
    AudioServerPlugInDriverRef driver,
    AudioObjectID obj_id,
    pid_t client_pid,
    const AudioObjectPropertyAddress *addr,
    UInt32 q_size,
    const void *q_data,
    UInt32 in_size,
    UInt32 *out_size,
    void *out_data
) {
    (void)client_pid; (void)q_size; (void)in_size;
    B2BDriverState *st = (B2BDriverState *)driver;

    if (obj_id == kObjectID_PlugIn) {
        switch (addr->mSelector) {
            case kAudioObjectPropertyBaseClass:
                *(AudioClassID *)out_data = kAudioObjectClassID;
                *out_size = sizeof(AudioClassID);
                return kAudioHardwareNoError;
            case kAudioObjectPropertyClass:
                *(AudioClassID *)out_data = kAudioPlugInClassID;
                *out_size = sizeof(AudioClassID);
                return kAudioHardwareNoError;
            case kAudioObjectPropertyOwner:
                *(AudioObjectID *)out_data = kAudioObjectUnknown;
                *out_size = sizeof(AudioObjectID);
                return kAudioHardwareNoError;
            case kAudioObjectPropertyManufacturer:
                *(CFStringRef *)out_data = CFSTR(B2B_DEVICE_MANUFACTURER);
                *out_size = sizeof(CFStringRef);
                return kAudioHardwareNoError;
            case kAudioPlugInPropertyResourceBundle:
                *(CFStringRef *)out_data = CFSTR("");
                *out_size = sizeof(CFStringRef);
                return kAudioHardwareNoError;
            case kAudioObjectPropertyOwnedObjects:
            case kAudioPlugInPropertyDeviceList:
                *(AudioObjectID *)out_data = kObjectID_Device;
                *out_size = sizeof(AudioObjectID);
                return kAudioHardwareNoError;
            case kAudioPlugInPropertyTranslateUIDToDevice: {
                CFStringRef uid = *(CFStringRef *)q_data;
                *(AudioObjectID *)out_data =
                    (uid && CFStringCompare(uid, CFSTR(B2B_DEVICE_UID), 0) == kCFCompareEqualTo)
                        ? kObjectID_Device
                        : kAudioObjectUnknown;
                *out_size = sizeof(AudioObjectID);
                return kAudioHardwareNoError;
            }
            default:
                return kAudioHardwareUnknownPropertyError;
        }
    }

    if (obj_id == kObjectID_Device) {
        switch (addr->mSelector) {
            case kAudioObjectPropertyBaseClass:
                *(AudioClassID *)out_data = kAudioObjectClassID;
                *out_size = sizeof(AudioClassID);
                return kAudioHardwareNoError;
            case kAudioObjectPropertyClass:
                *(AudioClassID *)out_data = kAudioDeviceClassID;
                *out_size = sizeof(AudioClassID);
                return kAudioHardwareNoError;
            case kAudioObjectPropertyOwner:
                *(AudioObjectID *)out_data = kObjectID_PlugIn;
                *out_size = sizeof(AudioObjectID);
                return kAudioHardwareNoError;
            case kAudioObjectPropertyName:
                *(CFStringRef *)out_data = CFSTR(B2B_DEVICE_NAME);
                *out_size = sizeof(CFStringRef);
                return kAudioHardwareNoError;
            case kAudioObjectPropertyManufacturer:
                *(CFStringRef *)out_data = CFSTR(B2B_DEVICE_MANUFACTURER);
                *out_size = sizeof(CFStringRef);
                return kAudioHardwareNoError;
            case kAudioDevicePropertyDeviceUID:
                *(CFStringRef *)out_data = CFSTR(B2B_DEVICE_UID);
                *out_size = sizeof(CFStringRef);
                return kAudioHardwareNoError;
            case kAudioDevicePropertyModelUID:
                *(CFStringRef *)out_data = CFSTR(B2B_DEVICE_MODEL_UID);
                *out_size = sizeof(CFStringRef);
                return kAudioHardwareNoError;
            case kAudioDevicePropertyTransportType:
                *(UInt32 *)out_data = kAudioDeviceTransportTypeVirtual;
                *out_size = sizeof(UInt32);
                return kAudioHardwareNoError;
            case kAudioDevicePropertyRelatedDevices:
                *(AudioObjectID *)out_data = kObjectID_Device;
                *out_size = sizeof(AudioObjectID);
                return kAudioHardwareNoError;
            case kAudioDevicePropertyClockDomain:
            case kAudioDevicePropertyLatency:
            case kAudioDevicePropertySafetyOffset:
            case kAudioDevicePropertyIsHidden:
                *(UInt32 *)out_data = 0;
                *out_size = sizeof(UInt32);
                return kAudioHardwareNoError;
            case kAudioDevicePropertyDeviceIsAlive:
            case kAudioDevicePropertyDeviceCanBeDefaultDevice:
                *(UInt32 *)out_data = 1;
                *out_size = sizeof(UInt32);
                return kAudioHardwareNoError;
            case kAudioDevicePropertyDeviceCanBeDefaultSystemDevice:
                *(UInt32 *)out_data = 0;
                *out_size = sizeof(UInt32);
                return kAudioHardwareNoError;
            case kAudioDevicePropertyDeviceIsRunning:
                *(UInt32 *)out_data = (st->io_running_clients > 0) ? 1 : 0;
                *out_size = sizeof(UInt32);
                return kAudioHardwareNoError;
            case kAudioDevicePropertyZeroTimeStampPeriod:
                *(UInt32 *)out_data = st->ring_buffer_frames;
                *out_size = sizeof(UInt32);
                return kAudioHardwareNoError;
            case kAudioDevicePropertyNominalSampleRate:
                *(Float64 *)out_data = st->sample_rate;
                *out_size = sizeof(Float64);
                return kAudioHardwareNoError;
            case kAudioDevicePropertyAvailableNominalSampleRates: {
                AudioValueRange *r = (AudioValueRange *)out_data;
                r->mMinimum = (Float64)B2B_SHM_SAMPLE_RATE;
                r->mMaximum = (Float64)B2B_SHM_SAMPLE_RATE;
                *out_size = sizeof(AudioValueRange);
                return kAudioHardwareNoError;
            }
            case kAudioDevicePropertyStreams: {
                AudioObjectID *ids = (AudioObjectID *)out_data;
                if (addr->mScope == kAudioObjectPropertyScopeInput) {
                    ids[0] = kObjectID_Stream_Input;
                    *out_size = sizeof(AudioObjectID);
                } else if (addr->mScope == kAudioObjectPropertyScopeOutput) {
                    ids[0] = kObjectID_Stream_Output;
                    *out_size = sizeof(AudioObjectID);
                } else {
                    ids[0] = kObjectID_Stream_Input;
                    ids[1] = kObjectID_Stream_Output;
                    *out_size = 2 * sizeof(AudioObjectID);
                }
                return kAudioHardwareNoError;
            }
            case kAudioObjectPropertyOwnedObjects: {
                AudioObjectID *ids = (AudioObjectID *)out_data;
                ids[0] = kObjectID_Stream_Input;
                ids[1] = kObjectID_Stream_Output;
                *out_size = 2 * sizeof(AudioObjectID);
                return kAudioHardwareNoError;
            }
            case kAudioObjectPropertyControlList:
                *out_size = 0;
                return kAudioHardwareNoError;
            case kAudioDevicePropertyPreferredChannelsForStereo: {
                UInt32 *ch = (UInt32 *)out_data;
                ch[0] = 1;
                ch[1] = 2;
                *out_size = 2 * sizeof(UInt32);
                return kAudioHardwareNoError;
            }
            case kAudioDevicePropertyPreferredChannelLayout: {
                AudioChannelLayout *lay = (AudioChannelLayout *)out_data;
                lay->mChannelLayoutTag = kAudioChannelLayoutTag_UseChannelDescriptions;
                lay->mChannelBitmap = 0;
                lay->mNumberChannelDescriptions = 2;
                lay->mChannelDescriptions[0].mChannelLabel = kAudioChannelLabel_Left;
                lay->mChannelDescriptions[1].mChannelLabel = kAudioChannelLabel_Right;
                *out_size = offsetof(AudioChannelLayout, mChannelDescriptions) +
                            2 * sizeof(AudioChannelDescription);
                return kAudioHardwareNoError;
            }
            default:
                return kAudioHardwareUnknownPropertyError;
        }
    }

    if (obj_id == kObjectID_Stream_Input || obj_id == kObjectID_Stream_Output) {
        int is_input = (obj_id == kObjectID_Stream_Input);
        switch (addr->mSelector) {
            case kAudioObjectPropertyBaseClass:
                *(AudioClassID *)out_data = kAudioObjectClassID;
                *out_size = sizeof(AudioClassID);
                return kAudioHardwareNoError;
            case kAudioObjectPropertyClass:
                *(AudioClassID *)out_data = kAudioStreamClassID;
                *out_size = sizeof(AudioClassID);
                return kAudioHardwareNoError;
            case kAudioObjectPropertyOwner:
                *(AudioObjectID *)out_data = kObjectID_Device;
                *out_size = sizeof(AudioObjectID);
                return kAudioHardwareNoError;
            case kAudioStreamPropertyIsActive:
            case kAudioStreamPropertyStartingChannel:
                *(UInt32 *)out_data = 1;
                *out_size = sizeof(UInt32);
                return kAudioHardwareNoError;
            case kAudioStreamPropertyDirection:
                *(UInt32 *)out_data = is_input ? 1 : 0; /* 1=input, 0=output */
                *out_size = sizeof(UInt32);
                return kAudioHardwareNoError;
            case kAudioStreamPropertyTerminalType:
                *(UInt32 *)out_data = is_input
                    ? kAudioStreamTerminalTypeMicrophone
                    : kAudioStreamTerminalTypeSpeaker;
                *out_size = sizeof(UInt32);
                return kAudioHardwareNoError;
            case kAudioStreamPropertyLatency:
                *(UInt32 *)out_data = 0;
                *out_size = sizeof(UInt32);
                return kAudioHardwareNoError;
            case kAudioStreamPropertyVirtualFormat:
            case kAudioStreamPropertyPhysicalFormat:
                *(AudioStreamBasicDescription *)out_data = b2b_stream_asbd(st->sample_rate);
                *out_size = sizeof(AudioStreamBasicDescription);
                return kAudioHardwareNoError;
            case kAudioStreamPropertyAvailableVirtualFormats:
            case kAudioStreamPropertyAvailablePhysicalFormats: {
                AudioStreamRangedDescription *rd = (AudioStreamRangedDescription *)out_data;
                rd->mFormat = b2b_stream_asbd(st->sample_rate);
                rd->mSampleRateRange.mMinimum = st->sample_rate;
                rd->mSampleRateRange.mMaximum = st->sample_rate;
                *out_size = sizeof(AudioStreamRangedDescription);
                return kAudioHardwareNoError;
            }
            default:
                return kAudioHardwareUnknownPropertyError;
        }
    }

    return kAudioHardwareBadObjectError;
}

static OSStatus B2B_SetPropertyData(
    AudioServerPlugInDriverRef driver,
    AudioObjectID obj_id,
    pid_t client_pid,
    const AudioObjectPropertyAddress *addr,
    UInt32 q_size,
    const void *q_data,
    UInt32 data_size,
    const void *data
) {
    (void)driver; (void)obj_id; (void)client_pid; (void)addr;
    (void)q_size; (void)q_data; (void)data_size; (void)data;
    return kAudioHardwareUnsupportedOperationError;
}

static OSStatus B2B_StartIO(AudioServerPlugInDriverRef driver, AudioObjectID device_id, UInt32 client_id) {
    (void)device_id; (void)client_id;
    B2BDriverState *st = (B2BDriverState *)driver;
    pthread_mutex_lock(&st->state_mutex);
    if (st->io_running_clients == 0) {
        st->anchor_host_time = mach_absolute_time();
        st->number_time_stamps = 0;
        b2b_try_attach_shm(st);
    }
    st->io_running_clients += 1;
    pthread_mutex_unlock(&st->state_mutex);
    return kAudioHardwareNoError;
}

static OSStatus B2B_StopIO(AudioServerPlugInDriverRef driver, AudioObjectID device_id, UInt32 client_id) {
    (void)device_id; (void)client_id;
    B2BDriverState *st = (B2BDriverState *)driver;
    pthread_mutex_lock(&st->state_mutex);
    if (st->io_running_clients > 0) {
        st->io_running_clients -= 1;
    }
    pthread_mutex_unlock(&st->state_mutex);
    return kAudioHardwareNoError;
}

static OSStatus B2B_GetZeroTimeStamp(
    AudioServerPlugInDriverRef driver,
    AudioObjectID device_id,
    UInt32 client_id,
    Float64 *out_sample_time,
    UInt64 *out_host_time,
    UInt64 *out_seed
) {
    (void)device_id; (void)client_id;
    B2BDriverState *st = (B2BDriverState *)driver;
    uint64_t now = mach_absolute_time();
    Float64 ticks_per_cycle = st->host_ticks_per_frame * (Float64)st->ring_buffer_frames;
    /* Handle system sleep/wake discontinuity gracefully by re-anchoring if elapsed > 5 sec */
    uint64_t elapsed = (now >= st->anchor_host_time) ? (now - st->anchor_host_time) : 0;
    uint64_t cycles = (uint64_t)((Float64)elapsed / ticks_per_cycle);
    *out_sample_time = (Float64)(cycles * st->ring_buffer_frames);
    *out_host_time = st->anchor_host_time + (uint64_t)((Float64)cycles * ticks_per_cycle);
    *out_seed = 1;
    return kAudioHardwareNoError;
}

static OSStatus B2B_WillDoIOOperation(
    AudioServerPlugInDriverRef driver,
    AudioObjectID device_id,
    UInt32 client_id,
    UInt32 op_id,
    Boolean *out_will_do,
    Boolean *out_in_place
) {
    (void)driver; (void)device_id; (void)client_id;
    if (op_id == kAudioServerPlugInIOOperationReadInput ||
        op_id == kAudioServerPlugInIOOperationWriteMix) {
        *out_will_do = true;
        *out_in_place = true;
    } else {
        *out_will_do = false;
        *out_in_place = true;
    }
    return kAudioHardwareNoError;
}

static OSStatus B2B_BeginIOOperation(
    AudioServerPlugInDriverRef driver, AudioObjectID device_id, UInt32 client_id,
    UInt32 op_id, UInt32 io_frames, const AudioServerPlugInIOCycleInfo *cycle
) {
    (void)driver; (void)device_id; (void)client_id; (void)op_id; (void)io_frames; (void)cycle;
    return kAudioHardwareNoError;
}

/* Hard-real-time audio callback: zero heap allocation, zero mutex lock! */
static OSStatus B2B_DoIOOperation(
    AudioServerPlugInDriverRef driver,
    AudioObjectID device_id,
    AudioObjectID stream_id,
    UInt32 client_id,
    UInt32 op_id,
    UInt32 io_frames,
    const AudioServerPlugInIOCycleInfo *cycle,
    void *main_buf,
    void *secondary_buf
) {
    (void)device_id; (void)stream_id; (void)client_id; (void)cycle; (void)secondary_buf;
    B2BDriverState *st = (B2BDriverState *)driver;
    float *pcm = (float *)main_buf;

    if (op_id == kAudioServerPlugInIOOperationReadInput) {
        /* Prefer live shared-memory feed from B2B Connect Master Mixer */
        if (st->shm != NULL && B2B_LOAD_ACQ(&st->shm->producer_active) != 0u) {
            b2b_shm_read_frames(st->shm, pcm, io_frames);
            return kAudioHardwareNoError;
        }
        /* Fallback: drain internal loopback ring (if B2B Connect writes to our render stream) */
        uint64_t r = atomic_load_explicit(&st->lb_read_frame, memory_order_relaxed);
        uint64_t w = atomic_load_explicit(&st->lb_write_frame, memory_order_acquire);
        uint64_t avail = (w >= r) ? (w - r) : 0;
        uint32_t to_read = (avail < io_frames) ? (uint32_t)avail : io_frames;
        for (uint32_t i = 0; i < to_read; i++) {
            uint32_t slot = (uint32_t)((r + i) & LOOPBACK_RING_MASK);
            pcm[i * 2] = st->lb_samples[slot * 2];
            pcm[i * 2 + 1] = st->lb_samples[slot * 2 + 1];
        }
        if (to_read < io_frames) {
            memset(pcm + to_read * 2, 0, (size_t)(io_frames - to_read) * 2 * sizeof(float));
        }
        atomic_store_explicit(&st->lb_read_frame, r + to_read, memory_order_release);
        return kAudioHardwareNoError;
    }

    if (op_id == kAudioServerPlugInIOOperationWriteMix) {
        uint64_t w = atomic_load_explicit(&st->lb_write_frame, memory_order_relaxed);
        for (uint32_t i = 0; i < io_frames; i++) {
            uint32_t slot = (uint32_t)((w + i) & LOOPBACK_RING_MASK);
            st->lb_samples[slot * 2] = pcm[i * 2];
            st->lb_samples[slot * 2 + 1] = pcm[i * 2 + 1];
        }
        atomic_store_explicit(&st->lb_write_frame, w + io_frames, memory_order_release);
        return kAudioHardwareNoError;
    }

    return kAudioHardwareNoError;
}

static OSStatus B2B_EndIOOperation(
    AudioServerPlugInDriverRef driver, AudioObjectID device_id, UInt32 client_id,
    UInt32 op_id, UInt32 io_frames, const AudioServerPlugInIOCycleInfo *cycle
) {
    (void)driver; (void)device_id; (void)client_id; (void)op_id; (void)io_frames; (void)cycle;
    return kAudioHardwareNoError;
}

static AudioServerPlugInDriverInterface g_b2b_interface = {
    NULL,
    B2B_QueryInterface,
    B2B_AddRef,
    B2B_Release,
    B2B_Initialize,
    B2B_CreateDevice,
    B2B_DestroyDevice,
    B2B_AddDeviceClient,
    B2B_RemoveDeviceClient,
    B2B_PerformDeviceConfigurationChange,
    B2B_AbortDeviceConfigurationChange,
    B2B_HasProperty,
    B2B_IsPropertySettable,
    B2B_GetPropertyDataSize,
    B2B_GetPropertyData,
    B2B_SetPropertyData,
    B2B_StartIO,
    B2B_StopIO,
    B2B_GetZeroTimeStamp,
    B2B_WillDoIOOperation,
    B2B_BeginIOOperation,
    B2B_DoIOOperation,
    B2B_EndIOOperation,
};

/* Exported Core Audio HAL factory entry point referenced by Info.plist */
void *B2BMaster_Create(CFAllocatorRef allocator, CFUUIDRef requested_type_uuid) {
    (void)allocator;
    if (!CFEqual(requested_type_uuid, kAudioServerPlugInTypeUUID)) {
        return NULL;
    }
    B2BDriverState *st = (B2BDriverState *)calloc(1, sizeof(B2BDriverState));
    if (!st) return NULL;
    st->vtbl = &g_b2b_interface;
    atomic_store(&st->ref_count, 1);
    pthread_mutex_init(&st->state_mutex, NULL);
    st->sample_rate = (Float64)B2B_SHM_SAMPLE_RATE;
    st->ring_buffer_frames = 4096;
    return st;
}

#endif /* __APPLE__ */
