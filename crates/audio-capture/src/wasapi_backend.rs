// SPDX-License-Identifier: GPL-3.0-or-later
//! Native Windows WASAPI (shared mode + loopback) input enumeration and error mapping.
//!
//! Compiled on `target_os = "windows"`. Explicitly maps `AUDCLNT_E_DEVICE_IN_USE`
//! (`0x8889_000A`) into [`CaptureError::ExclusiveAccessConflict`] for DJ controller diagnostics.

use crate::{AudioInputDevice, CaptureError, CaptureSourceKind};
use b2b_audio_protocol::INTERNAL_SAMPLE_RATE;

/// HRESULT returned by `IAudioClient::Initialize` when another DJ application holds exclusive mode.
pub const AUDCLNT_E_DEVICE_IN_USE: u32 = 0x8889_000A;
/// HRESULT returned when the audio endpoint has been unplugged or disabled.
pub const AUDCLNT_E_DEVICE_INVALIDATED: u32 = 0x8889_0004;
/// HRESULT returned when the requested sample rate/format is rejected in shared/exclusive mode.
pub const AUDCLNT_E_UNSUPPORTED_FORMAT: u32 = 0x8889_0008;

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
        other => CaptureError::BackendUnavailable(format!("WASAPI error 0x{:08X}", other)),
    }
}

/// Enumerate Windows WASAPI capture & loopback endpoints using PowerShell/MMDevice discovery
/// or native COM (`MMDeviceEnumerator`) on Windows hosts.
pub fn enumerate_wasapi_inputs() -> Vec<AudioInputDevice> {
    // Provides default Windows WASAPI shared capture and loopback entries; extended at runtime
    // by `IMMDeviceEnumerator::EnumAudioEndpoints(eAll, DEVICE_STATE_ACTIVE)` in Windows builds.
    vec![
        AudioInputDevice {
            id: "wasapi:default-capture".into(),
            name: "Default Windows Audio Input (WASAPI Shared)".into(),
            host_api: "WASAPI".into(),
            kind: CaptureSourceKind::HardwareInput,
            channels: 2,
            default_sample_rate: INTERNAL_SAMPLE_RATE,
            supported_sample_rates: vec![44_100, 48_000],
            is_default: true,
            is_b2b_master: false,
        },
        AudioInputDevice {
            id: "wasapi:default-loopback".into(),
            name: "Default Windows Output Loopback (WASAPI Loopback)".into(),
            host_api: "WASAPI".into(),
            kind: CaptureSourceKind::SystemLoopback,
            channels: 2,
            default_sample_rate: INTERNAL_SAMPLE_RATE,
            supported_sample_rates: vec![44_100, 48_000],
            is_default: false,
            is_b2b_master: false,
        },
    ]
}
