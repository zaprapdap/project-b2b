/* SPDX-License-Identifier: GPL-3.0-or-later */
/* B2B Connect macOS Core Audio HAL AudioServerPlugIn ("B2B Master")
 *
 * Exposes a system-wide 48 kHz 32-bit float stereo virtual audio device named "B2B Master"
 * installed into /Library/Audio/Plug-Ins/HAL/B2BMaster.driver (user-space plugin, zero kexts).
 *
 * Hardening (H7):
 *   - Strict NULL, qualifier, and output buffer size checks on every HAL property callback
 *   - Proper CFRetain on returned CFStringRef values and zero-initialized AudioChannelLayout
 *   - O_NOFOLLOW | O_CLOEXEC + fstat(S_ISREG & size) validation prior to mmap
 *   - Non-RT 250 ms watcher thread that dynamically attaches SHM even if OBS opens before B2B Connect
 *   - Cached atomic wall-clock timestamp enforcing 2 s stale-heartbeat silence with zero RT syscalls
 *   - >5 s sleep/wake host-clock discontinuity re-anchoring with monotonic clock seed bump
 *   - Bounded, NaN-sanitized fallback loopback ring buffer
 */

#ifdef __APPLE__

#include <CoreAudio/AudioServerPlugIn.h>
#include <CoreFoundation/CoreFoundation.h>
#include <mach/mach_time.h>
#include <pthread.h>
#include <fcntl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
#include <stdatomic.h>
#include <stdlib.h>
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

    _Atomic uint32_t io_running_clients;
    Float64 sample_rate;
    uint32_t ring_buffer_frames;
    _Atomic uint64_t anchor_host_time;
    _Atomic uint64_t last_zt_host_time;
    _Atomic uint64_t clock_seed;
    Float64 host_ticks_per_frame;

    /* Shared-memory direct transport from Rust Master Mixer (attached safely off RT thread) */
    _Atomic(B2BMasterShmV1 *) shm;
    _Atomic uint64_t watcher_now_ns;
    uint64_t last_seen_epoch; /* RT-thread owned once IO is running */

    pthread_t watcher_thread;
    int watcher_started;
    _Atomic int watcher_stop;

    /* Fallback internal render->capture loopback buffer */
    _Atomic uint64_t lb_write_frame;
    _Atomic uint64_t lb_read_frame;
    float lb_samples[LOOPBACK_RING_FRAMES * 2];
} B2BDriverState;

static uint64_t b2b_realtime_ns(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_REALTIME, &ts) == 0) {
        return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
    }
    return 0u;
}

static const char *b2b_resolve_shm_path(void) {
    const char *env_path = getenv("B2B_SHM_PATH");
    if (env_path && env_path[0] != '\0') {
        return env_path;
    }
    return B2B_SHM_DEFAULT_PATH;
}

/* Must be called with st->state_mutex held (never on the real-time IO thread). */
static void b2b_try_attach_shm_locked(B2BDriverState *st) {
    if (atomic_load_explicit(&st->shm, memory_order_acquire) != NULL) {
        return;
    }
    const char *path = b2b_resolve_shm_path();
    int fd = open(path, O_RDWR | O_NOFOLLOW | O_CLOEXEC);
    if (fd < 0) return;

    struct stat sb;
    if (fstat(fd, &sb) != 0 || !S_ISREG(sb.st_mode) || (size_t)sb.st_size < sizeof(B2BMasterShmV1)) {
        close(fd);
        return;
    }

    void *mapped = mmap(NULL, sizeof(B2BMasterShmV1), PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    close(fd);
    if (mapped == MAP_FAILED) return;

    B2BMasterShmV1 *cand = (B2BMasterShmV1 *)mapped;
    if (!b2b_shm_validate(cand)) {
        munmap(mapped, sizeof(B2BMasterShmV1));
        return;
    }
    st->last_seen_epoch = B2B_LOAD_ACQ(&cand->producer_epoch);
    B2B_STORE_REL(&cand->consumer_active, 1u);
    atomic_store_explicit(&st->shm, cand, memory_order_release);
}

/* Only called during final plugin Release (after watcher joined and IO stopped). */
static void b2b_detach_shm_final(B2BDriverState *st) {
    B2BMasterShmV1 *cur = atomic_exchange_explicit(&st->shm, NULL, memory_order_acq_rel);
    if (cur != NULL) {
        B2B_STORE_REL(&cur->consumer_active, 0u);
        munmap(cur, sizeof(B2BMasterShmV1));
    }
}

static void *b2b_shm_watcher_proc(void *arg) {
    B2BDriverState *st = (B2BDriverState *)arg;
    while (atomic_load_explicit(&st->watcher_stop, memory_order_acquire) == 0) {
        atomic_store_explicit(&st->watcher_now_ns, b2b_realtime_ns(), memory_order_relaxed);
        if (atomic_load_explicit(&st->shm, memory_order_acquire) == NULL) {
            pthread_mutex_lock(&st->state_mutex);
            b2b_try_attach_shm_locked(st);
            pthread_mutex_unlock(&st->state_mutex);
        }
        for (int i = 0; i < 5 && atomic_load_explicit(&st->watcher_stop, memory_order_acquire) == 0; i++) {
            usleep(50000); /* 5 * 50 ms = 250 ms polling with fast shutdown */
        }
    }
    return NULL;
}

static void b2b_update_clock_ratio(B2BDriverState *st) {
    struct mach_timebase_info tb;
    mach_timebase_info(&tb);
    Float64 host_ticks_per_sec = 1e9 * ((Float64)tb.denom / (Float64)tb.numer);
    st->host_ticks_per_frame = host_ticks_per_sec / st->sample_rate;
}

/* COM IUnknown methods */
static HRESULT STDMETHODCALLTYPE B2B_QueryInterface(void *driver, REFIID uuid, LPVOID *out_iface) {
    if (!driver || !out_iface) return E_POINTER;
    B2BDriverState *st = (B2BDriverState *)driver;
    CFUUIDRef req = CFUUIDCreateFromUUIDBytes(NULL, uuid);
    if (!req) {
        *out_iface = NULL;
        return E_NOINTERFACE;
    }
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
        if (st->watcher_started) {
            atomic_store_explicit(&st->watcher_stop, 1, memory_order_release);
            pthread_join(st->watcher_thread, NULL);
            st->watcher_started = 0;
        }
        b2b_detach_shm_final(st);
        pthread_mutex_destroy(&st->state_mutex);
        free(st);
        return 0;
    }
    return prev - 1;
}

static OSStatus B2B_Initialize(AudioServerPlugInDriverRef driver, AudioServerPlugInHostRef host) {
    if (!driver) return kAudioHardwareIllegalOperationError;
    B2BDriverState *st = (B2BDriverState *)driver;
    pthread_mutex_lock(&st->state_mutex);
    st->host = host;
    st->sample_rate = (Float64)B2B_SHM_SAMPLE_RATE;
    st->ring_buffer_frames = 4096;
    atomic_store_explicit(&st->clock_seed, 1u, memory_order_relaxed);
    atomic_store_explicit(&st->watcher_now_ns, b2b_realtime_ns(), memory_order_relaxed);
    b2b_update_clock_ratio(st);
    b2b_try_attach_shm_locked(st);
    if (!st->watcher_started) {
        atomic_store_explicit(&st->watcher_stop, 0, memory_order_release);
        if (pthread_create(&st->watcher_thread, NULL, b2b_shm_watcher_proc, st) == 0) {
            st->watcher_started = 1;
        }
    }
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
    (void)driver; (void)obj_id; (void)client_pid;
    if (!addr || !out_settable) return kAudioHardwareIllegalOperationError;
    if (!B2B_HasProperty(driver, obj_id, client_pid, addr)) {
        return kAudioHardwareUnknownPropertyError;
    }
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
    if (!addr || !out_size) return kAudioHardwareIllegalOperationError;

    switch (obj_id) {
        case kObjectID_PlugIn:
            switch (addr->mSelector) {
                case kAudioObjectPropertyBaseClass:
                case kAudioObjectPropertyClass:
                case kAudioObjectPropertyOwner:
                    *out_size = (UInt32)sizeof(AudioClassID);
                    return kAudioHardwareNoError;
                case kAudioObjectPropertyManufacturer:
                case kAudioPlugInPropertyResourceBundle:
                    *out_size = (UInt32)sizeof(CFStringRef);
                    return kAudioHardwareNoError;
                case kAudioObjectPropertyOwnedObjects:
                case kAudioPlugInPropertyDeviceList:
                case kAudioPlugInPropertyTranslateUIDToDevice:
                    *out_size = (UInt32)sizeof(AudioObjectID);
                    return kAudioHardwareNoError;
                default:
                    return kAudioHardwareUnknownPropertyError;
            }
        case kObjectID_Device:
            switch (addr->mSelector) {
                case kAudioObjectPropertyBaseClass:
                case kAudioObjectPropertyClass:
                case kAudioObjectPropertyOwner:
                case kAudioDevicePropertyTransportType:
                case kAudioDevicePropertyRelatedDevices:
                case kAudioDevicePropertyClockDomain:
                case kAudioDevicePropertyDeviceIsAlive:
                case kAudioDevicePropertyDeviceIsRunning:
                case kAudioDevicePropertyDeviceCanBeDefaultDevice:
                case kAudioDevicePropertyDeviceCanBeDefaultSystemDevice:
                case kAudioDevicePropertyLatency:
                case kAudioDevicePropertySafetyOffset:
                case kAudioDevicePropertyIsHidden:
                case kAudioDevicePropertyZeroTimeStampPeriod:
                    *out_size = (UInt32)sizeof(UInt32);
                    return kAudioHardwareNoError;
                case kAudioObjectPropertyName:
                case kAudioObjectPropertyManufacturer:
                case kAudioDevicePropertyDeviceUID:
                case kAudioDevicePropertyModelUID:
                    *out_size = (UInt32)sizeof(CFStringRef);
                    return kAudioHardwareNoError;
                case kAudioDevicePropertyNominalSampleRate:
                    *out_size = (UInt32)sizeof(Float64);
                    return kAudioHardwareNoError;
                case kAudioDevicePropertyAvailableNominalSampleRates:
                    *out_size = (UInt32)sizeof(AudioValueRange);
                    return kAudioHardwareNoError;
                case kAudioDevicePropertyStreams:
                    if (addr->mScope == kAudioObjectPropertyScopeInput ||
                        addr->mScope == kAudioObjectPropertyScopeOutput) {
                        *out_size = (UInt32)sizeof(AudioObjectID);
                    } else {
                        *out_size = (UInt32)(2 * sizeof(AudioObjectID));
                    }
                    return kAudioHardwareNoError;
                case kAudioObjectPropertyOwnedObjects:
                    *out_size = (UInt32)(2 * sizeof(AudioObjectID));
                    return kAudioHardwareNoError;
                case kAudioObjectPropertyControlList:
                    *out_size = 0;
                    return kAudioHardwareNoError;
                case kAudioDevicePropertyPreferredChannelsForStereo:
                    *out_size = (UInt32)(2 * sizeof(UInt32));
                    return kAudioHardwareNoError;
                case kAudioDevicePropertyPreferredChannelLayout:
                    *out_size = (UInt32)(offsetof(AudioChannelLayout, mChannelDescriptions) +
                                         2 * sizeof(AudioChannelDescription));
                    return kAudioHardwareNoError;
                default:
                    return kAudioHardwareUnknownPropertyError;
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
                    *out_size = (UInt32)sizeof(UInt32);
                    return kAudioHardwareNoError;
                case kAudioStreamPropertyVirtualFormat:
                case kAudioStreamPropertyPhysicalFormat:
                    *out_size = (UInt32)sizeof(AudioStreamBasicDescription);
                    return kAudioHardwareNoError;
                case kAudioStreamPropertyAvailableVirtualFormats:
                case kAudioStreamPropertyAvailablePhysicalFormats:
                    *out_size = (UInt32)sizeof(AudioStreamRangedDescription);
                    return kAudioHardwareNoError;
                default:
                    return kAudioHardwareUnknownPropertyError;
            }
        default:
            return kAudioHardwareBadObjectError;
    }
}

#define B2B_CHECK_OUT_SIZE(req_sz) \
    do { if (in_size < (UInt32)(req_sz)) return kAudioHardwareBadPropertySizeError; } while (0)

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
    (void)client_pid;
    if (!driver || !addr || !out_size) return kAudioHardwareIllegalOperationError;
    if (in_size > 0 && !out_data) return kAudioHardwareIllegalOperationError;

    B2BDriverState *st = (B2BDriverState *)driver;

    if (obj_id == kObjectID_PlugIn) {
        switch (addr->mSelector) {
            case kAudioObjectPropertyBaseClass:
                B2B_CHECK_OUT_SIZE(sizeof(AudioClassID));
                *(AudioClassID *)out_data = kAudioObjectClassID;
                *out_size = (UInt32)sizeof(AudioClassID);
                return kAudioHardwareNoError;
            case kAudioObjectPropertyClass:
                B2B_CHECK_OUT_SIZE(sizeof(AudioClassID));
                *(AudioClassID *)out_data = kAudioPlugInClassID;
                *out_size = (UInt32)sizeof(AudioClassID);
                return kAudioHardwareNoError;
            case kAudioObjectPropertyOwner:
                B2B_CHECK_OUT_SIZE(sizeof(AudioObjectID));
                *(AudioObjectID *)out_data = kAudioObjectUnknown;
                *out_size = (UInt32)sizeof(AudioObjectID);
                return kAudioHardwareNoError;
            case kAudioObjectPropertyManufacturer:
                B2B_CHECK_OUT_SIZE(sizeof(CFStringRef));
                *(CFStringRef *)out_data = (CFStringRef)CFRetain(CFSTR(B2B_DEVICE_MANUFACTURER));
                *out_size = (UInt32)sizeof(CFStringRef);
                return kAudioHardwareNoError;
            case kAudioPlugInPropertyResourceBundle:
                B2B_CHECK_OUT_SIZE(sizeof(CFStringRef));
                *(CFStringRef *)out_data = (CFStringRef)CFRetain(CFSTR(""));
                *out_size = (UInt32)sizeof(CFStringRef);
                return kAudioHardwareNoError;
            case kAudioObjectPropertyOwnedObjects:
            case kAudioPlugInPropertyDeviceList:
                B2B_CHECK_OUT_SIZE(sizeof(AudioObjectID));
                *(AudioObjectID *)out_data = kObjectID_Device;
                *out_size = (UInt32)sizeof(AudioObjectID);
                return kAudioHardwareNoError;
            case kAudioPlugInPropertyTranslateUIDToDevice: {
                B2B_CHECK_OUT_SIZE(sizeof(AudioObjectID));
                if (!q_data || q_size < (UInt32)sizeof(CFStringRef)) {
                    return kAudioHardwareBadPropertySizeError;
                }
                CFStringRef uid = *(const CFStringRef *)q_data;
                *(AudioObjectID *)out_data =
                    (uid && CFStringCompare(uid, CFSTR(B2B_DEVICE_UID), 0) == kCFCompareEqualTo)
                        ? kObjectID_Device
                        : kAudioObjectUnknown;
                *out_size = (UInt32)sizeof(AudioObjectID);
                return kAudioHardwareNoError;
            }
            default:
                return kAudioHardwareUnknownPropertyError;
        }
    }

    if (obj_id == kObjectID_Device) {
        switch (addr->mSelector) {
            case kAudioObjectPropertyBaseClass:
                B2B_CHECK_OUT_SIZE(sizeof(AudioClassID));
                *(AudioClassID *)out_data = kAudioObjectClassID;
                *out_size = (UInt32)sizeof(AudioClassID);
                return kAudioHardwareNoError;
            case kAudioObjectPropertyClass:
                B2B_CHECK_OUT_SIZE(sizeof(AudioClassID));
                *(AudioClassID *)out_data = kAudioDeviceClassID;
                *out_size = (UInt32)sizeof(AudioClassID);
                return kAudioHardwareNoError;
            case kAudioObjectPropertyOwner:
                B2B_CHECK_OUT_SIZE(sizeof(AudioObjectID));
                *(AudioObjectID *)out_data = kObjectID_PlugIn;
                *out_size = (UInt32)sizeof(AudioObjectID);
                return kAudioHardwareNoError;
            case kAudioObjectPropertyName:
                B2B_CHECK_OUT_SIZE(sizeof(CFStringRef));
                *(CFStringRef *)out_data = (CFStringRef)CFRetain(CFSTR(B2B_DEVICE_NAME));
                *out_size = (UInt32)sizeof(CFStringRef);
                return kAudioHardwareNoError;
            case kAudioObjectPropertyManufacturer:
                B2B_CHECK_OUT_SIZE(sizeof(CFStringRef));
                *(CFStringRef *)out_data = (CFStringRef)CFRetain(CFSTR(B2B_DEVICE_MANUFACTURER));
                *out_size = (UInt32)sizeof(CFStringRef);
                return kAudioHardwareNoError;
            case kAudioDevicePropertyDeviceUID:
                B2B_CHECK_OUT_SIZE(sizeof(CFStringRef));
                *(CFStringRef *)out_data = (CFStringRef)CFRetain(CFSTR(B2B_DEVICE_UID));
                *out_size = (UInt32)sizeof(CFStringRef);
                return kAudioHardwareNoError;
            case kAudioDevicePropertyModelUID:
                B2B_CHECK_OUT_SIZE(sizeof(CFStringRef));
                *(CFStringRef *)out_data = (CFStringRef)CFRetain(CFSTR(B2B_DEVICE_MODEL_UID));
                *out_size = (UInt32)sizeof(CFStringRef);
                return kAudioHardwareNoError;
            case kAudioDevicePropertyTransportType:
                B2B_CHECK_OUT_SIZE(sizeof(UInt32));
                *(UInt32 *)out_data = kAudioDeviceTransportTypeVirtual;
                *out_size = (UInt32)sizeof(UInt32);
                return kAudioHardwareNoError;
            case kAudioDevicePropertyRelatedDevices:
                B2B_CHECK_OUT_SIZE(sizeof(AudioObjectID));
                *(AudioObjectID *)out_data = kObjectID_Device;
                *out_size = (UInt32)sizeof(AudioObjectID);
                return kAudioHardwareNoError;
            case kAudioDevicePropertyClockDomain:
            case kAudioDevicePropertyLatency:
            case kAudioDevicePropertySafetyOffset:
            case kAudioDevicePropertyIsHidden:
                B2B_CHECK_OUT_SIZE(sizeof(UInt32));
                *(UInt32 *)out_data = 0;
                *out_size = (UInt32)sizeof(UInt32);
                return kAudioHardwareNoError;
            case kAudioDevicePropertyDeviceIsAlive:
            case kAudioDevicePropertyDeviceCanBeDefaultDevice:
                B2B_CHECK_OUT_SIZE(sizeof(UInt32));
                *(UInt32 *)out_data = 1;
                *out_size = (UInt32)sizeof(UInt32);
                return kAudioHardwareNoError;
            case kAudioDevicePropertyDeviceCanBeDefaultSystemDevice:
                B2B_CHECK_OUT_SIZE(sizeof(UInt32));
                *(UInt32 *)out_data = 0;
                *out_size = (UInt32)sizeof(UInt32);
                return kAudioHardwareNoError;
            case kAudioDevicePropertyDeviceIsRunning:
                B2B_CHECK_OUT_SIZE(sizeof(UInt32));
                *(UInt32 *)out_data =
                    (atomic_load_explicit(&st->io_running_clients, memory_order_acquire) > 0u) ? 1u : 0u;
                *out_size = (UInt32)sizeof(UInt32);
                return kAudioHardwareNoError;
            case kAudioDevicePropertyZeroTimeStampPeriod:
                B2B_CHECK_OUT_SIZE(sizeof(UInt32));
                *(UInt32 *)out_data = st->ring_buffer_frames;
                *out_size = (UInt32)sizeof(UInt32);
                return kAudioHardwareNoError;
            case kAudioDevicePropertyNominalSampleRate:
                B2B_CHECK_OUT_SIZE(sizeof(Float64));
                *(Float64 *)out_data = st->sample_rate;
                *out_size = (UInt32)sizeof(Float64);
                return kAudioHardwareNoError;
            case kAudioDevicePropertyAvailableNominalSampleRates: {
                B2B_CHECK_OUT_SIZE(sizeof(AudioValueRange));
                AudioValueRange *r = (AudioValueRange *)out_data;
                r->mMinimum = (Float64)B2B_SHM_SAMPLE_RATE;
                r->mMaximum = (Float64)B2B_SHM_SAMPLE_RATE;
                *out_size = (UInt32)sizeof(AudioValueRange);
                return kAudioHardwareNoError;
            }
            case kAudioDevicePropertyStreams: {
                AudioObjectID *ids = (AudioObjectID *)out_data;
                if (addr->mScope == kAudioObjectPropertyScopeInput) {
                    B2B_CHECK_OUT_SIZE(sizeof(AudioObjectID));
                    ids[0] = kObjectID_Stream_Input;
                    *out_size = (UInt32)sizeof(AudioObjectID);
                } else if (addr->mScope == kAudioObjectPropertyScopeOutput) {
                    B2B_CHECK_OUT_SIZE(sizeof(AudioObjectID));
                    ids[0] = kObjectID_Stream_Output;
                    *out_size = (UInt32)sizeof(AudioObjectID);
                } else {
                    B2B_CHECK_OUT_SIZE(2 * sizeof(AudioObjectID));
                    ids[0] = kObjectID_Stream_Input;
                    ids[1] = kObjectID_Stream_Output;
                    *out_size = (UInt32)(2 * sizeof(AudioObjectID));
                }
                return kAudioHardwareNoError;
            }
            case kAudioObjectPropertyOwnedObjects: {
                B2B_CHECK_OUT_SIZE(2 * sizeof(AudioObjectID));
                AudioObjectID *ids = (AudioObjectID *)out_data;
                ids[0] = kObjectID_Stream_Input;
                ids[1] = kObjectID_Stream_Output;
                *out_size = (UInt32)(2 * sizeof(AudioObjectID));
                return kAudioHardwareNoError;
            }
            case kAudioObjectPropertyControlList:
                *out_size = 0;
                return kAudioHardwareNoError;
            case kAudioDevicePropertyPreferredChannelsForStereo: {
                B2B_CHECK_OUT_SIZE(2 * sizeof(UInt32));
                UInt32 *ch = (UInt32 *)out_data;
                ch[0] = 1;
                ch[1] = 2;
                *out_size = (UInt32)(2 * sizeof(UInt32));
                return kAudioHardwareNoError;
            }
            case kAudioDevicePropertyPreferredChannelLayout: {
                UInt32 needed = (UInt32)(offsetof(AudioChannelLayout, mChannelDescriptions) +
                                         2 * sizeof(AudioChannelDescription));
                B2B_CHECK_OUT_SIZE(needed);
                memset(out_data, 0, needed);
                AudioChannelLayout *lay = (AudioChannelLayout *)out_data;
                lay->mChannelLayoutTag = kAudioChannelLayoutTag_UseChannelDescriptions;
                lay->mChannelBitmap = 0;
                lay->mNumberChannelDescriptions = 2;
                lay->mChannelDescriptions[0].mChannelLabel = kAudioChannelLabel_Left;
                lay->mChannelDescriptions[1].mChannelLabel = kAudioChannelLabel_Right;
                *out_size = needed;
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
                B2B_CHECK_OUT_SIZE(sizeof(AudioClassID));
                *(AudioClassID *)out_data = kAudioObjectClassID;
                *out_size = (UInt32)sizeof(AudioClassID);
                return kAudioHardwareNoError;
            case kAudioObjectPropertyClass:
                B2B_CHECK_OUT_SIZE(sizeof(AudioClassID));
                *(AudioClassID *)out_data = kAudioStreamClassID;
                *out_size = (UInt32)sizeof(AudioClassID);
                return kAudioHardwareNoError;
            case kAudioObjectPropertyOwner:
                B2B_CHECK_OUT_SIZE(sizeof(AudioObjectID));
                *(AudioObjectID *)out_data = kObjectID_Device;
                *out_size = (UInt32)sizeof(AudioObjectID);
                return kAudioHardwareNoError;
            case kAudioStreamPropertyIsActive:
            case kAudioStreamPropertyStartingChannel:
                B2B_CHECK_OUT_SIZE(sizeof(UInt32));
                *(UInt32 *)out_data = 1;
                *out_size = (UInt32)sizeof(UInt32);
                return kAudioHardwareNoError;
            case kAudioStreamPropertyDirection:
                B2B_CHECK_OUT_SIZE(sizeof(UInt32));
                *(UInt32 *)out_data = is_input ? 1u : 0u; /* 1=input, 0=output */
                *out_size = (UInt32)sizeof(UInt32);
                return kAudioHardwareNoError;
            case kAudioStreamPropertyTerminalType:
                B2B_CHECK_OUT_SIZE(sizeof(UInt32));
                *(UInt32 *)out_data = is_input
                    ? kAudioStreamTerminalTypeMicrophone
                    : kAudioStreamTerminalTypeSpeaker;
                *out_size = (UInt32)sizeof(UInt32);
                return kAudioHardwareNoError;
            case kAudioStreamPropertyLatency:
                B2B_CHECK_OUT_SIZE(sizeof(UInt32));
                *(UInt32 *)out_data = 0;
                *out_size = (UInt32)sizeof(UInt32);
                return kAudioHardwareNoError;
            case kAudioStreamPropertyVirtualFormat:
            case kAudioStreamPropertyPhysicalFormat:
                B2B_CHECK_OUT_SIZE(sizeof(AudioStreamBasicDescription));
                *(AudioStreamBasicDescription *)out_data = b2b_stream_asbd(st->sample_rate);
                *out_size = (UInt32)sizeof(AudioStreamBasicDescription);
                return kAudioHardwareNoError;
            case kAudioStreamPropertyAvailableVirtualFormats:
            case kAudioStreamPropertyAvailablePhysicalFormats: {
                B2B_CHECK_OUT_SIZE(sizeof(AudioStreamRangedDescription));
                AudioStreamRangedDescription *rd = (AudioStreamRangedDescription *)out_data;
                rd->mFormat = b2b_stream_asbd(st->sample_rate);
                rd->mSampleRateRange.mMinimum = st->sample_rate;
                rd->mSampleRateRange.mMaximum = st->sample_rate;
                *out_size = (UInt32)sizeof(AudioStreamRangedDescription);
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
    uint32_t prev = atomic_fetch_add_explicit(&st->io_running_clients, 1u, memory_order_acq_rel);
    if (prev == 0u) {
        uint64_t now = mach_absolute_time();
        atomic_store_explicit(&st->anchor_host_time, now, memory_order_release);
        atomic_store_explicit(&st->last_zt_host_time, now, memory_order_release);
        atomic_fetch_add_explicit(&st->clock_seed, 1u, memory_order_acq_rel);
        b2b_try_attach_shm_locked(st);
    }
    pthread_mutex_unlock(&st->state_mutex);
    return kAudioHardwareNoError;
}

static OSStatus B2B_StopIO(AudioServerPlugInDriverRef driver, AudioObjectID device_id, UInt32 client_id) {
    (void)device_id; (void)client_id;
    B2BDriverState *st = (B2BDriverState *)driver;
    pthread_mutex_lock(&st->state_mutex);
    uint32_t cur = atomic_load_explicit(&st->io_running_clients, memory_order_acquire);
    if (cur > 0u) {
        atomic_store_explicit(&st->io_running_clients, cur - 1u, memory_order_release);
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
    if (!driver || !out_sample_time || !out_host_time || !out_seed) {
        return kAudioHardwareIllegalOperationError;
    }
    B2BDriverState *st = (B2BDriverState *)driver;
    uint64_t now = mach_absolute_time();
    Float64 ticks_per_cycle = st->host_ticks_per_frame * (Float64)st->ring_buffer_frames;
    uint64_t five_sec_ticks = (uint64_t)(st->host_ticks_per_frame * st->sample_rate * 5.0);

    uint64_t anchor = atomic_load_explicit(&st->anchor_host_time, memory_order_acquire);
    uint64_t prev_zt = atomic_load_explicit(&st->last_zt_host_time, memory_order_acquire);
    uint64_t seed = atomic_load_explicit(&st->clock_seed, memory_order_acquire);

    /* Re-anchor cleanly across macOS sleep/wake (>5 s discontinuity) and bump clock seed */
    if (anchor == 0u || now < anchor || (prev_zt > 0u && now > prev_zt && (now - prev_zt) > five_sec_ticks)) {
        anchor = now;
        atomic_store_explicit(&st->anchor_host_time, anchor, memory_order_release);
        seed = atomic_fetch_add_explicit(&st->clock_seed, 1u, memory_order_acq_rel) + 1u;
    }
    atomic_store_explicit(&st->last_zt_host_time, now, memory_order_release);

    uint64_t elapsed = (now >= anchor) ? (now - anchor) : 0u;
    uint64_t cycles = (ticks_per_cycle > 0.0) ? (uint64_t)((Float64)elapsed / ticks_per_cycle) : 0u;
    *out_sample_time = (Float64)(cycles * st->ring_buffer_frames);
    *out_host_time = anchor + (uint64_t)((Float64)cycles * ticks_per_cycle);
    *out_seed = seed;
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
    if (!out_will_do || !out_in_place) return kAudioHardwareIllegalOperationError;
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

/* Hard-real-time audio callback: zero heap allocation, zero mutex lock, zero syscalls! */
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
    if (!driver || !main_buf || io_frames == 0u) return kAudioHardwareNoError;

    B2BDriverState *st = (B2BDriverState *)driver;
    float *pcm = (float *)main_buf;

    if (op_id == kAudioServerPlugInIOOperationReadInput) {
        /* Prefer live shared-memory feed from B2B Connect Master Mixer with heartbeat & epoch checks */
        B2BMasterShmV1 *shm = atomic_load_explicit(&st->shm, memory_order_acquire);
        uint64_t now_ns = atomic_load_explicit(&st->watcher_now_ns, memory_order_relaxed);
        if (shm != NULL && b2b_shm_is_producer_alive(shm, now_ns, B2B_SHM_STALE_HEARTBEAT_NS)) {
            b2b_shm_read_frames_ex(shm, pcm, io_frames, now_ns, &st->last_seen_epoch);
            return kAudioHardwareNoError;
        }
        /* Fallback: drain bounded & NaN-sanitized internal loopback ring */
        uint64_t r = atomic_load_explicit(&st->lb_read_frame, memory_order_relaxed);
        uint64_t w = atomic_load_explicit(&st->lb_write_frame, memory_order_acquire);
        if (w < r || (w - r) > LOOPBACK_RING_FRAMES) {
            r = (w > 1024u) ? (w - 1024u) : 0u;
        }
        uint64_t avail = w - r;
        uint32_t to_read = (avail < io_frames) ? (uint32_t)avail : io_frames;
        for (uint32_t i = 0; i < to_read; i++) {
            uint32_t slot = (uint32_t)((r + i) & LOOPBACK_RING_MASK);
            pcm[i * 2u]      = b2b_shm_sanitize_f32(st->lb_samples[slot * 2u]);
            pcm[i * 2u + 1u] = b2b_shm_sanitize_f32(st->lb_samples[slot * 2u + 1u]);
        }
        if (to_read < io_frames) {
            memset(pcm + (size_t)to_read * 2u, 0, (size_t)(io_frames - to_read) * 2u * sizeof(float));
        }
        atomic_store_explicit(&st->lb_read_frame, r + to_read, memory_order_release);
        return kAudioHardwareNoError;
    }

    if (op_id == kAudioServerPlugInIOOperationWriteMix) {
        uint64_t w = atomic_load_explicit(&st->lb_write_frame, memory_order_relaxed);
        uint64_t r = atomic_load_explicit(&st->lb_read_frame, memory_order_acquire);
        uint64_t used = (w >= r) ? (w - r) : 0u;
        uint64_t free_frames = (used < LOOPBACK_RING_FRAMES) ? (LOOPBACK_RING_FRAMES - used) : 0u;
        uint32_t to_write = (io_frames < free_frames) ? io_frames : (uint32_t)free_frames;
        for (uint32_t i = 0; i < to_write; i++) {
            uint32_t slot = (uint32_t)((w + i) & LOOPBACK_RING_MASK);
            st->lb_samples[slot * 2u]      = b2b_shm_sanitize_f32(pcm[i * 2u]);
            st->lb_samples[slot * 2u + 1u] = b2b_shm_sanitize_f32(pcm[i * 2u + 1u]);
        }
        atomic_store_explicit(&st->lb_write_frame, w + to_write, memory_order_release);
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
    if (!requested_type_uuid || !CFEqual(requested_type_uuid, kAudioServerPlugInTypeUUID)) {
        return NULL;
    }
    B2BDriverState *st = (B2BDriverState *)calloc(1, sizeof(B2BDriverState));
    if (!st) return NULL;
    st->vtbl = &g_b2b_interface;
    atomic_store_explicit(&st->ref_count, 1u, memory_order_relaxed);
    atomic_store_explicit(&st->clock_seed, 1u, memory_order_relaxed);
    pthread_mutex_init(&st->state_mutex, NULL);
    st->sample_rate = (Float64)B2B_SHM_SAMPLE_RATE;
    st->ring_buffer_frames = 4096;
    return st;
}

#endif /* __APPLE__ */
