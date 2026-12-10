// SPDX-License-Identifier: GPL-3.0-or-later
//! Native macOS Core Audio output device enumeration and live AUHAL stereo playback sink.

use crate::{AudioOutputDevice, PlaybackError, PlaybackSink};
use b2b_audio_protocol::INTERNAL_SAMPLE_RATE;
use std::ffi::{c_char, c_void, CStr, CString};
use std::ptr;

type OSStatus = i32;
type AudioObjectID = u32;
type AudioObjectPropertySelector = u32;
type AudioObjectPropertyScope = u32;
type AudioObjectPropertyElement = u32;

const K_AUDIO_OBJECT_SYSTEM_OBJECT: AudioObjectID = 1;
const K_AUDIO_HARDWARE_PROPERTY_DEVICES: AudioObjectPropertySelector = u32::from_be_bytes(*b"dev#");
const K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE: AudioObjectPropertySelector =
    u32::from_be_bytes(*b"dOut");
const K_AUDIO_DEVICE_PROPERTY_DEVICE_NAME_CFSTRING: AudioObjectPropertySelector =
    u32::from_be_bytes(*b"lnam");
const K_AUDIO_DEVICE_PROPERTY_DEVICE_UID: AudioObjectPropertySelector = u32::from_be_bytes(*b"uid ");
const K_AUDIO_DEVICE_PROPERTY_NOMINAL_SAMPLE_RATE: AudioObjectPropertySelector =
    u32::from_be_bytes(*b"nsrt");
const K_AUDIO_DEVICE_PROPERTY_STREAM_CONFIGURATION: AudioObjectPropertySelector =
    u32::from_be_bytes(*b"slay");
const K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL: AudioObjectPropertyScope = u32::from_be_bytes(*b"glob");
const K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT: AudioObjectPropertyScope = u32::from_be_bytes(*b"outp");
const K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN: AudioObjectPropertyElement = 0;

#[repr(C)]
struct AudioObjectPropertyAddress {
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
    element: AudioObjectPropertyElement,
}

#[repr(C)]
struct AudioBuffer {
    number_channels: u32,
    data_byte_size: u32,
    data: *mut c_void,
}

#[repr(C)]
struct B2BCaPlaybackRaw {
    _private: [u8; 0],
}

extern "C" {
    fn AudioObjectGetPropertyDataSize(
        in_object_id: AudioObjectID,
        in_address: *const AudioObjectPropertyAddress,
        in_qualifier_data_size: u32,
        in_qualifier_data: *const c_void,
        out_data_size: *mut u32,
    ) -> OSStatus;

    fn AudioObjectGetPropertyData(
        in_object_id: AudioObjectID,
        in_address: *const AudioObjectPropertyAddress,
        in_qualifier_data_size: u32,
        in_qualifier_data: *const c_void,
        io_data_size: *mut u32,
        out_data: *mut c_void,
    ) -> OSStatus;

    fn CFStringGetCString(
        the_string: *const c_void,
        buffer: *mut c_char,
        buffer_size: isize,
        encoding: u32,
    ) -> bool;
    fn CFRelease(cf: *const c_void);

    fn b2b_ca_playback_open(
        device_uid: *const c_char,
        requested_rate: u32,
        out_sample_rate: *mut u32,
        out_status: *mut i32,
    ) -> *mut B2BCaPlaybackRaw;
    fn b2b_ca_playback_write(pb: *mut B2BCaPlaybackRaw, stereo: *const f32, num_frames: u32) -> i32;
    fn b2b_ca_playback_close(pb: *mut B2BCaPlaybackRaw);
}

const K_CFSTRING_ENCODING_UTF8: u32 = 0x0800_0100;

unsafe fn read_cfstring_prop(
    dev_id: AudioObjectID,
    selector: AudioObjectPropertySelector,
) -> Option<String> {
    let addr = AudioObjectPropertyAddress {
        selector,
        scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
    let mut cf_str: *const c_void = ptr::null();
    let mut size = std::mem::size_of::<*const c_void>() as u32;
    let status = AudioObjectGetPropertyData(
        dev_id,
        &addr,
        0,
        ptr::null(),
        &mut size,
        (&mut cf_str as *mut *const c_void).cast(),
    );
    if status != 0 || cf_str.is_null() {
        return None;
    }
    let mut buf = [0 as c_char; 256];
    let ok = CFStringGetCString(
        cf_str,
        buf.as_mut_ptr(),
        buf.len() as isize,
        K_CFSTRING_ENCODING_UTF8,
    );
    CFRelease(cf_str);
    if ok {
        Some(CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned())
    } else {
        None
    }
}

pub fn enumerate_coreaudio_outputs() -> Vec<AudioOutputDevice> {
    let mut out = Vec::new();
    unsafe {
        let mut default_out: AudioObjectID = 0;
        let mut def_sz = std::mem::size_of::<AudioObjectID>() as u32;
        let def_addr = AudioObjectPropertyAddress {
            selector: K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE,
            scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let _ = AudioObjectGetPropertyData(
            K_AUDIO_OBJECT_SYSTEM_OBJECT,
            &def_addr,
            0,
            ptr::null(),
            &mut def_sz,
            (&mut default_out as *mut AudioObjectID).cast(),
        );

        let dev_addr = AudioObjectPropertyAddress {
            selector: K_AUDIO_HARDWARE_PROPERTY_DEVICES,
            scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let mut data_size: u32 = 0;
        if AudioObjectGetPropertyDataSize(
            K_AUDIO_OBJECT_SYSTEM_OBJECT,
            &dev_addr,
            0,
            ptr::null(),
            &mut data_size,
        ) != 0
            || data_size == 0
        {
            return out;
        }
        let count = data_size as usize / std::mem::size_of::<AudioObjectID>();
        let mut ids = vec![0u32; count];
        if AudioObjectGetPropertyData(
            K_AUDIO_OBJECT_SYSTEM_OBJECT,
            &dev_addr,
            0,
            ptr::null(),
            &mut data_size,
            ids.as_mut_ptr().cast(),
        ) != 0
        {
            return out;
        }

        for id in ids {
            let stream_addr = AudioObjectPropertyAddress {
                selector: K_AUDIO_DEVICE_PROPERTY_STREAM_CONFIGURATION,
                scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
                element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
            };
            let mut cfg_sz: u32 = 0;
            if AudioObjectGetPropertyDataSize(id, &stream_addr, 0, ptr::null(), &mut cfg_sz) != 0
                || cfg_sz < 4
            {
                continue;
            }
            let mut raw = vec![0u8; cfg_sz as usize];
            if AudioObjectGetPropertyData(
                id,
                &stream_addr,
                0,
                ptr::null(),
                &mut cfg_sz,
                raw.as_mut_ptr().cast(),
            ) != 0
            {
                continue;
            }
            let num_buffers = u32::from_ne_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
            let mut total_ch = 0u16;
            let mut offset = std::mem::align_of::<AudioBuffer>().max(4);
            for _ in 0..num_buffers {
                if offset + std::mem::size_of::<AudioBuffer>() <= raw.len() {
                    let ab = ptr::read_unaligned(raw.as_ptr().add(offset) as *const AudioBuffer);
                    total_ch = total_ch.saturating_add(ab.number_channels as u16);
                    offset += std::mem::size_of::<AudioBuffer>();
                }
            }
            if total_ch == 0 {
                continue;
            }

            let name = read_cfstring_prop(id, K_AUDIO_DEVICE_PROPERTY_DEVICE_NAME_CFSTRING)
                .unwrap_or_else(|| format!("CoreAudio Output {}", id));
            let uid = read_cfstring_prop(id, K_AUDIO_DEVICE_PROPERTY_DEVICE_UID)
                .unwrap_or_else(|| id.to_string());

            let mut rate: f64 = INTERNAL_SAMPLE_RATE as f64;
            let mut rate_sz = std::mem::size_of::<f64>() as u32;
            let rate_addr = AudioObjectPropertyAddress {
                selector: K_AUDIO_DEVICE_PROPERTY_NOMINAL_SAMPLE_RATE,
                scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
                element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
            };
            let _ = AudioObjectGetPropertyData(
                id,
                &rate_addr,
                0,
                ptr::null(),
                &mut rate_sz,
                (&mut rate as *mut f64).cast(),
            );

            out.push(AudioOutputDevice {
                id: uid,
                name,
                host_api: "Core Audio".into(),
                channels: total_ch,
                default_sample_rate: rate.round() as u32,
                is_default: id == default_out,
            });
        }
    }
    out
}

pub struct CoreAudioPlaybackSink {
    raw: *mut B2BCaPlaybackRaw,
    sample_rate: u32,
}

unsafe impl Send for CoreAudioPlaybackSink {}

impl CoreAudioPlaybackSink {
    pub fn open(device_id: &str, sample_rate: u32) -> Result<Self, PlaybackError> {
        let c_uid = CString::new(device_id)
            .map_err(|_| PlaybackError::DeviceNotFound(device_id.to_string()))?;
        let mut actual_sr = sample_rate;
        let mut status = 0i32;
        let raw = unsafe {
            b2b_ca_playback_open(c_uid.as_ptr(), sample_rate, &mut actual_sr, &mut status)
        };
        if raw.is_null() {
            return Err(PlaybackError::BackendUnavailable(format!(
                "Core Audio AUHAL output open failed for '{}' (OSStatus={})",
                device_id, status
            )));
        }
        Ok(Self {
            raw,
            sample_rate: actual_sr.max(8_000),
        })
    }
}

impl PlaybackSink for CoreAudioPlaybackSink {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn write_interleaved(&mut self, stereo_samples: &[f32]) -> Result<usize, PlaybackError> {
        let frames = (stereo_samples.len() / 2) as u32;
        if frames == 0 {
            return Ok(0);
        }
        let n = unsafe { b2b_ca_playback_write(self.raw, stereo_samples.as_ptr(), frames) };
        if n < 0 {
            return Err(PlaybackError::DeviceDisconnected("Core Audio".into()));
        }
        Ok(n as usize)
    }
}

impl Drop for CoreAudioPlaybackSink {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { b2b_ca_playback_close(self.raw) };
            self.raw = ptr::null_mut();
        }
    }
}
