// SPDX-License-Identifier: GPL-3.0-or-later
// C ABI bridge around the official Ableton Link 4.1.1 C++17 SDK (GPL-2.0-or-later).
// Strictly exception-safe: no C++ exception may ever unwind across the FFI boundary.

#include <ableton/Link.hpp>

#include <chrono>
#include <cmath>
#include <cstdint>
#include <new>

extern "C" {

typedef struct B2BLinkHandle B2BLinkHandle;

typedef struct B2BLinkSnapshot {
  double tempo;
  double beat;
  double phase;
  int64_t time_us;
  uint64_t num_peers;
  uint8_t is_playing;
  uint8_t enabled;
} B2BLinkSnapshot;

struct B2BLinkHandle {
  ableton::Link link;
  explicit B2BLinkHandle(double initial_bpm) : link(initial_bpm) {}
};

static double clamp_bpm(double bpm) {
  if (!std::isfinite(bpm)) {
    return 120.0;
  }
  if (bpm < 20.0) {
    return 20.0;
  }
  if (bpm > 300.0) {
    return 300.0;
  }
  return bpm;
}

static double clamp_quantum(double quantum) {
  if (!std::isfinite(quantum) || quantum < 1.0) {
    return 4.0;
  }
  if (quantum > 16.0) {
    return 16.0;
  }
  return quantum;
}

B2BLinkHandle* b2b_link_create(double initial_bpm) {
  try {
    return new (std::nothrow) B2BLinkHandle(clamp_bpm(initial_bpm));
  } catch (...) {
    return nullptr;
  }
}

void b2b_link_destroy(B2BLinkHandle* handle) {
  if (handle == nullptr) {
    return;
  }
  try {
    handle->link.enable(false);
    delete handle;
  } catch (...) {
    // Never unwind across extern "C"
  }
}

void b2b_link_enable(B2BLinkHandle* handle, uint8_t enabled) {
  if (handle == nullptr) {
    return;
  }
  try {
    handle->link.enable(enabled != 0);
  } catch (...) {
  }
}

uint8_t b2b_link_is_enabled(const B2BLinkHandle* handle) {
  if (handle == nullptr) {
    return 0;
  }
  try {
    return handle->link.isEnabled() ? 1 : 0;
  } catch (...) {
    return 0;
  }
}

uint64_t b2b_link_num_peers(const B2BLinkHandle* handle) {
  if (handle == nullptr) {
    return 0;
  }
  try {
    return static_cast<uint64_t>(handle->link.numPeers());
  } catch (...) {
    return 0;
  }
}

void b2b_link_capture_app_state(const B2BLinkHandle* handle,
                                double quantum,
                                B2BLinkSnapshot* out_snap) {
  if (out_snap == nullptr) {
    return;
  }
  out_snap->tempo = 0.0;
  out_snap->beat = 0.0;
  out_snap->phase = 0.0;
  out_snap->time_us = 0;
  out_snap->num_peers = 0;
  out_snap->is_playing = 0;
  out_snap->enabled = 0;

  if (handle == nullptr) {
    return;
  }

  try {
    const double q = clamp_quantum(quantum);
    const auto now = handle->link.clock().micros();
    const auto state = handle->link.captureAppSessionState();
    out_snap->tempo = state.tempo();
    out_snap->beat = state.beatAtTime(now, q);
    out_snap->phase = state.phaseAtTime(now, q);
    out_snap->time_us = static_cast<int64_t>(now.count());
    out_snap->num_peers = static_cast<uint64_t>(handle->link.numPeers());
    out_snap->is_playing = state.isPlaying() ? 1 : 0;
    out_snap->enabled = handle->link.isEnabled() ? 1 : 0;
  } catch (...) {
  }
}

uint8_t b2b_link_set_tempo_and_phase(B2BLinkHandle* handle,
                                     double bpm,
                                     double target_bar_phase,
                                     double quantum,
                                     uint8_t force_phase) {
  if (handle == nullptr || !std::isfinite(bpm)) {
    return 0;
  }

  try {
    const double safe_bpm = clamp_bpm(bpm);
    const double q = clamp_quantum(quantum);
    const auto now = handle->link.clock().micros();
    auto state = handle->link.captureAppSessionState();

    bool dirty = false;
    uint8_t phase_nudged = 0;

    if (std::fabs(state.tempo() - safe_bpm) > 1e-4) {
      state.setTempo(safe_bpm, now);
      dirty = true;
    }

    if (force_phase != 0 && std::isfinite(target_bar_phase)) {
      const double cur_phase = state.phaseAtTime(now, q);
      double target = std::fmod(target_bar_phase, q);
      if (target < 0.0) {
        target += q;
      }
      double diff = target - cur_phase;
      if (diff > q * 0.5) {
        diff -= q;
      } else if (diff < -q * 0.5) {
        diff += q;
      }
      // Only nudge when phase diverges by > 0.08 beats (~37 ms @ 128 BPM) to keep playback smooth
      if (std::fabs(diff) > 0.08) {
        const double aligned_beat = state.beatAtTime(now, q) + diff;
        state.forceBeatAtTime(aligned_beat, now, q);
        dirty = true;
        phase_nudged = 1;
      }
    }

    if (dirty) {
      handle->link.commitAppSessionState(state);
    }
    return phase_nudged;
  } catch (...) {
    return 0;
  }
}

} // extern "C"
