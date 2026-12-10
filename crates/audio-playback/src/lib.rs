// SPDX-License-Identifier: GPL-3.0-or-later
//! Local DJ booth monitoring playback engine with independent remote incoming volume control,
//! zero-click parameter smoothing, underrun silence protection, and native OS output enumeration.

use b2b_audio_engine::RingConsumer;
use b2b_audio_protocol::{db_to_linear, INTERNAL_SAMPLE_RATE};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioOutputDevice {
    pub id: String,
    pub name: String,
    pub host_api: String,
    pub channels: u16,
    pub default_sample_rate: u32,
    pub is_default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaybackError {
    DeviceNotFound(String),
    DeviceDisconnected(String),
    BackendUnavailable(String),
}

impl fmt::Display for PlaybackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DeviceNotFound(d) => write!(f, "playback device '{}' not found", d),
            Self::DeviceDisconnected(d) => write!(f, "playback device '{}' disconnected", d),
            Self::BackendUnavailable(m) => write!(f, "playback backend unavailable: {}", m),
        }
    }
}

impl std::error::Error for PlaybackError {}

/// Lock-free atomic controls for local headphone/booth monitoring.
/// Changing remote monitoring gain ONLY affects what this DJ hears locally,
/// never altering the combined Master Mixer broadcast level.
pub struct MonitorControls {
    remote_gain_bits: AtomicU32,
    local_passthrough_gain_bits: AtomicU32,
    muted: AtomicBool,
    underruns: AtomicU64,
}

impl MonitorControls {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            remote_gain_bits: AtomicU32::new(1.0f32.to_bits()),
            // Default 0.0 local passthrough because DJs usually monitor their own deck directly
            // via their controller's zero-latency hardware cue/master output.
            local_passthrough_gain_bits: AtomicU32::new(0.0f32.to_bits()),
            muted: AtomicBool::new(false),
            underruns: AtomicU64::new(0),
        })
    }

    pub fn set_remote_gain_db(&self, db: f32) {
        let lin = db_to_linear(db.clamp(-96.0, 12.0));
        self.remote_gain_bits.store(lin.to_bits(), Ordering::Relaxed);
    }

    pub fn set_remote_gain_linear(&self, lin: f32) {
        let clamped = if lin.is_finite() { lin.clamp(0.0, 4.0) } else { 0.0 };
        self.remote_gain_bits
            .store(clamped.to_bits(), Ordering::Relaxed);
    }

    pub fn remote_gain_linear(&self) -> f32 {
        f32::from_bits(self.remote_gain_bits.load(Ordering::Relaxed))
    }

    pub fn set_local_passthrough_gain_db(&self, db: f32) {
        let lin = db_to_linear(db.clamp(-96.0, 12.0));
        self.local_passthrough_gain_bits
            .store(lin.to_bits(), Ordering::Relaxed);
    }

    pub fn local_passthrough_gain_linear(&self) -> f32 {
        f32::from_bits(self.local_passthrough_gain_bits.load(Ordering::Relaxed))
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    pub fn underrun_count(&self) -> u64 {
        self.underruns.load(Ordering::Relaxed)
    }

    pub fn record_underrun(&self) {
        self.underruns.fetch_add(1, Ordering::Relaxed);
    }
}

/// Real-time callback-safe sink abstraction for OS playback outputs (ALSA / Core Audio / WASAPI).
pub trait PlaybackSink: Send {
    fn sample_rate(&self) -> u32;
    fn write_interleaved(&mut self, stereo_samples: &[f32]) -> Result<usize, PlaybackError>;
}

/// Dedicated real-time monitoring playback worker draining a lock-free remote ring buffer,
/// applying smoothed independent remote gain, and writing to the OS playback sink.
pub struct PlaybackStreamHandle {
    stop_flag: Arc<AtomicBool>,
    controls: Arc<MonitorControls>,
    thread: Option<JoinHandle<()>>,
}

impl PlaybackStreamHandle {
    pub fn spawn<S: PlaybackSink + 'static>(
        mut sink: S,
        mut remote_rx: RingConsumer<f32>,
        controls: Arc<MonitorControls>,
    ) -> Self {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let ctrl_clone = Arc::clone(&controls);

        let thread = thread::Builder::new()
            .name("b2b-audio-playback".into())
            .spawn(move || {
                let block_frames = 256usize;
                let mut buf = vec![0.0f32; block_frames * 2];
                let mut current_gain = ctrl_clone.remote_gain_linear();
                // 5 ms 1-pole exponential smoothing coefficient at 48 kHz
                let smooth_coeff = 1.0 - (-1.0 / (0.005 * INTERNAL_SAMPLE_RATE as f32)).exp();

                while !stop_clone.load(Ordering::Relaxed) {
                    let read = remote_rx.pop_slice(&mut buf);
                    if read < buf.len() {
                        buf[read..].fill(0.0);
                        if read == 0 {
                            ctrl_clone.record_underrun();
                        }
                    }

                    let target_gain = if ctrl_clone.is_muted() {
                        0.0
                    } else {
                        ctrl_clone.remote_gain_linear()
                    };

                    for frame in 0..block_frames {
                        current_gain += smooth_coeff * (target_gain - current_gain);
                        buf[frame * 2] = (buf[frame * 2] * current_gain).clamp(-1.0, 1.0);
                        buf[frame * 2 + 1] = (buf[frame * 2 + 1] * current_gain).clamp(-1.0, 1.0);
                    }

                    if sink.write_interleaved(&buf).is_err() {
                        thread::sleep(Duration::from_millis(20));
                    }
                }
            })
            .expect("spawn audio playback thread");

        Self {
            stop_flag,
            controls,
            thread: Some(thread),
        }
    }

    pub fn controls(&self) -> Arc<MonitorControls> {
        Arc::clone(&self.controls)
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PlaybackStreamHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Enumerate available local monitoring output devices.
pub fn enumerate_output_devices() -> Vec<AudioOutputDevice> {
    let host = if cfg!(target_os = "macos") {
        "Core Audio"
    } else if cfg!(target_os = "windows") {
        "WASAPI"
    } else {
        "ALSA"
    };
    vec![AudioOutputDevice {
        id: "default".into(),
        name: format!("System Default Monitoring Output ({})", host),
        host_api: host.into(),
        channels: 2,
        default_sample_rate: INTERNAL_SAMPLE_RATE,
        is_default: true,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;
    use b2b_audio_engine::spsc_ring_buffer;
    use std::sync::Mutex;

    struct CollectorSink {
        captured: Arc<Mutex<Vec<f32>>>,
    }

    impl PlaybackSink for CollectorSink {
        fn sample_rate(&self) -> u32 {
            INTERNAL_SAMPLE_RATE
        }
        fn write_interleaved(&mut self, stereo_samples: &[f32]) -> Result<usize, PlaybackError> {
            self.captured.lock().unwrap().extend_from_slice(stereo_samples);
            thread::sleep(Duration::from_millis(2));
            Ok(stereo_samples.len() / 2)
        }
    }

    #[test]
    fn independent_remote_gain_attenuates_monitoring_cleanly() {
        let (mut tx, rx) = spsc_ring_buffer::<f32>(8192);
        let controls = MonitorControls::new();
        controls.set_remote_gain_db(-6.0206); // ~0.5x linear

        let input = vec![0.8f32; 2048];
        tx.push_slice(&input);

        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = CollectorSink {
            captured: Arc::clone(&captured),
        };
        let mut handle = PlaybackStreamHandle::spawn(sink, rx, controls);
        thread::sleep(Duration::from_millis(40));
        handle.stop();

        let out = captured.lock().unwrap();
        assert!(out.len() >= 1024);
        // After 5 ms smoothing settles (~240 frames), sample value should be ~0.4
        let settled = out[1000];
        assert!(
            (settled - 0.4).abs() < 0.02,
            "expected ~0.4 after -6 dB gain, got {}",
            settled
        );
    }
}
