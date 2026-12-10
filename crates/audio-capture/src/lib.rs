// SPDX-License-Identifier: GPL-3.0-or-later
//! Cross-platform audio capture backends, device enumeration, guided setup diagnostics,
//! and hot-unplug recovery for DJ audio interfaces and loopback sources.

use b2b_audio_engine::{ChannelMap, RingProducer, StereoMeter, StereoResampler};
use b2b_audio_protocol::{StereoMeterSnapshot, INTERNAL_SAMPLE_RATE};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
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
    PermissionDenied,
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
            CaptureError::PermissionDenied { platform_hint } => {
                issues.push(AudioSetupDiagnostic {
                    kind: SetupIssueKind::PermissionDenied,
                    summary: "Operating system audio capture permission was denied.".into(),
                    dj_remediation: platform_hint.clone(),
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
            dj_remediation: "Open Settings -> Virtual Audio Device ('B2B Master') and follow the guided installation / repair steps so OBS Studio can capture your combined mix.".into(),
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

/// Open a live OS audio capture source for the given [`CaptureConfig`].
pub fn open_capture_source(config: &CaptureConfig) -> Result<Box<dyn CaptureSource>, CaptureError> {
    #[cfg(target_os = "linux")]
    {
        let src = alsa_backend::AlsaCaptureSource::open(
            &config.device_id,
            config.requested_sample_rate,
            config.channel_map.input_channels.max(1),
        )?;
        Ok(Box::new(src))
    }
    #[cfg(target_os = "macos")]
    {
        let src = coreaudio_backend::CoreAudioCaptureSource::open(config)?;
        Ok(Box::new(src))
    }
    #[cfg(target_os = "windows")]
    {
        let src = wasapi_backend::WasapiCaptureSource::open(config)?;
        Ok(Box::new(src))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = config;
        Err(CaptureError::BackendUnavailable(
            "unsupported operating system".into(),
        ))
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

impl CaptureSource for Box<dyn CaptureSource> {
    fn sample_rate(&self) -> u32 {
        (**self).sample_rate()
    }
    fn channels(&self) -> usize {
        (**self).channels()
    }
    fn read_interleaved(&mut self, dst: &mut [f32]) -> Result<usize, CaptureError> {
        (**self).read_interleaved(dst)
    }
}

/// Adapt `ChannelMap` stride cleanly to the actual hardware channel count (mono, stereo, 4ch/8ch).
fn adapt_channel_map(requested: ChannelMap, actual_channels: usize) -> ChannelMap {
    let ch = actual_channels.max(1);
    if ch == 1 {
        ChannelMap::mono_to_stereo()
    } else if requested.input_channels == ch
        && requested.left_channel < ch
        && requested.right_channel < ch
    {
        requested
    } else {
        ChannelMap {
            input_channels: ch,
            left_channel: requested.left_channel.min(ch - 1),
            right_channel: if requested.right_channel < ch {
                requested.right_channel
            } else {
                1.min(ch - 1)
            },
        }
    }
}

/// Running capture pipeline that pulls from a [`CaptureSource`], maps channels, resamples
/// to canonical 48 kHz stereo `f32`, updates lock-free metering, surfaces real capture errors,
/// and feeds an SPSC ring buffer.
pub struct CaptureStreamHandle {
    stop_flag: Arc<AtomicBool>,
    meter: Arc<Mutex<StereoMeterSnapshot>>,
    last_error: Arc<Mutex<Option<CaptureError>>>,
    thread: Option<JoinHandle<()>>,
}

impl CaptureStreamHandle {
    /// Start a dedicated real-time capture worker feeding `ring_tx`.
    pub fn spawn<S: CaptureSource + 'static>(
        source: S,
        channel_map: ChannelMap,
        ring_tx: RingProducer<f32>,
    ) -> Self {
        Self::spawn_inner(source, channel_map, ring_tx, None)
    }

    /// Open a live OS capture device and spawn its worker with automatic exponential-backoff
    /// USB hot-unplug / sleep-wake reconnection.
    pub fn open_and_spawn(
        config: CaptureConfig,
        ring_tx: RingProducer<f32>,
    ) -> Result<Self, CaptureError> {
        let source = open_capture_source(&config)?;
        let ch_map = config.channel_map;
        let cfg_clone = config.clone();
        Ok(Self::spawn_inner(
            source,
            ch_map,
            ring_tx,
            Some(cfg_clone),
        ))
    }

    fn spawn_inner<S: CaptureSource + 'static>(
        source: S,
        channel_map: ChannelMap,
        mut ring_tx: RingProducer<f32>,
        reconnect_cfg: Option<CaptureConfig>,
    ) -> Self {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let meter_snap = Arc::new(Mutex::new(StereoMeterSnapshot::default()));
        let meter_clone = Arc::clone(&meter_snap);
        let last_error = Arc::new(Mutex::new(None));
        let last_err_clone = Arc::clone(&last_error);

        let thread = thread::Builder::new()
            .name("b2b-audio-capture".into())
            .spawn(move || {
                let mut active_source: Box<dyn CaptureSource> = Box::new(source);
                let mut src_rate = active_source.sample_rate().max(8_000);
                let mut src_ch = active_source.channels().max(1);
                let mut eff_map = adapt_channel_map(channel_map, src_ch);
                let mut resampler = StereoResampler::new(src_rate, INTERNAL_SAMPLE_RATE);
                let mut meter = StereoMeter::new();
                let mut recovery = DeviceRecoveryState::new(
                    reconnect_cfg
                        .as_ref()
                        .map(|c| c.device_id.as_str())
                        .unwrap_or("capture"),
                );

                // Preallocated scratch buffers (480 frames = 10 ms @ 48 kHz, up to 6x upsampling)
                let block_frames = 480usize;
                let mut raw_buf = vec![0.0f32; block_frames * src_ch];
                let mut stereo_buf = vec![0.0f32; block_frames * 2];
                let ratio_ceil = (INTERNAL_SAMPLE_RATE as usize).div_ceil(src_rate as usize).max(1) + 1;
                let mut resampled_buf = vec![0.0f32; block_frames * ratio_ceil.max(6) * 2];

                while !stop_clone.load(Ordering::Relaxed) {
                    match active_source.read_interleaved(&mut raw_buf) {
                        Ok(frames) if frames > 0 => {
                            if recovery.consecutive_failures > 0 {
                                recovery.record_recovered();
                                if let Ok(mut g) = last_err_clone.try_lock() {
                                    *g = None;
                                }
                            }
                            let stereo_frames = eff_map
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
                        Err(err) => {
                            recovery.record_failure();
                            if let Ok(mut g) = last_err_clone.try_lock() {
                                *g = Some(err.clone());
                            }
                            let backoff = recovery.next_backoff();
                            // Sleep in small increments so stop() remains responsive
                            let mut waited = Duration::ZERO;
                            while waited < backoff && !stop_clone.load(Ordering::Relaxed) {
                                let step = Duration::from_millis(25).min(backoff - waited);
                                thread::sleep(step);
                                waited += step;
                            }
                            if stop_clone.load(Ordering::Relaxed) {
                                break;
                            }
                            if let Some(ref cfg) = reconnect_cfg {
                                if let Ok(new_src) = open_capture_source(cfg) {
                                    src_rate = new_src.sample_rate().max(8_000);
                                    src_ch = new_src.channels().max(1);
                                    eff_map = adapt_channel_map(channel_map, src_ch);
                                    resampler = StereoResampler::new(src_rate, INTERNAL_SAMPLE_RATE);
                                    raw_buf.resize(block_frames * src_ch, 0.0);
                                    let rc = (INTERNAL_SAMPLE_RATE as usize)
                                        .div_ceil(src_rate as usize)
                                        .max(1)
                                        + 1;
                                    resampled_buf.resize(block_frames * rc.max(6) * 2, 0.0);
                                    active_source = new_src;
                                    recovery.record_recovered();
                                    if let Ok(mut g) = last_err_clone.try_lock() {
                                        *g = None;
                                    }
                                }
                            }
                        }
                    }
                }
            })
            .expect("spawn audio capture thread");

        Self {
            stop_flag,
            meter: meter_snap,
            last_error,
            thread: Some(thread),
        }
    }

    pub fn meter_snapshot(&self) -> StereoMeterSnapshot {
        self.meter.lock().map(|g| *g).unwrap_or_default()
    }

    pub fn last_error(&self) -> Option<CaptureError> {
        self.last_error.lock().ok().and_then(|g| g.clone())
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
        channels: usize,
        phase: usize,
        limit_frames: usize,
    }

    impl CaptureSource for SyntheticToneSource {
        fn sample_rate(&self) -> u32 {
            self.rate
        }
        fn channels(&self) -> usize {
            self.channels
        }
        fn read_interleaved(&mut self, dst: &mut [f32]) -> Result<usize, CaptureError> {
            if self.phase >= self.limit_frames {
                thread::sleep(Duration::from_millis(5));
                return Ok(0);
            }
            let frames = (dst.len() / self.channels).min(self.limit_frames - self.phase);
            for i in 0..frames {
                let t = (self.phase + i) as f32 / self.rate as f32;
                let base = i * self.channels;
                dst[base] = 0.5 * (std::f32::consts::TAU * 440.0 * t).sin();
                if self.channels > 1 {
                    dst[base + 1] = 0.25 * (std::f32::consts::TAU * 880.0 * t).sin();
                }
                for c in 2..self.channels {
                    dst[base + c] = 0.0;
                }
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
            channels: 2,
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
    fn capture_adapts_mono_and_8khz_6x_upsampling_cleanly() {
        let (tx, rx) = spsc_ring_buffer::<f32>(32_768);
        let src = SyntheticToneSource {
            rate: 8_000,
            channels: 1,
            phase: 0,
            limit_frames: 800, // 100 ms @ 8 kHz -> ~4800 stereo frames = 9600 floats
        };
        let mut handle = CaptureStreamHandle::spawn(src, ChannelMap::stereo_default(), tx);
        thread::sleep(Duration::from_millis(60));
        handle.stop();
        assert!(rx.len() > 9000, "6x upsampling truncated: got {} floats", rx.len());
    }

    #[test]
    fn setup_wizard_diagnostics_detect_exclusive_lock_and_missing_b2b_master() {
        let err = CaptureError::ExclusiveAccessConflict {
            device: "Pioneer DDJ-FLX4".into(),
            hint: "AUDCLNT_E_DEVICE_IN_USE".into(),
        };
        let issues =
            diagnose_capture_setup(None, &StereoMeterSnapshot::default(), Some(&err), false);
        assert!(issues
            .iter()
            .any(|i| i.kind == SetupIssueKind::ExclusiveDeviceLock));
        assert!(issues
            .iter()
            .any(|i| i.kind == SetupIssueKind::VirtualDeviceMissing));
    }

    #[test]
    fn enumerates_os_devices_without_panicking() {
        let _devices = enumerate_input_devices();
    }
}
