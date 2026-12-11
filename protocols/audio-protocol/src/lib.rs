// SPDX-License-Identifier: MIT OR CC0-1.0
//! Audio protocol constants, quality profiles, metering types, and RTP framing metadata.

/// Canonical internal audio processing sample rate (Hz).
pub const INTERNAL_SAMPLE_RATE: u32 = 48_000;

/// Canonical internal channel count (stereo L/R).
pub const INTERNAL_CHANNELS: usize = 2;

/// Default Opus packet frame duration in milliseconds.
pub const DEFAULT_FRAME_DURATION_MS: u32 = 20;

/// Samples per channel for a 20 ms frame at 48 kHz (960 frames).
pub const FRAME_SAMPLES_20MS: usize = 960;

/// Samples per channel for a 10 ms frame at 48 kHz (480 frames).
pub const FRAME_SAMPLES_10MS: usize = 480;

/// Standard WebRTC dynamic RTP payload type assigned to Opus 48 kHz stereo DJ music.
pub const OPUS_RTP_PAYLOAD_TYPE: u8 = 111;

/// Dynamic RTP payload type assigned to the independent mono 48 kHz DJ Booth Talkback / Mic stream.
/// Carried on a distinct SSRC so talkback bursts & DTX silence never skew music RTCP telemetry.
pub const OPUS_VOICE_RTP_PAYLOAD_TYPE: u8 = 112;

/// Mono samples for a 20 ms voice frame at 48 kHz (960 samples).
pub const VOICE_FRAME_SAMPLES_20MS: usize = 960;

/// Threshold in dBFS below which an audio stream is considered silent.
pub const SILENCE_THRESHOLD_DBFS: f32 = -60.0;

/// Minimum dBFS floor reported by meters.
pub const METER_FLOOR_DBFS: f32 = -96.0;

/// Supported Opus frame durations at 48 kHz.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpusFrameSize {
    Ms2_5,
    Ms5,
    Ms10,
    Ms20,
}

impl OpusFrameSize {
    /// Returns the number of stereo frames (samples per channel) at 48 kHz.
    pub const fn samples_per_channel(self) -> usize {
        match self {
            Self::Ms2_5 => 120,
            Self::Ms5 => 240,
            Self::Ms10 => 480,
            Self::Ms20 => 960,
        }
    }

    /// Returns interleaved f32 slice length (`samples_per_channel * 2`).
    pub const fn interleaved_len(self) -> usize {
        self.samples_per_channel() * INTERNAL_CHANNELS
    }

    /// Returns duration in milliseconds.
    pub const fn duration_ms(self) -> f32 {
        match self {
            Self::Ms2_5 => 2.5,
            Self::Ms5 => 5.0,
            Self::Ms10 => 10.0,
            Self::Ms20 => 20.0,
        }
    }
}

/// Configurable audio quality profile (Section 5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioQualityProfile {
    /// Stereo, 48 kHz, Opus ~160 kbps (128–192 kbps target), balanced latency.
    Performance,
    /// Stereo, 48 kHz, Opus ~288 kbps (256–320 kbps target), maximum musical fidelity.
    HighQuality,
    /// Adaptive Opus bitrate (64–128 kbps), stronger FEC & wider jitter buffer.
    UnstableConnection,
}

/// Concrete encoding and buffering targets derived from an [`AudioQualityProfile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioProfileConfig {
    pub profile: AudioQualityProfile,
    pub target_bitrate_bps: u32,
    pub min_bitrate_bps: u32,
    pub max_bitrate_bps: u32,
    pub frame_size: OpusFrameSize,
    pub complexity: u32,
    pub inband_fec: bool,
    pub initial_expected_loss_pct: u32,
    pub jitter_min_ms: u32,
    pub jitter_target_ms: u32,
    pub jitter_max_ms: u32,
}

impl AudioQualityProfile {
    pub const fn config(self) -> AudioProfileConfig {
        match self {
            Self::Performance => AudioProfileConfig {
                profile: self,
                target_bitrate_bps: 160_000,
                min_bitrate_bps: 96_000,
                max_bitrate_bps: 192_000,
                frame_size: OpusFrameSize::Ms20,
                complexity: 8,
                inband_fec: true,
                initial_expected_loss_pct: 2,
                jitter_min_ms: 20,
                jitter_target_ms: 40,
                jitter_max_ms: 120,
            },
            Self::HighQuality => AudioProfileConfig {
                profile: self,
                target_bitrate_bps: 288_000,
                min_bitrate_bps: 192_000,
                max_bitrate_bps: 320_000,
                frame_size: OpusFrameSize::Ms20,
                complexity: 10,
                inband_fec: true,
                initial_expected_loss_pct: 1,
                jitter_min_ms: 20,
                jitter_target_ms: 40,
                jitter_max_ms: 120,
            },
            Self::UnstableConnection => AudioProfileConfig {
                profile: self,
                target_bitrate_bps: 112_000,
                min_bitrate_bps: 64_000,
                max_bitrate_bps: 128_000,
                frame_size: OpusFrameSize::Ms20,
                complexity: 8,
                inband_fec: true,
                initial_expected_loss_pct: 10,
                jitter_min_ms: 60,
                jitter_target_ms: 100,
                jitter_max_ms: 240,
            },
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Performance => "performance",
            Self::HighQuality => "high_quality",
            Self::UnstableConnection => "unstable_connection",
        }
    }

    pub fn from_str_name(s: &str) -> Option<Self> {
        match s {
            "performance" => Some(Self::Performance),
            "high_quality" => Some(Self::HighQuality),
            "unstable_connection" => Some(Self::UnstableConnection),
            _ => None,
        }
    }
}

/// Real-time stereo metering snapshot for UI and diagnostics.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StereoMeterSnapshot {
    pub rms_left_db: f32,
    pub rms_right_db: f32,
    pub peak_left_db: f32,
    pub peak_right_db: f32,
    pub clip_left: bool,
    pub clip_right: bool,
    pub clip_count: u64,
    pub silent: bool,
}

impl Default for StereoMeterSnapshot {
    fn default() -> Self {
        Self {
            rms_left_db: METER_FLOOR_DBFS,
            rms_right_db: METER_FLOOR_DBFS,
            peak_left_db: METER_FLOOR_DBFS,
            peak_right_db: METER_FLOOR_DBFS,
            clip_left: false,
            clip_right: false,
            clip_count: 0,
            silent: true,
        }
    }
}

/// Real-time audio buffer and stream health telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AudioBufferHealth {
    pub current_depth_ms: f32,
    pub target_depth_ms: f32,
    pub underrun_count: u64,
    pub overrun_count: u64,
    pub plc_frames_generated: u64,
    pub fec_frames_recovered: u64,
    pub late_packets_dropped: u64,
    pub dropout_events: u64,
    pub drift_compensation_ppm: f32,
}

/// Convert linear sample amplitude to dBFS, clamped at [`METER_FLOOR_DBFS`].
#[inline]
pub fn linear_to_dbfs(linear: f32) -> f32 {
    if !linear.is_finite() || linear <= 1e-5 {
        METER_FLOOR_DBFS
    } else {
        (20.0 * linear.log10()).max(METER_FLOOR_DBFS)
    }
}

/// Convert dB gain to linear multiplier (`<= -96 dB` maps cleanly to `0.0`).
#[inline]
pub fn db_to_linear(db: f32) -> f32 {
    if !db.is_finite() || db <= METER_FLOOR_DBFS {
        0.0
    } else {
        10.0_f32.powf(db / 20.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_targets_stay_in_spec() {
        let perf = AudioQualityProfile::Performance.config();
        assert!((128_000..=192_000).contains(&perf.target_bitrate_bps));
        let hq = AudioQualityProfile::HighQuality.config();
        assert!((256_000..=320_000).contains(&hq.target_bitrate_bps));
        let unstable = AudioQualityProfile::UnstableConnection.config();
        assert!(unstable.jitter_target_ms > perf.jitter_target_ms);
        assert!(unstable.inband_fec);
    }

    #[test]
    fn db_conversions_roundtrip() {
        assert!((linear_to_dbfs(1.0) - 0.0).abs() < 1e-4);
        assert!((linear_to_dbfs(0.5) - (-6.0206)).abs() < 0.01);
        assert_eq!(db_to_linear(-100.0), 0.0);
        assert!((db_to_linear(0.0) - 1.0).abs() < 1e-6);
    }
}
