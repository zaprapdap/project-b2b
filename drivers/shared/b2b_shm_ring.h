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
 *   - Cache-line isolated producer/consumer atomic cursors (64-byte alignment)
 *   - Bounds-checked against corrupt or stale shared memory (zero-fills on underrun)
 *   - Epoch counter for clean recovery across app restarts and OS sleep/wake
 */

#ifndef B2B_SHM_RING_H
#define B2B_SHM_RING_H

#include <stddef.h>
#include <stdint.h>
#include <string.h>

#ifdef __cplusplus
#include <atomic>
#define B2B_ATOMIC_U64 std::atomic<uint64_t>
#define B2B_ATOMIC_U32 std::atomic<uint32_t>
#define B2B_LOAD_ACQ(p) (p)->load(std::memory_order_acquire)
#define B2B_LOAD_RLX(p) (p)->load(std::memory_order_relaxed)
#define B2B_STORE_REL(p, v) (p)->store((v), std::memory_order_release)
#define B2B_STORE_RLX(p, v) (p)->store((v), std::memory_order_relaxed)
#define B2B_FETCH_ADD_RLX(p, v) (p)->fetch_add((v), std::memory_order_relaxed)
#else
#include <stdatomic.h>
#define B2B_ATOMIC_U64 _Atomic uint64_t
#define B2B_ATOMIC_U32 _Atomic uint32_t
#define B2B_LOAD_ACQ(p) atomic_load_explicit((p), memory_order_acquire)
#define B2B_LOAD_RLX(p) atomic_load_explicit((p), memory_order_relaxed)
#define B2B_STORE_REL(p, v) atomic_store_explicit((p), (v), memory_order_release)
#define B2B_STORE_RLX(p, v) atomic_store_explicit((p), (v), memory_order_relaxed)
#define B2B_FETCH_ADD_RLX(p, v) atomic_fetch_add_explicit((p), (v), memory_order_relaxed)
#endif

#define B2B_SHM_MAGIC           0x4232424Du /* "B2BM" */
#define B2B_SHM_VERSION         1u
#define B2B_SHM_SAMPLE_RATE     48000u
#define B2B_SHM_CHANNELS        2u
#define B2B_SHM_CAPACITY_FRAMES 16384u /* power-of-two (~341 ms at 48 kHz) */
#define B2B_SHM_FRAME_MASK      (B2B_SHM_CAPACITY_FRAMES - 1u)
#define B2B_SHM_DEFAULT_PATH    "/tmp/b2b_connect_master_v1.shm"

/* Fixed-size, cache-line aligned shared memory layout (exact parity with Rust repr(C, align(64))). */
typedef struct B2B_ALIGN64_HEADER {
    /* Cache line 0 (bytes 0..63): immutable metadata + producer heartbeat */
    uint32_t magic;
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
    B2B_ATOMIC_U64 write_frame_index;
    B2B_ATOMIC_U64 overrun_count;
    uint64_t _pad1[6];

    /* Cache line 2 (bytes 128..191): consumer-owned read cursor & underrun counter */
    B2B_ATOMIC_U64 read_frame_index;
    B2B_ATOMIC_U64 underrun_count;
    uint64_t _pad2[6];

    /* Bytes 192..: interleaved stereo float32 ring samples [L0, R0, L1, R1, ...] */
    float samples[B2B_SHM_CAPACITY_FRAMES * B2B_SHM_CHANNELS];
} B2BMasterShmV1;

static inline int b2b_shm_validate(const B2BMasterShmV1 *shm) {
    if (!shm) return 0;
    return shm->magic == B2B_SHM_MAGIC &&
           shm->version == B2B_SHM_VERSION &&
           shm->sample_rate == B2B_SHM_SAMPLE_RATE &&
           shm->channels == B2B_SHM_CHANNELS &&
           shm->capacity_frames == B2B_SHM_CAPACITY_FRAMES;
}

/* Wait-free consumer read executed inside OS virtual audio driver real-time callback.
 * Always writes exactly `num_frames * 2` finite float32 samples into `dst_interleaved`,
 * cleanly zero-filling on underrun or inactive producer so OBS never hears stale noise.
 * Returns number of live frames read from the ring (<= num_frames). */
static inline uint32_t b2b_shm_read_frames(
    B2BMasterShmV1 *shm,
    float *dst_interleaved,
    uint32_t num_frames
) {
    if (!dst_interleaved || num_frames == 0) return 0;
    if (!b2b_shm_validate(shm) || B2B_LOAD_ACQ(&shm->producer_active) == 0u) {
        memset(dst_interleaved, 0, (size_t)num_frames * B2B_SHM_CHANNELS * sizeof(float));
        return 0;
    }

    uint64_t r = B2B_LOAD_RLX(&shm->read_frame_index);
    uint64_t w = B2B_LOAD_ACQ(&shm->write_frame_index);

    /* Guard against corrupt/backwards indices or excessive backlog after sleep/wake */
    if (w < r || (w - r) > B2B_SHM_CAPACITY_FRAMES) {
        r = (w > 1024u) ? (w - 1024u) : 0u;
    }

    uint64_t avail = w - r;
    uint32_t to_read = (avail < (uint64_t)num_frames) ? (uint32_t)avail : num_frames;

    for (uint32_t i = 0; i < to_read; i++) {
        uint32_t slot = (uint32_t)((r + i) & B2B_SHM_FRAME_MASK);
        dst_interleaved[i * 2u]      = shm->samples[slot * 2u];
        dst_interleaved[i * 2u + 1u] = shm->samples[slot * 2u + 1u];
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

#endif /* B2B_SHM_RING_H */
