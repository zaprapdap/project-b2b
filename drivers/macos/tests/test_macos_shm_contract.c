/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Portable C11 unit tests for the B2B Master SHM ring ABI, stale heartbeat, epoch wake recovery,
 * and IEEE-754 NaN/Inf sanitization used by the macOS AudioServerPlugIn and Windows bridge. */

#include <assert.h>
#include <math.h>
#include <stdalign.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "b2b_shm_ring.h"

int main(void) {
    assert(alignof(B2BMasterShmV1) == 64);
    assert(sizeof(B2BMasterShmV1) == 131264);
    assert(offsetof(B2BMasterShmV1, write_frame_index) == 64);
    assert(offsetof(B2BMasterShmV1, read_frame_index) == 128);
    assert(offsetof(B2BMasterShmV1, samples) == 192);

    B2BMasterShmV1 *shm = (B2BMasterShmV1 *)aligned_alloc(64, sizeof(B2BMasterShmV1));
    assert(shm != NULL);
    memset(shm, 0, sizeof(B2BMasterShmV1));
    shm->magic = B2B_SHM_MAGIC;
    shm->version = B2B_SHM_VERSION;
    shm->sample_rate = B2B_SHM_SAMPLE_RATE;
    shm->channels = B2B_SHM_CHANNELS;
    shm->capacity_frames = B2B_SHM_CAPACITY_FRAMES;
    B2B_STORE_REL(&shm->producer_active, 1u);
    B2B_STORE_REL(&shm->producer_epoch, 1u);
    B2B_STORE_RLX(&shm->producer_heartbeat_ns, 10000000000ULL); /* 10s */

    /* Write 4 frames including a NaN and +Inf to verify sanitization */
    shm->samples[0] = 0.5f;
    shm->samples[1] = -0.5f;
    shm->samples[2] = NAN;
    shm->samples[3] = INFINITY;
    shm->samples[4] = 0.25f;
    shm->samples[5] = -0.25f;
    shm->samples[6] = 0.1f;
    shm->samples[7] = -0.1f;
    B2B_STORE_REL(&shm->write_frame_index, 4u);

    uint64_t last_epoch = 1u;
    float out[16];
    /* Stale heartbeat (15s vs 10s > 2s threshold) MUST output silence */
    uint32_t stale_r = b2b_shm_read_frames_ex(shm, out, 4u, 15000000000ULL, &last_epoch);
    assert(stale_r == 0u);
    for (int i = 0; i < 8; i++) assert(out[i] == 0.0f);

    /* Fresh heartbeat (11s vs 10s <= 2s threshold) MUST read 4 sanitized frames */
    uint32_t live_r = b2b_shm_read_frames_ex(shm, out, 4u, 11000000000ULL, &last_epoch);
    assert(live_r == 4u);
    assert(fabsf(out[0] - 0.5f) < 1e-6f);
    assert(fabsf(out[1] + 0.5f) < 1e-6f);
    assert(out[2] == 0.0f); /* NaN sanitized */
    assert(out[3] == 0.0f); /* +Inf sanitized */
    assert(fabsf(out[4] - 0.25f) < 1e-6f);

    /* Producer wake bumps epoch ONLY; consumer realigns cursor cleanly without reading stale backlog */
    B2B_STORE_REL(&shm->write_frame_index, 100u);
    B2B_STORE_REL(&shm->producer_epoch, 2u);
    uint32_t wake_r = b2b_shm_read_frames_ex(shm, out, 4u, 11000000000ULL, &last_epoch);
    assert(wake_r == 0u);
    assert(last_epoch == 2u);
    assert(B2B_LOAD_ACQ(&shm->read_frame_index) == 100u);

    free(shm);
    printf("test_macos_shm_contract: ALL PASSED\n");
    return 0;
}
