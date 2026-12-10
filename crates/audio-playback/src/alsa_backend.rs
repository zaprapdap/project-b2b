// SPDX-License-Identifier: GPL-3.0-or-later
//! Real Linux ALSA (`libasound.so.2`) output enumeration and playback stream backend.

use crate::{AudioOutputDevice, PlaybackError, PlaybackSink};
use b2b_audio_protocol::INTERNAL_SAMPLE_RATE;
use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void, CStr, CString};
use std::ptr;
use std::sync::OnceLock;

const SND_PCM_STREAM_PLAYBACK: c_int = 0;
const SND_PCM_NONBLOCK: c_int = 1;
const SND_PCM_FORMAT_S16_LE: c_int = 2;
const SND_PCM_FORMAT_FLOAT_LE: c_int = 14;
const SND_PCM_ACCESS_RW_INTERLEAVED: c_int = 3;

#[repr(C)]
struct SndPcm {
    _private: [u8; 0],
}

type FnDeviceNameHint =
    unsafe extern "C" fn(card: c_int, iface: *const c_char, hints: *mut *mut *mut c_void) -> c_int;
type FnDeviceNameGetHint =
    unsafe extern "C" fn(hint: *const c_void, id: *const c_char) -> *mut c_char;
type FnDeviceNameFreeHint = unsafe extern "C" fn(hints: *mut *mut c_void) -> c_int;
type FnPcmOpen = unsafe extern "C" fn(
    pcmp: *mut *mut SndPcm,
    name: *const c_char,
    stream: c_int,
    mode: c_int,
) -> c_int;
type FnPcmClose = unsafe extern "C" fn(pcm: *mut SndPcm) -> c_int;
type FnPcmSetParams = unsafe extern "C" fn(
    pcm: *mut SndPcm,
    format: c_int,
    access: c_int,
    channels: c_uint,
    rate: c_uint,
    soft_resample: c_int,
    latency: c_uint,
) -> c_int;
type FnPcmWait = unsafe extern "C" fn(pcm: *mut SndPcm, timeout_ms: c_int) -> c_int;
type FnPcmWritei =
    unsafe extern "C" fn(pcm: *mut SndPcm, buffer: *const c_void, size: c_ulong) -> isize;
type FnPcmRecover = unsafe extern "C" fn(pcm: *mut SndPcm, err: c_int, silent: c_int) -> c_int;

extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn free(ptr: *mut c_void);
}

struct AlsaPlayLib {
    _handle: *mut c_void,
    device_name_hint: FnDeviceNameHint,
    device_name_get_hint: FnDeviceNameGetHint,
    device_name_free_hint: FnDeviceNameFreeHint,
    pcm_open: FnPcmOpen,
    pcm_close: FnPcmClose,
    pcm_set_params: FnPcmSetParams,
    pcm_wait: FnPcmWait,
    pcm_writei: FnPcmWritei,
    pcm_recover: FnPcmRecover,
}

unsafe impl Send for AlsaPlayLib {}
unsafe impl Sync for AlsaPlayLib {}

static ALSA_PLAY_LIB: OnceLock<Option<AlsaPlayLib>> = OnceLock::new();

fn load_alsa() -> Option<&'static AlsaPlayLib> {
    ALSA_PLAY_LIB
        .get_or_init(|| unsafe {
            let mut handle = ptr::null_mut();
            for cand in ["libasound.so.2", "libasound.so"] {
                let c = CString::new(cand).unwrap();
                handle = dlopen(c.as_ptr(), 2);
                if !handle.is_null() {
                    break;
                }
            }
            if handle.is_null() {
                return None;
            }
            macro_rules! sym {
                ($n:literal, $t:ty) => {{
                    let c = CString::new($n).unwrap();
                    let p = dlsym(handle, c.as_ptr());
                    if p.is_null() {
                        return None;
                    }
                    std::mem::transmute::<*mut c_void, $t>(p)
                }};
            }
            Some(AlsaPlayLib {
                _handle: handle,
                device_name_hint: sym!("snd_device_name_hint", FnDeviceNameHint),
                device_name_get_hint: sym!("snd_device_name_get_hint", FnDeviceNameGetHint),
                device_name_free_hint: sym!("snd_device_name_free_hint", FnDeviceNameFreeHint),
                pcm_open: sym!("snd_pcm_open", FnPcmOpen),
                pcm_close: sym!("snd_pcm_close", FnPcmClose),
                pcm_set_params: sym!("snd_pcm_set_params", FnPcmSetParams),
                pcm_wait: sym!("snd_pcm_wait", FnPcmWait),
                pcm_writei: sym!("snd_pcm_writei", FnPcmWritei),
                pcm_recover: sym!("snd_pcm_recover", FnPcmRecover),
            })
        })
        .as_ref()
}

pub fn enumerate_alsa_outputs() -> Vec<AudioOutputDevice> {
    let Some(lib) = load_alsa() else {
        return Vec::new();
    };
    let mut devices = Vec::new();
    unsafe {
        let iface = CString::new("pcm").unwrap();
        let mut hints: *mut *mut c_void = ptr::null_mut();
        if (lib.device_name_hint)(-1, iface.as_ptr(), &mut hints) < 0 || hints.is_null() {
            return devices;
        }
        let id_name = CString::new("NAME").unwrap();
        let id_desc = CString::new("DESC").unwrap();
        let id_ioid = CString::new("IOID").unwrap();

        let mut cursor = hints;
        while !(*cursor).is_null() {
            let hint = *cursor;
            let ioid_ptr = (lib.device_name_get_hint)(hint, id_ioid.as_ptr());
            let is_output = if ioid_ptr.is_null() {
                true
            } else {
                let s = CStr::from_ptr(ioid_ptr).to_string_lossy();
                let ok = s.eq_ignore_ascii_case("Output");
                free(ioid_ptr as *mut c_void);
                ok
            };
            if is_output {
                let name_ptr = (lib.device_name_get_hint)(hint, id_name.as_ptr());
                if !name_ptr.is_null() {
                    let id = CStr::from_ptr(name_ptr).to_string_lossy().into_owned();
                    free(name_ptr as *mut c_void);
                    if id != "null" {
                        let desc_ptr = (lib.device_name_get_hint)(hint, id_desc.as_ptr());
                        let label = if !desc_ptr.is_null() {
                            let d = CStr::from_ptr(desc_ptr)
                                .to_string_lossy()
                                .lines()
                                .next()
                                .unwrap_or(&id)
                                .to_string();
                            free(desc_ptr as *mut c_void);
                            d
                        } else {
                            id.clone()
                        };
                        devices.push(AudioOutputDevice {
                            is_default: id == "default",
                            id,
                            name: label,
                            host_api: "ALSA".into(),
                            channels: 2,
                            default_sample_rate: INTERNAL_SAMPLE_RATE,
                        });
                    }
                }
            }
            cursor = cursor.add(1);
        }
        (lib.device_name_free_hint)(hints);
    }
    devices
}

pub struct AlsaPlaybackSink {
    lib: &'static AlsaPlayLib,
    pcm: *mut SndPcm,
    sample_rate: u32,
    use_s16: bool,
    s16_scratch: Vec<i16>,
    device_name: String,
}

unsafe impl Send for AlsaPlaybackSink {}

impl AlsaPlaybackSink {
    pub fn open(device_name: &str, sample_rate: u32) -> Result<Self, PlaybackError> {
        let lib = load_alsa()
            .ok_or_else(|| PlaybackError::BackendUnavailable("libasound.so.2".into()))?;
        let target = if device_name.trim().is_empty() {
            "default"
        } else {
            device_name
        };
        let cname = CString::new(target)
            .map_err(|_| PlaybackError::DeviceNotFound(target.to_string()))?;
        let mut pcm: *mut SndPcm = ptr::null_mut();
        let rc = unsafe {
            (lib.pcm_open)(
                &mut pcm,
                cname.as_ptr(),
                SND_PCM_STREAM_PLAYBACK,
                SND_PCM_NONBLOCK,
            )
        };
        if rc < 0 || pcm.is_null() {
            return Err(PlaybackError::DeviceNotFound(format!(
                "{} (ALSA rc={})",
                target, rc
            )));
        }

        let latency_us = 25_000;
        let use_s16 = if unsafe {
            (lib.pcm_set_params)(
                pcm,
                SND_PCM_FORMAT_FLOAT_LE,
                SND_PCM_ACCESS_RW_INTERLEAVED,
                2,
                sample_rate as c_uint,
                1,
                latency_us,
            )
        } >= 0
        {
            false
        } else if unsafe {
            (lib.pcm_set_params)(
                pcm,
                SND_PCM_FORMAT_S16_LE,
                SND_PCM_ACCESS_RW_INTERLEAVED,
                2,
                sample_rate as c_uint,
                1,
                latency_us,
            )
        } >= 0
        {
            true
        } else {
            unsafe { (lib.pcm_close)(pcm) };
            return Err(PlaybackError::BackendUnavailable(format!(
                "ALSA output '{}' rejected 48 kHz stereo PCM",
                target
            )));
        };

        Ok(Self {
            lib,
            pcm,
            sample_rate,
            use_s16,
            s16_scratch: if use_s16 { vec![0i16; 2048] } else { Vec::new() },
            device_name: target.to_string(),
        })
    }
}

impl PlaybackSink for AlsaPlaybackSink {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn write_interleaved(&mut self, stereo_samples: &[f32]) -> Result<usize, PlaybackError> {
        let frames = stereo_samples.len() / 2;
        if frames == 0 {
            return Ok(0);
        }
        let wait_rc = unsafe { (self.lib.pcm_wait)(self.pcm, 25) };
        if wait_rc == 0 {
            return Ok(0);
        }
        if wait_rc < 0 {
            let rec = unsafe { (self.lib.pcm_recover)(self.pcm, wait_rc, 1) };
            if rec < 0 {
                return Err(PlaybackError::DeviceDisconnected(self.device_name.clone()));
            }
            return Ok(0);
        }

        let n = if self.use_s16 {
            let total = frames * 2;
            if self.s16_scratch.len() < total {
                self.s16_scratch.resize(total, 0);
            }
            for i in 0..total {
                let s = stereo_samples[i];
                let c = if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 };
                self.s16_scratch[i] = (c * 32767.0).round() as i16;
            }
            unsafe {
                (self.lib.pcm_writei)(
                    self.pcm,
                    self.s16_scratch.as_ptr() as *const c_void,
                    frames as c_ulong,
                )
            }
        } else {
            unsafe {
                (self.lib.pcm_writei)(
                    self.pcm,
                    stereo_samples.as_ptr() as *const c_void,
                    frames as c_ulong,
                )
            }
        };

        if n == -11 {
            return Ok(0);
        }
        if n < 0 {
            let rec = unsafe { (self.lib.pcm_recover)(self.pcm, n as c_int, 1) };
            if rec < 0 {
                return Err(PlaybackError::DeviceDisconnected(self.device_name.clone()));
            }
            return Ok(0);
        }
        Ok(n as usize)
    }
}

impl Drop for AlsaPlaybackSink {
    fn drop(&mut self) {
        if !self.pcm.is_null() {
            unsafe { (self.lib.pcm_close)(self.pcm) };
            self.pcm = ptr::null_mut();
        }
    }
}
