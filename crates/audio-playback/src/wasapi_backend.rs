// SPDX-License-Identifier: GPL-3.0-or-later
//! Native Windows WASAPI output device enumeration and live playback sink.

use crate::{AudioOutputDevice, PlaybackError, PlaybackSink};
use b2b_audio_protocol::INTERNAL_SAMPLE_RATE;
use std::ffi::{c_char, CStr, CString};
use std::ptr;

#[repr(C)]
struct B2BWasapiOutDevInfoRaw {
    id: [c_char; 256],
    name: [c_char; 256],
    sample_rate: u32,
    channels: u16,
    is_default: u8,
}

#[repr(C)]
struct B2BWasapiPlaybackRaw {
    _private: [u8; 0],
}

extern "C" {
    fn b2b_wasapi_enumerate_outputs(out: *mut B2BWasapiOutDevInfoRaw, max_out: u32) -> u32;
    fn b2b_wasapi_playback_open(
        device_id: *const c_char,
        requested_rate: u32,
        out_sample_rate: *mut u32,
        out_hresult: *mut u32,
    ) -> *mut B2BWasapiPlaybackRaw;
    fn b2b_wasapi_playback_write(
        pb: *mut B2BWasapiPlaybackRaw,
        stereo: *const f32,
        num_frames: u32,
        out_hresult: *mut u32,
    ) -> i32;
    fn b2b_wasapi_playback_close(pb: *mut B2BWasapiPlaybackRaw);
}

pub fn enumerate_wasapi_outputs() -> Vec<AudioOutputDevice> {
    let mut raw_buf: Vec<B2BWasapiOutDevInfoRaw> = (0..64)
        .map(|_| unsafe { std::mem::zeroed() })
        .collect();
    let count =
        unsafe { b2b_wasapi_enumerate_outputs(raw_buf.as_mut_ptr(), raw_buf.len() as u32) };
    let mut out = Vec::with_capacity(count as usize);
    for item in raw_buf.iter().take((count as usize).min(raw_buf.len())) {
        let id = unsafe { CStr::from_ptr(item.id.as_ptr()).to_string_lossy().into_owned() };
        let name = unsafe { CStr::from_ptr(item.name.as_ptr()).to_string_lossy().into_owned() };
        out.push(AudioOutputDevice {
            id,
            name,
            host_api: "WASAPI".into(),
            channels: item.channels.max(1),
            default_sample_rate: if item.sample_rate > 0 {
                item.sample_rate
            } else {
                INTERNAL_SAMPLE_RATE
            },
            is_default: item.is_default != 0,
        });
    }
    out
}

pub struct WasapiPlaybackSink {
    raw: *mut B2BWasapiPlaybackRaw,
    sample_rate: u32,
    device_id: String,
}

unsafe impl Send for WasapiPlaybackSink {}

impl WasapiPlaybackSink {
    pub fn open(device_id: &str, sample_rate: u32) -> Result<Self, PlaybackError> {
        let c_id = CString::new(device_id)
            .map_err(|_| PlaybackError::DeviceNotFound(device_id.to_string()))?;
        let mut actual_sr = sample_rate;
        let mut hr = 0u32;
        let raw = unsafe {
            b2b_wasapi_playback_open(c_id.as_ptr(), sample_rate, &mut actual_sr, &mut hr)
        };
        if raw.is_null() {
            return Err(PlaybackError::BackendUnavailable(format!(
                "WASAPI output open failed for '{}' (HRESULT=0x{:08X})",
                device_id, hr
            )));
        }
        Ok(Self {
            raw,
            sample_rate: actual_sr.max(8_000),
            device_id: device_id.to_string(),
        })
    }
}

impl PlaybackSink for WasapiPlaybackSink {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn write_interleaved(&mut self, stereo_samples: &[f32]) -> Result<usize, PlaybackError> {
        let frames = (stereo_samples.len() / 2) as u32;
        if frames == 0 {
            return Ok(0);
        }
        let mut hr = 0u32;
        let n = unsafe {
            b2b_wasapi_playback_write(self.raw, stereo_samples.as_ptr(), frames, &mut hr)
        };
        if n < 0 {
            return Err(PlaybackError::DeviceDisconnected(format!(
                "{} (0x{:08X})",
                self.device_id, hr
            )));
        }
        Ok(n as usize)
    }
}

impl Drop for WasapiPlaybackSink {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { b2b_wasapi_playback_close(self.raw) };
            self.raw = ptr::null_mut();
        }
    }
}
