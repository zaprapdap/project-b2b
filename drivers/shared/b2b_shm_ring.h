/* SPDX-License-Identifier: MIT OR GPL-3.0-or-later */
/* B2B Connect Shared-Memory Lock-Free Audio Ring Buffer ABI (Version 1).
 *
 * Shared verbatim between:
 *   - Rust Audio Engine (`crates/virtual-audio`)
 *   - macOS Core Audio HAL AudioServerPlugIn (`drivers/macos`)
 *   - Windows Virtual Audio Bridge (`drivers/windows/bridge`)
 *
 * Design guarantees:
 *   - Wait-free Single-Producer Single-Consumer (SPSC)
 *   - Cache-line isolated producer/consumer atomic cursors (explicit 64-byte alignment)
 *   - Strict single-writer ownership of `write_frame_index` (producer) and `read_frame_index` (consumer)
 *   - Bounds-checked against corrupt, stale-heartbeat, or sleep/wake epoch-changed shared memory
 */

#ifndef B2B_SHM_RING_H
#define B2B_SHM_RING_H

#include <stddef.h>
#include <stdint.h>
#include <string.h>

#ifdef __cplusplus
#include <atomic>
#define B2B_ALIGNAS64 alignas(64)
#define B2B_ATOMIC_U64 std::atomic<uint64_t>
#define B2B_ATOMIC_U32 std::atomic<uint32_t>
#define B2B_LOAD_ACQ(p) (p)->load(std::memory_order_acquire)
#define B2B_LOAD_RLX(p) (p)->load(std::memory_order_relaxed)
#define B2B_STORE_REL(p, v) (p)->store((v), std::memory_order_release)
#define B2B_STORE_RLX(p, v) (p)->store((v), std::memory_order_relaxed)
#define B2B_FETCH_ADD_RLX(p, v) (p)->fetch_add((v), std::memory_order_relaxed)
#elif defined(_MSC_VER)
#include <intrin.h>
#define B2B_ALIGNAS64 __declspec(align(64))
#define B2B_ATOMIC_U64 volatile long long
#define B2B_ATOMIC_U32 volatile long
static __inline uint64_t b2b_msvc_load_acq(const volatile void *p, size_t sz) {
    if (sz == 8u) {
        return (uint64_t)_InterlockedCompareExchange64((volatile long long *)p, 0, 0);
    }
    return (uint32_t)_InterlockedCompareExchange((volatile long *)p, 0, 0);
}
static __inline uint64_t b2b_msvc_load_rlx(const volatile void *p, size_t sz) {
    if (sz == 8u) {
        return (uint64_t)_InterlockedCompareExchange64((volatile long long *)p, 0, 0);
    }
    return (uint32_t)_InterlockedCompareExchange((volatile long *)p, 0, 0);
}
static __inline void b2b_msvc_store_rel(volatile void *p, size_t sz, uint64_t v) {
    if (sz == 8u) {
        (void)_InterlockedExchange64((volatile long long *)p, (long long)v);
    } else {
        (void)_InterlockedExchange((volatile long *)p, (long)(uint32_t)v);
    }
}
static __inline void b2b_msvc_store_rlx(volatile void *p, size_t sz, uint64_t v) {
    b2b_msvc_store_rel(p, sz, v);
}
static __inline uint64_t b2b_msvc_fetch_add_rlx(volatile void *p, size_t sz, uint64_t v) {
    if (sz == 8u) {
        return (uint64_t)_InterlockedExchangeAdd64((volatile long long *)p, (long long)v);
    }
    return (uint32_t)_InterlockedExchangeAdd((volatile long *)p, (long)(uint32_t)v);
}
#define B2B_LOAD_ACQ(p) b2b_msvc_load_acq((p), sizeof(*(p)))
#define B2B_LOAD_RLX(p) b2b_msvc_load_rlx((p), sizeof(*(p)))
#define B2B_STORE_REL(p, v) b2b_msvc_store_rel((p), sizeof(*(p)), (uint64_t)(v))
#define B2B_STORE_RLX(p, v) b2b_msvc_store_rlx((p), sizeof(*(p)), (uint64_t)(v))
#define B2B_FETCH_ADD_RLX(p, v) b2b_msvc_fetch_add_rlx((p), sizeof(*(p)), (uint64_t)(v))
#else
#include <stdatomic.h>
#define B2B_ALIGNAS64 _Alignas(64)
#define B2B_ATOMIC_U64 _Atomic uint64_t
#define B2B_ATOMIC_U32 _Atomic uint32_t
#define B2B_LOAD_ACQ(p) atomic_load_explicit((p), memory_order_acquire)
#define B2B_LOAD_RLX(p) atomic_load_explicit((p), memory_order_relaxed)
#define B2B_STORE_REL(p, v) atomic_store_explicit((p), (v), memory_order_release)
#define B2B_STORE_RLX(p, v) atomic_store_explicit((p), (v), memory_order_relaxed)
#define B2B_FETCH_ADD_RLX(p, v) atomic_fetch_add_explicit((p), (v), memory_order_relaxed)
#endif

#define B2B_SHM_MAGIC               0x4232424Du /* "B2BM" */
#define B2B_SHM_VERSION             1u
#define B2B_SHM_SAMPLE_RATE         48000u
#define B2B_SHM_CHANNELS            2u
#define B2B_SHM_CAPACITY_FRAMES     16384u /* power-of-two (~341 ms at 48 kHz) */
#define B2B_SHM_FRAME_MASK          (B2B_SHM_CAPACITY_FRAMES - 1u)
#define B2B_SHM_STALE_HEARTBEAT_NS  2000000000ULL /* 2 seconds */

#ifdef __APPLE__
/* macOS coreaudiod runs sandboxed as _coreaudiod (UID 202); /Users/Shared is readable/writable */
#define B2B_SHM_DEFAULT_PATH        "/Users/Shared/B2BConnect/b2b_connect_master_v1.shm"
#else
#define B2B_SHM_DEFAULT_PATH        "/tmp/b2b_connect_master_v1.shm"
#endif

/* Fixed-size, 64-byte cache-line aligned shared memory layout (131,264 bytes; exact parity with Rust). */
typedef struct B2B_ALIGN64_HEADER {
    /* Cache line 0 (bytes 0..63): immutable metadata + producer heartbeat */
    B2B_ALIGNAS64 uint32_t magic;
    uint32_t version;
    uint32_t sample_rate;
    uint32_t channels;
    uint32_t capacity_frames;
    B2B_ATOMIC_U32 producer_active;
    B2B_ATOMIC_U64 producer_epoch;
    B2B_ATOMIC_U64 producer_heartbeat_ns;
    B2B_ATOMIC_U32 consumer_active;
    uint32_t _pad0[5];

    /* Cache line 1 (bytes 64..127): producer-owned write cursor & overrun counter */
    B2B_ALIGNAS64 B2B_ATOMIC_U64 write_frame_index;
    B2B_ATOMIC_U64 overrun_count;
    uint64_t _pad1[6];

    /* Cache line 2 (bytes 128..191): consumer-owned read cursor & underrun counter */
    B2B_ALIGNAS64 B2B_ATOMIC_U64 read_frame_index;
    B2B_ATOMIC_U64 underrun_count;
    uint64_t _pad2[6];

    /* Bytes 192..131263: interleaved stereo float32 ring samples [L0, R0, L1, R1, ...] */
    B2B_ALIGNAS64 float samples[B2B_SHM_CAPACITY_FRAMES * B2B_SHM_CHANNELS];
} B2BMasterShmV1;

static inline float b2b_shm_sanitize_f32(float v) {
    uint32_t bits = 0;
    memcpy(&bits, &v, sizeof(bits));
    if ((bits & 0x7F800000u) == 0x7F800000u) {
        return 0.0f; /* NaN or +/-Inf */
    }
    return v;
}

static inline int b2b_shm_validate(const B2BMasterShmV1 *shm) {
    if (!shm) return 0;
    return shm->magic == B2B_SHM_MAGIC &&
           shm->version == B2B_SHM_VERSION &&
           shm->sample_rate == B2B_SHM_SAMPLE_RATE &&
           shm->channels == B2B_SHM_CHANNELS &&
           shm->capacity_frames == B2B_SHM_CAPACITY_FRAMES;
}

/* Returns 1 if producer is active and heartbeat is fresh (within stale_threshold_ns), else 0. */
static inline int b2b_shm_is_producer_alive(
    const B2BMasterShmV1 *shm,
    uint64_t now_unix_ns,
    uint64_t stale_threshold_ns
) {
    if (!b2b_shm_validate(shm)) return 0;
    if (B2B_LOAD_ACQ(&shm->producer_active) == 0u) return 0;
    if (now_unix_ns > 0u && stale_threshold_ns > 0u) {
        uint64_t hb = B2B_LOAD_RLX(&shm->producer_heartbeat_ns);
        if (hb > 0u && now_unix_ns > hb && (now_unix_ns - hb) > stale_threshold_ns) {
            return 0;
        }
    }
    return 1;
}

/* Extended wait-free consumer read with stale-heartbeat enforcement and consumer-side
 * epoch realignment after producer sleep/wake or app restart. */
static inline uint32_t b2b_shm_read_frames_ex(
    B2BMasterShmV1 *shm,
    float *dst_interleaved,
    uint32_t num_frames,
    uint64_t now_unix_ns,
    uint64_t *last_seen_epoch
) {
    if (!dst_interleaved || num_frames == 0) return 0;
    if (!b2b_shm_is_producer_alive(shm, now_unix_ns, B2B_SHM_STALE_HEARTBEAT_NS)) {
        memset(dst_interleaved, 0, (size_t)num_frames * B2B_SHM_CHANNELS * sizeof(float));
        return 0;
    }

    uint64_t epoch = B2B_LOAD_ACQ(&shm->producer_epoch);
    uint64_t r = B2B_LOAD_RLX(&shm->read_frame_index);
    uint64_t w = B2B_LOAD_ACQ(&shm->write_frame_index);

    /* Consumer-only cursor realignment on producer sleep/wake or restart epoch bump */
    if (last_seen_epoch && *last_seen_epoch != epoch) {
        *last_seen_epoch = epoch;
        r = w;
        B2B_STORE_REL(&shm->read_frame_index, r);
    }

    /* Guard against corrupt/backwards indices or excessive backlog */
    if (w < r || (w - r) > B2B_SHM_CAPACITY_FRAMES) {
        r = (w > 1024u) ? (w - 1024u) : 0u;
    }

    uint64_t avail = w - r;
    uint32_t to_read = (avail < (uint64_t)num_frames) ? (uint32_t)avail : num_frames;

    for (uint32_t i = 0; i < to_read; i++) {
        uint32_t slot = (uint32_t)((r + i) & B2B_SHM_FRAME_MASK);
        dst_interleaved[i * 2u]      = b2b_shm_sanitize_f32(shm->samples[slot * 2u]);
        dst_interleaved[i * 2u + 1u] = b2b_shm_sanitize_f32(shm->samples[slot * 2u + 1u]);
    }

    if (to_read < num_frames) {
        memset(
            dst_interleaved + (size_t)to_read * B2B_SHM_CHANNELS,
            0,
            (size_t)(num_frames - to_read) * B2B_SHM_CHANNELS * sizeof(float)
        );
        B2B_FETCH_ADD_RLX(&shm->underrun_count, 1u);
    }

    B2B_STORE_REL(&shm->read_frame_index, r + (uint64_t)to_read);
    return to_read;
}

/* Backwards-compatible wait-free consumer read (no wall-clock heartbeat/epoch args). */
static inline uint32_t b2b_shm_read_frames(
    B2BMasterShmV1 *shm,
    float *dst_interleaved,
    uint32_t num_frames
) {
    return b2b_shm_read_frames_ex(shm, dst_interleaved, num_frames, 0u, NULL);
}

#endif /* B2B_SHM_RING_H */
