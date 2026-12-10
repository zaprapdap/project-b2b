// SPDX-License-Identifier: GPL-3.0-or-later
//! Native Windows WASAPI (shared mode + render loopback) enumeration & live capture backend.
//!
//! Compiled on `target_os = "windows"` via `csrc/wasapi_capture_shim.c`. Explicitly maps
//! `AUDCLNT_E_DEVICE_IN_USE` (`0x8889_000A`) into [`CaptureError::ExclusiveAccessConflict`]
//! and `AUDCLNT_E_DEVICE_INVALIDATED` into [`CaptureError::DeviceDisconnected`].

use crate::{AudioInputDevice, CaptureConfig, CaptureError, CaptureSource, CaptureSourceKind};
use b2b_audio_protocol::INTERNAL_SAMPLE_RATE;
use std::ffi::{c_char, c_int, CStr, CString};
use std::ptr;

/// HRESULT returned by `IAudioClient::Initialize` when another DJ application holds exclusive mode.
pub const AUDCLNT_E_DEVICE_IN_USE: u32 = 0x8889_000A;
/// HRESULT returned when the audio endpoint has been unplugged or disabled.
pub const AUDCLNT_E_DEVICE_INVALIDATED: u32 = 0x8889_0004;
/// HRESULT returned when the requested sample rate/format is rejected in shared/exclusive mode.
pub const AUDCLNT_E_UNSUPPORTED_FORMAT: u32 = 0x8889_0008;
/// HRESULT returned when Windows privacy settings block microphone/capture access.
pub const E_ACCESSDENIED: u32 = 0x8007_0005;

#[repr(C)]
struct B2BWasapiDevInfoRaw {
    id: [c_char; 256],
    name: [c_char; 256],
    sample_rate: u32,
    channels: u16,
    is_loopback: u8,
    is_default: u8,
    is_b2b_master: u8,
}

#[repr(C)]
struct B2BWasapiCaptureRaw {
    _private: [u8; 0],
}

extern "C" {
    fn b2b_wasapi_enumerate_inputs(out: *mut B2BWasapiDevInfoRaw, max_out: u32) -> u32;
    fn b2b_wasapi_capture_open(
        device_id: *const c_char,
        prefer_loopback: c_int,
        out_sample_rate: *mut u32,
        out_channels: *mut u32,
        out_hresult: *mut u32,
    ) -> *mut B2BWasapiCaptureRaw;
    fn b2b_wasapi_capture_read(
        cap: *mut B2BWasapiCaptureRaw,
        dst: *mut f32,
        max_frames: u32,
        out_hresult: *mut u32,
    ) -> i32;
    fn b2b_wasapi_capture_close(cap: *mut B2BWasapiCaptureRaw);
}

/// Translate raw WASAPI HRESULT values into actionable B2B Connect [`CaptureError`] diagnostics.
pub fn map_wasapi_hresult(device: &str, hresult: u32, requested_rate: u32) -> CaptureError {
    match hresult {
        AUDCLNT_E_DEVICE_IN_USE => CaptureError::ExclusiveAccessConflict {
            device: device.to_string(),
            hint: "WASAPI AUDCLNT_E_DEVICE_IN_USE (0x8889000A): another DJ app holds exclusive control".into(),
        },
        AUDCLNT_E_DEVICE_INVALIDATED => CaptureError::DeviceDisconnected(device.to_string()),
        AUDCLNT_E_UNSUPPORTED_FORMAT => CaptureError::SampleRateUnsupported {
            device: device.to_string(),
            requested: requested_rate,
            supported: vec![44_100, 48_000],
        },
        E_ACCESSDENIED => CaptureError::PermissionDenied {
            platform_hint: "Allow desktop apps to access your microphone in Windows Settings -> Privacy & security -> Microphone.".into(),
        },
        other => CaptureError::BackendUnavailable(format!("WASAPI error 0x{:08X}", other)),
    }
}

/// Enumerate real active Windows WASAPI capture & render-loopback endpoints via `IMMDeviceEnumerator`.
pub fn enumerate_wasapi_inputs() -> Vec<AudioInputDevice> {
    let mut raw_buf: Vec<B2BWasapiDevInfoRaw> = (0..64)
        .map(|_| unsafe { std::mem::zeroed() })
        .collect();
    let count = unsafe { b2b_wasapi_enumerate_inputs(raw_buf.as_mut_ptr(), raw_buf.len() as u32) };
    let mut devices = Vec::with_capacity(count as usize);

    for item in raw_buf.iter().take((count as usize).min(raw_buf.len())) {
        let id = unsafe { CStr::from_ptr(item.id.as_ptr()).to_string_lossy().into_owned() };
        let name = unsafe { CStr::from_ptr(item.name.as_ptr()).to_string_lossy().into_owned() };
        let is_b2b = item.is_b2b_master != 0;
        let is_loop = item.is_loopback != 0;
        devices.push(AudioInputDevice {
            id,
            name,
            host_api: "WASAPI".into(),
            kind: if is_b2b {
                CaptureSourceKind::VirtualDevice
            } else if is_loop {
                CaptureSourceKind::SystemLoopback
            } else {
                CaptureSourceKind::HardwareInput
            },
            channels: item.channels.max(1),
            default_sample_rate: if item.sample_rate > 0 {
                item.sample_rate
            } else {
                INTERNAL_SAMPLE_RATE
            },
            supported_sample_rates: vec![44_100, 48_000],
            is_default: item.is_default != 0 && !is_loop,
            is_b2b_master: is_b2b,
        });
    }

    if devices.is_empty() {
        devices.push(AudioInputDevice {
            id: "wasapi:default-capture".into(),
            name: "Default Windows Audio Input (WASAPI Shared)".into(),
            host_api: "WASAPI".into(),
            kind: CaptureSourceKind::HardwareInput,
            channels: 2,
            default_sample_rate: INTERNAL_SAMPLE_RATE,
            supported_sample_rates: vec![44_100, 48_000],
            is_default: true,
            is_b2b_master: false,
        });
        devices.push(AudioInputDevice {
            id: "wasapi:default-loopback".into(),
            name: "Default Windows Output Loopback (WASAPI Loopback)".into(),
            host_api: "WASAPI".into(),
            kind: CaptureSourceKind::SystemLoopback,
            channels: 2,
            default_sample_rate: INTERNAL_SAMPLE_RATE,
            supported_sample_rates: vec![44_100, 48_000],
            is_default: false,
            is_b2b_master: false,
        });
    }

    devices
}

pub struct WasapiCaptureSource {
    raw: *mut B2BWasapiCaptureRaw,
    sample_rate: u32,
    channels: usize,
    device_id: String,
    requested_rate: u32,
}

unsafe impl Send for WasapiCaptureSource {}

impl WasapiCaptureSource {
    pub fn open(config: &CaptureConfig) -> Result<Self, CaptureError> {
        let c_id = CString::new(config.device_id.as_str())
            .map_err(|_| CaptureError::DeviceNotFound(config.device_id.clone()))?;
        let mut sr = INTERNAL_SAMPLE_RATE;
        let mut ch = 2u32;
        let mut hr = 0u32;
        let raw = unsafe {
            b2b_wasapi_capture_open(
                c_id.as_ptr(),
                if config.prefer_loopback { 1 } else { 0 },
                &mut sr,
                &mut ch,
                &mut hr,
            )
        };
        if raw.is_null() {
            return Err(map_wasapi_hresult(
                &config.device_id,
                hr,
                config.requested_sample_rate,
            ));
        }
        Ok(Self {
            raw,
            sample_rate: sr.max(8_000),
            channels: (ch as usize).max(1),
            device_id: config.device_id.clone(),
            requested_rate: config.requested_sample_rate,
        })
    }
}

impl CaptureSource for WasapiCaptureSource {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    fn channels(&self) -> usize {
        self.channels
    }
    fn read_interleaved(&mut self, dst: &mut [f32]) -> Result<usize, CaptureError> {
        let max_frames = (dst.len() / self.channels) as u32;
        if max_frames == 0 {
            return Ok(0);
        }
        let mut hr = 0u32;
        let n = unsafe { b2b_wasapi_capture_read(self.raw, dst.as_mut_ptr(), max_frames, &mut hr) };
        if n < 0 {
            return Err(map_wasapi_hresult(&self.device_id, hr, self.requested_rate));
        }
        Ok(n as usize)
    }
}

impl Drop for WasapiCaptureSource {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { b2b_wasapi_capture_close(self.raw) };
            self.raw = ptr::null_mut();
        }
    }
}
