// SPDX-License-Identifier: GPL-3.0-or-later
//! Local DJ booth monitoring playback engine with independent remote incoming volume control,
//! optional local passthrough mix, non-48 kHz automatic resampling, zero-click parameter smoothing,
//! underrun silence protection, and native OS output enumeration & live sinks.

use b2b_audio_engine::{RingConsumer, StereoResampler};
use b2b_audio_protocol::{db_to_linear, INTERNAL_SAMPLE_RATE};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[cfg(target_os = "linux")]
pub mod alsa_backend;
#[cfg(target_os = "macos")]
pub mod coreaudio_backend;
#[cfg(target_os = "windows")]
pub mod wasapi_backend;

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

impl PlaybackSink for Box<dyn PlaybackSink> {
    fn sample_rate(&self) -> u32 {
        (**self).sample_rate()
    }
    fn write_interleaved(&mut self, stereo_samples: &[f32]) -> Result<usize, PlaybackError> {
        (**self).write_interleaved(stereo_samples)
    }
}

/// Dedicated real-time monitoring playback worker draining a lock-free remote ring buffer
/// (plus optional local deck passthrough ring), applying smoothed gains, resampling to the
/// sink's native sample rate if != 48 kHz, and writing to the OS playback sink.
pub struct PlaybackStreamHandle {
    stop_flag: Arc<AtomicBool>,
    controls: Arc<MonitorControls>,
    thread: Option<JoinHandle<()>>,
}

impl PlaybackStreamHandle {
    pub fn spawn<S: PlaybackSink + 'static>(
        sink: S,
        remote_rx: RingConsumer<f32>,
        controls: Arc<MonitorControls>,
    ) -> Self {
        Self::spawn_with_local_passthrough(sink, remote_rx, None, controls)
    }

    pub fn spawn_with_local_passthrough<S: PlaybackSink + 'static>(
        mut sink: S,
        mut remote_rx: RingConsumer<f32>,
        mut local_rx: Option<RingConsumer<f32>>,
        controls: Arc<MonitorControls>,
    ) -> Self {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let ctrl_clone = Arc::clone(&controls);

        let thread = thread::Builder::new()
            .name("b2b-audio-playback".into())
            .spawn(move || {
                let sink_rate = sink.sample_rate().max(8_000);
                let mut resampler = if sink_rate != INTERNAL_SAMPLE_RATE {
                    Some(StereoResampler::new(INTERNAL_SAMPLE_RATE, sink_rate))
                } else {
                    None
                };

                let block_frames = 256usize;
                let mut buf = vec![0.0f32; block_frames * 2];
                let mut local_buf = vec![0.0f32; block_frames * 2];
                let out_ratio = (sink_rate as usize).div_ceil(INTERNAL_SAMPLE_RATE as usize).max(1) + 1;
                let mut resampled_buf = vec![0.0f32; block_frames * out_ratio.max(4) * 2];

                let mut current_remote_gain = ctrl_clone.remote_gain_linear();
                let mut current_local_gain = ctrl_clone.local_passthrough_gain_linear();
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

                    let local_read = if let Some(ref mut lrx) = local_rx {
                        let lr = lrx.pop_slice(&mut local_buf);
                        if lr < local_buf.len() {
                            local_buf[lr..].fill(0.0);
                        }
                        lr
                    } else {
                        0
                    };

                    let muted = ctrl_clone.is_muted();
                    let target_remote = if muted {
                        0.0
                    } else {
                        ctrl_clone.remote_gain_linear()
                    };
                    let target_local = if muted {
                        0.0
                    } else {
                        ctrl_clone.local_passthrough_gain_linear()
                    };

                    for frame in 0..block_frames {
                        current_remote_gain += smooth_coeff * (target_remote - current_remote_gain);
                        current_local_gain += smooth_coeff * (target_local - current_local_gain);
                        let rl = buf[frame * 2] * current_remote_gain;
                        let rr = buf[frame * 2 + 1] * current_remote_gain;
                        let (ll, lr) = if local_read > 0 && current_local_gain > 1e-6 {
                            (
                                local_buf[frame * 2] * current_local_gain,
                                local_buf[frame * 2 + 1] * current_local_gain,
                            )
                        } else {
                            (0.0, 0.0)
                        };
                        buf[frame * 2] = (rl + ll).clamp(-1.0, 1.0);
                        buf[frame * 2 + 1] = (rr + lr).clamp(-1.0, 1.0);
                    }

                    let out_slice = if let Some(ref mut rs) = resampler {
                        let out_frames = rs.process(&buf, &mut resampled_buf);
                        &resampled_buf[..out_frames * 2]
                    } else {
                        &buf[..]
                    };

                    if sink.write_interleaved(out_slice).is_err() {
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

/// Enumerate real local monitoring output devices available on the current OS.
pub fn enumerate_output_devices() -> Vec<AudioOutputDevice> {
    #[cfg(target_os = "linux")]
    let devices = alsa_backend::enumerate_alsa_outputs();
    #[cfg(target_os = "macos")]
    let devices = coreaudio_backend::enumerate_coreaudio_outputs();
    #[cfg(target_os = "windows")]
    let devices = wasapi_backend::enumerate_wasapi_outputs();
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    let devices = Vec::new();

    if !devices.is_empty() {
        return devices;
    }

    // Graceful fallback entry on headless CI machines with no physical sound card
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

/// Open a live OS monitoring playback sink for `device_id` (`"default"` uses the OS default output).
pub fn open_playback_sink(
    device_id: &str,
    sample_rate: u32,
) -> Result<Box<dyn PlaybackSink>, PlaybackError> {
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(alsa_backend::AlsaPlaybackSink::open(
            device_id,
            sample_rate,
        )?))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(Box::new(coreaudio_backend::CoreAudioPlaybackSink::open(
            device_id,
            sample_rate,
        )?))
    }
    #[cfg(target_os = "windows")]
    {
        Ok(Box::new(wasapi_backend::WasapiPlaybackSink::open(
            device_id,
            sample_rate,
        )?))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = (device_id, sample_rate);
        Err(PlaybackError::BackendUnavailable(
            "unsupported operating system".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use b2b_audio_engine::spsc_ring_buffer;
    use std::sync::Mutex;

    struct CollectorSink {
        rate: u32,
        captured: Arc<Mutex<Vec<f32>>>,
    }

    impl PlaybackSink for CollectorSink {
        fn sample_rate(&self) -> u32 {
            self.rate
        }
        fn write_interleaved(&mut self, stereo_samples: &[f32]) -> Result<usize, PlaybackError> {
            self.captured.lock().unwrap().extend_from_slice(stereo_samples);
            thread::sleep(Duration::from_millis(2));
            Ok(stereo_samples.len() / 2)
        }
    }

    #[test]
    fn independent_remote_gain_and_local_passthrough_and_44100_resampling() {
        let (mut tx, rx) = spsc_ring_buffer::<f32>(8192);
        let (mut ltx, lrx) = spsc_ring_buffer::<f32>(8192);
        let controls = MonitorControls::new();
        controls.set_remote_gain_db(-6.0206); // ~0.5x linear
        controls.set_local_passthrough_gain_db(-12.0412); // ~0.25x linear

        tx.push_slice(&vec![0.8f32; 2048]); // 0.8 * 0.5 = 0.4
        ltx.push_slice(&vec![0.4f32; 2048]); // 0.4 * 0.25 = 0.1 -> sum = 0.5

        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = CollectorSink {
            rate: 44_100, // exercise non-48 kHz sink resampling!
            captured: Arc::clone(&captured),
        };
        let mut handle =
            PlaybackStreamHandle::spawn_with_local_passthrough(sink, rx, Some(lrx), controls);
        thread::sleep(Duration::from_millis(40));
        handle.stop();

        let out = captured.lock().unwrap();
        assert!(out.len() >= 1000);
        let settled = out[900];
        assert!(
            (settled - 0.5).abs() < 0.03,
            "expected ~0.5 (remote 0.4 + local passthrough 0.1), got {}",
            settled
        );
    }

    #[test]
    fn enumerates_os_outputs_without_panicking() {
        let outs = enumerate_output_devices();
        assert!(!outs.is_empty());
    }
}
