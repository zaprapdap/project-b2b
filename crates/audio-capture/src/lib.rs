// SPDX-License-Identifier: GPL-3.0-or-later
//! Cross-platform audio capture backends, device enumeration, guided setup diagnostics,
//! and hot-unplug recovery for DJ audio interfaces and loopback sources.

use b2b_audio_engine::{ChannelMap, RingProducer, StereoMeter, StereoResampler};
use b2b_audio_protocol::{StereoMeterSnapshot, INTERNAL_SAMPLE_RATE};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
pub mod alsa_backend;
#[cfg(target_os = "macos")]
pub mod coreaudio_backend;
#[cfg(target_os = "windows")]
pub mod wasapi_backend;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureSourceKind {
    /// Physical line-in, DJ controller capture bus, or audio interface input.
    HardwareInput,
    /// OS render loopback (Windows WASAPI loopback, macOS 14.2+ Core Audio process tap, PipeWire monitor).
    SystemLoopback,
    /// Virtual loopback / B2B Master device.
    VirtualDevice,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioInputDevice {
    pub id: String,
    pub name: String,
    pub host_api: String,
    pub kind: CaptureSourceKind,
    pub channels: u16,
    pub default_sample_rate: u32,
    pub supported_sample_rates: Vec<u32>,
    pub is_default: bool,
    pub is_b2b_master: bool,
}

#[derive(Debug, Clone)]
pub struct CaptureConfig {
    pub device_id: String,
    pub requested_sample_rate: u32,
    pub channel_map: ChannelMap,
    pub buffer_frames: u32,
    pub prefer_loopback: bool,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            device_id: "default".to_string(),
            requested_sample_rate: INTERNAL_SAMPLE_RATE,
            channel_map: ChannelMap::stereo_default(),
            buffer_frames: 256,
            prefer_loopback: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureError {
    DeviceNotFound(String),
    ExclusiveAccessConflict {
        device: String,
        hint: String,
    },
    SampleRateUnsupported {
        device: String,
        requested: u32,
        supported: Vec<u32>,
    },
    PermissionDenied {
        platform_hint: String,
    },
    DeviceDisconnected(String),
    BackendUnavailable(String),
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DeviceNotFound(d) => write!(f, "audio capture device '{}' not found", d),
            Self::ExclusiveAccessConflict { device, hint } => {
                write!(f, "device '{}' is locked in exclusive mode: {}", device, hint)
            }
            Self::SampleRateUnsupported {
                device,
                requested,
                supported,
            } => write!(
                f,
                "device '{}' does not support {} Hz (supported: {:?})",
                device, requested, supported
            ),
            Self::PermissionDenied { platform_hint } => {
                write!(f, "audio capture permission denied: {}", platform_hint)
            }
            Self::DeviceDisconnected(d) => write!(f, "audio capture device '{}' disconnected", d),
            Self::BackendUnavailable(m) => write!(f, "audio capture backend unavailable: {}", m),
        }
    }
}

impl std::error::Error for CaptureError {}

/// Plain-language diagnostic findings surfaced by the Audio Setup Wizard (Section 12.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupIssueKind {
    NoSignalDetected,
    ExclusiveDeviceLock,
    SampleRateMismatch,
    VirtualDeviceMissing,
    InputClipping,
    DeviceDisconnected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioSetupDiagnostic {
    pub kind: SetupIssueKind,
    pub summary: String,
    pub dj_remediation: String,
}

/// Inspect capture state, meter levels, and device capabilities to detect common DJ setup mistakes.
pub fn diagnose_capture_setup(
    device: Option<&AudioInputDevice>,
    meter: &StereoMeterSnapshot,
    capture_err: Option<&CaptureError>,
    virtual_master_available: bool,
) -> Vec<AudioSetupDiagnostic> {
    let mut issues = Vec::new();

    if let Some(err) = capture_err {
        match err {
            CaptureError::ExclusiveAccessConflict { device, .. } => {
                issues.push(AudioSetupDiagnostic {
                    kind: SetupIssueKind::ExclusiveDeviceLock,
                    summary: format!("'{}' is currently locked by another audio app.", device),
                    dj_remediation: "In your DJ software audio settings, disable Exclusive/ASIO-only lock, enable 'PC Master Out' (Rekordbox) or 'Make Audio Available to Other Apps' (Serato), or route master output to a shared audio device.".into(),
                });
            }
            CaptureError::SampleRateUnsupported {
                device,
                requested,
                supported,
            } => {
                issues.push(AudioSetupDiagnostic {
                    kind: SetupIssueKind::SampleRateMismatch,
                    summary: format!(
                        "'{}' rejected {} Hz (device supports {:?} Hz).",
                        device, requested, supported
                    ),
                    dj_remediation: "Set your DJ software and OS sound settings to 48,000 Hz, or allow B2B Connect automatic resampling.".into(),
                });
            }
            CaptureError::DeviceDisconnected(dev) => {
                issues.push(AudioSetupDiagnostic {
                    kind: SetupIssueKind::DeviceDisconnected,
                    summary: format!("Audio interface '{}' was disconnected.", dev),
                    dj_remediation: "Reconnect your DJ controller or audio interface USB cable. B2B Connect will recover automatically once the device reappears.".into(),
                });
            }
            _ => {}
        }
    }

    if let Some(dev) = device {
        if dev.default_sample_rate != INTERNAL_SAMPLE_RATE
            && !dev.supported_sample_rates.contains(&INTERNAL_SAMPLE_RATE)
        {
            issues.push(AudioSetupDiagnostic {
                kind: SetupIssueKind::SampleRateMismatch,
                summary: format!(
                    "'{}' runs at {} Hz instead of 48,000 Hz.",
                    dev.name, dev.default_sample_rate
                ),
                dj_remediation: "B2B Connect will automatically resample to 48,000 Hz. For lowest latency, switch your interface to 48 kHz in OS Sound Settings.".into(),
            });
        }
    }

    if meter.silent && capture_err.is_none() {
        issues.push(AudioSetupDiagnostic {
            kind: SetupIssueKind::NoSignalDetected,
            summary: "No audio signal is arriving from your selected DJ output.".into(),
            dj_remediation: "Play a track in your DJ software with the master volume up and verify that your DJ software's Master Output matches the device selected here.".into(),
        });
    }

    if meter.clip_left || meter.clip_right {
        issues.push(AudioSetupDiagnostic {
            kind: SetupIssueKind::InputClipping,
            summary: "Incoming DJ audio is clipping (hitting 0 dBFS).".into(),
            dj_remediation: "Lower your DJ software Master Output knob by 3–6 dB so peaks stay comfortably below red.".into(),
        });
    }

    if !virtual_master_available {
        issues.push(AudioSetupDiagnostic {
            kind: SetupIssueKind::VirtualDeviceMissing,
            summary: "The 'B2B Master' virtual audio device is not installed or unavailable.".into(),
            dj_remediation: "Open Settings -> Virtual Audio Device and click 'Install / Repair B2B Master' so OBS Studio can capture your combined mix.".into(),
        });
    }

    issues
}

/// Enumerate real audio capture devices available on the current operating system.
pub fn enumerate_input_devices() -> Vec<AudioInputDevice> {
    #[cfg(target_os = "linux")]
    {
        alsa_backend::enumerate_alsa_capture_devices()
    }
    #[cfg(target_os = "macos")]
    {
        coreaudio_backend::enumerate_coreaudio_inputs()
    }
    #[cfg(target_os = "windows")]
    {
        wasapi_backend::enumerate_wasapi_inputs()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        Vec::new()
    }
}

/// Tracks stream health and orchestrates exponential-backoff device recovery after USB unplug / sleep-wake.
#[derive(Debug, Clone)]
pub struct DeviceRecoveryState {
    pub device_id: String,
    pub consecutive_failures: u32,
    pub last_attempt: Option<Instant>,
    pub recovered_count: u64,
}

impl DeviceRecoveryState {
    pub fn new(device_id: impl Into<String>) -> Self {
        Self {
            device_id: device_id.into(),
            consecutive_failures: 0,
            last_attempt: None,
            recovered_count: 0,
        }
    }

    pub fn next_backoff(&self) -> Duration {
        let ms = (250u64 << self.consecutive_failures.min(4)).min(4_000);
        Duration::from_millis(ms)
    }

    pub fn record_failure(&mut self) {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        self.last_attempt = Some(Instant::now());
    }

    pub fn record_recovered(&mut self) {
        if self.consecutive_failures > 0 {
            self.recovered_count += 1;
        }
        self.consecutive_failures = 0;
        self.last_attempt = Some(Instant::now());
    }
}

/// Trait implemented by live OS capture backends (and deterministic test harnesses).
pub trait CaptureSource: Send {
    fn sample_rate(&self) -> u32;
    fn channels(&self) -> usize;
    /// Blocking read of interleaved `f32` audio samples into `dst`. Returns frames read.
    fn read_interleaved(&mut self, dst: &mut [f32]) -> Result<usize, CaptureError>;
}

/// Running capture pipeline that pulls from a [`CaptureSource`], maps channels, resamples
/// to canonical 48 kHz stereo `f32`, updates lock-free metering, and feeds an SPSC ring buffer.
pub struct CaptureStreamHandle {
    stop_flag: Arc<AtomicBool>,
    meter: Arc<std::sync::Mutex<StereoMeterSnapshot>>,
    thread: Option<JoinHandle<()>>,
}

impl CaptureStreamHandle {
    /// Start a dedicated real-time capture worker feeding `ring_tx`.
    pub fn spawn<S: CaptureSource + 'static>(
        mut source: S,
        channel_map: ChannelMap,
        mut ring_tx: RingProducer<f32>,
    ) -> Self {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let meter_snap = Arc::new(std::sync::Mutex::new(StereoMeterSnapshot::default()));
        let meter_clone = Arc::clone(&meter_snap);

        let thread = thread::Builder::new()
            .name("b2b-audio-capture".into())
            .spawn(move || {
                let src_rate = source.sample_rate();
                let src_ch = source.channels().max(1);
                let mut resampler = StereoResampler::new(src_rate, INTERNAL_SAMPLE_RATE);
                let mut meter = StereoMeter::new();

                // Preallocated scratch buffers (zero heap allocation inside capture loop!)
                let block_frames = 256usize;
                let mut raw_buf = vec![0.0f32; block_frames * src_ch];
                let mut stereo_buf = vec![0.0f32; block_frames * 2];
                let mut resampled_buf = vec![0.0f32; block_frames * 4 * 2];

                while !stop_clone.load(Ordering::Relaxed) {
                    match source.read_interleaved(&mut raw_buf) {
                        Ok(frames) if frames > 0 => {
                            let stereo_frames = channel_map
                                .convert_to_stereo(&raw_buf[..frames * src_ch], &mut stereo_buf);
                            let out_frames = resampler.process(
                                &stereo_buf[..stereo_frames * 2],
                                &mut resampled_buf,
                            );
                            let out_slice = &resampled_buf[..out_frames * 2];
                            meter.process_stereo(out_slice);
                            let _ = ring_tx.push_slice(out_slice);
                            if let Ok(mut guard) = meter_clone.try_lock() {
                                *guard = meter.snapshot();
                            }
                        }
                        Ok(_) => thread::sleep(Duration::from_millis(2)),
                        Err(_) => {
                            thread::sleep(Duration::from_millis(25));
                        }
                    }
                }
            })
            .expect("spawn audio capture thread");

        Self {
            stop_flag,
            meter: meter_snap,
            thread: Some(thread),
        }
    }

    pub fn meter_snapshot(&self) -> StereoMeterSnapshot {
        self.meter
            .lock()
            .map(|g| *g)
            .unwrap_or_default()
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for CaptureStreamHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use b2b_audio_engine::spsc_ring_buffer;

    struct SyntheticToneSource {
        rate: u32,
        phase: usize,
        limit_frames: usize,
    }

    impl CaptureSource for SyntheticToneSource {
        fn sample_rate(&self) -> u32 {
            self.rate
        }
        fn channels(&self) -> usize {
            2
        }
        fn read_interleaved(&mut self, dst: &mut [f32]) -> Result<usize, CaptureError> {
            if self.phase >= self.limit_frames {
                thread::sleep(Duration::from_millis(5));
                return Ok(0);
            }
            let frames = (dst.len() / 2).min(self.limit_frames - self.phase);
            for i in 0..frames {
                let t = (self.phase + i) as f32 / self.rate as f32;
                dst[2 * i] = 0.5 * (std::f32::consts::TAU * 440.0 * t).sin();
                dst[2 * i + 1] = 0.25 * (std::f32::consts::TAU * 880.0 * t).sin();
            }
            self.phase += frames;
            Ok(frames)
        }
    }

    #[test]
    fn capture_pipeline_resamples_and_meters_without_drop() {
        let (tx, rx) = spsc_ring_buffer::<f32>(32_768);
        let src = SyntheticToneSource {
            rate: 44_100,
            phase: 0,
            limit_frames: 4410,
        };
        let mut handle = CaptureStreamHandle::spawn(src, ChannelMap::stereo_default(), tx);
        thread::sleep(Duration::from_millis(60));
        let snap = handle.meter_snapshot();
        handle.stop();
        assert!(!snap.silent);
        assert!(rx.len() > 8000, "expected ~9600 stereo floats, got {}", rx.len());
    }

    #[test]
    fn setup_wizard_diagnostics_detect_exclusive_lock_and_missing_b2b_master() {
        let err = CaptureError::ExclusiveAccessConflict {
            device: "Pioneer DDJ-FLX4".into(),
            hint: "AUDCLNT_E_DEVICE_IN_USE".into(),
        };
        let issues = diagnose_capture_setup(None, &StereoMeterSnapshot::default(), Some(&err), false);
        assert!(issues.iter().any(|i| i.kind == SetupIssueKind::ExclusiveDeviceLock));
        assert!(issues.iter().any(|i| i.kind == SetupIssueKind::VirtualDeviceMissing));
    }

    #[test]
    fn enumerates_os_devices_without_panicking() {
        let _devices = enumerate_input_devices();
    }
}
