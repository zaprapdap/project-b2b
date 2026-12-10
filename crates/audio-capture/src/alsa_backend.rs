// SPDX-License-Identifier: GPL-3.0-or-later
//! Real Linux ALSA (`libasound.so.2`) device enumeration and capture stream backend.
//!
//! Uses non-blocking `snd_pcm_wait` polling (so `stop()` never hangs) and automatic
//! format/channel fallback (`FLOAT_LE` -> `S16_LE`, stereo -> mono).

use crate::{AudioInputDevice, CaptureError, CaptureSource, CaptureSourceKind};
use b2b_audio_protocol::INTERNAL_SAMPLE_RATE;
use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void, CStr, CString};
use std::ptr;
use std::sync::OnceLock;

const SND_PCM_STREAM_CAPTURE: c_int = 1;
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
type FnPcmReadi =
    unsafe extern "C" fn(pcm: *mut SndPcm, buffer: *mut c_void, size: c_ulong) -> isize;
type FnPcmRecover = unsafe extern "C" fn(pcm: *mut SndPcm, err: c_int, silent: c_int) -> c_int;

extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn free(ptr: *mut c_void);
}

struct AlsaLib {
    _handle: *mut c_void,
    device_name_hint: FnDeviceNameHint,
    device_name_get_hint: FnDeviceNameGetHint,
    device_name_free_hint: FnDeviceNameFreeHint,
    pcm_open: FnPcmOpen,
    pcm_close: FnPcmClose,
    pcm_set_params: FnPcmSetParams,
    pcm_wait: FnPcmWait,
    pcm_readi: FnPcmReadi,
    pcm_recover: FnPcmRecover,
}

unsafe impl Send for AlsaLib {}
unsafe impl Sync for AlsaLib {}

static ALSA_LIB: OnceLock<Option<AlsaLib>> = OnceLock::new();

fn load_alsa() -> Option<&'static AlsaLib> {
    ALSA_LIB
        .get_or_init(|| unsafe {
            let candidates = ["libasound.so.2", "libasound.so"];
            let mut handle = ptr::null_mut();
            for cand in candidates {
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
            Some(AlsaLib {
                _handle: handle,
                device_name_hint: sym!("snd_device_name_hint", FnDeviceNameHint),
                device_name_get_hint: sym!("snd_device_name_get_hint", FnDeviceNameGetHint),
                device_name_free_hint: sym!("snd_device_name_free_hint", FnDeviceNameFreeHint),
                pcm_open: sym!("snd_pcm_open", FnPcmOpen),
                pcm_close: sym!("snd_pcm_close", FnPcmClose),
                pcm_set_params: sym!("snd_pcm_set_params", FnPcmSetParams),
                pcm_wait: sym!("snd_pcm_wait", FnPcmWait),
                pcm_readi: sym!("snd_pcm_readi", FnPcmReadi),
                pcm_recover: sym!("snd_pcm_recover", FnPcmRecover),
            })
        })
        .as_ref()
}

pub fn enumerate_alsa_capture_devices() -> Vec<AudioInputDevice> {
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
            let is_input = if ioid_ptr.is_null() {
                true // bidirectional
            } else {
                let s = CStr::from_ptr(ioid_ptr).to_string_lossy();
                let ok = s.eq_ignore_ascii_case("Input");
                free(ioid_ptr as *mut c_void);
                ok
            };

            if is_input {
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
                        let is_loop = id.contains("monitor")
                            || id.contains("loop")
                            || label.to_lowercase().contains("loopback");
                        let is_b2b = label.contains("B2B Master");
                        devices.push(AudioInputDevice {
                            is_default: id == "default",
                            kind: if is_b2b {
                                CaptureSourceKind::VirtualDevice
                            } else if is_loop {
                                CaptureSourceKind::SystemLoopback
                            } else {
                                CaptureSourceKind::HardwareInput
                            },
                            id,
                            name: label,
                            host_api: "ALSA".into(),
                            channels: 2,
                            default_sample_rate: INTERNAL_SAMPLE_RATE,
                            supported_sample_rates: vec![44_100, 48_000, 96_000],
                            is_b2b_master: is_b2b,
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

pub struct AlsaCaptureSource {
    lib: &'static AlsaLib,
    pcm: *mut SndPcm,
    sample_rate: u32,
    channels: usize,
    use_s16: bool,
    s16_scratch: Vec<i16>,
    device_name: String,
}

unsafe impl Send for AlsaCaptureSource {}

impl AlsaCaptureSource {
    pub fn open(device_name: &str, sample_rate: u32, channels: usize) -> Result<Self, CaptureError> {
        let lib = load_alsa()
            .ok_or_else(|| CaptureError::BackendUnavailable("libasound.so.2".into()))?;
        let target = if device_name.trim().is_empty() {
            "default"
        } else {
            device_name
        };
        let cname = CString::new(target)
            .map_err(|_| CaptureError::DeviceNotFound(target.to_string()))?;
        let mut pcm: *mut SndPcm = ptr::null_mut();
        let rc = unsafe {
            (lib.pcm_open)(
                &mut pcm,
                cname.as_ptr(),
                SND_PCM_STREAM_CAPTURE,
                SND_PCM_NONBLOCK,
            )
        };
        if rc < 0 || pcm.is_null() {
            if rc == -16 {
                return Err(CaptureError::ExclusiveAccessConflict {
                    device: target.to_string(),
                    hint: "ALSA device is busy (EBUSY)".into(),
                });
            }
            if rc == -13 {
                return Err(CaptureError::PermissionDenied {
                    platform_hint: "ALSA permission denied (add user to 'audio' group)".into(),
                });
            }
            return Err(CaptureError::DeviceNotFound(format!(
                "{} (ALSA rc={})",
                target, rc
            )));
        }

        let latency_us = 20_000;
        let ch_req = channels.clamp(1, 8) as c_uint;
        let attempts: [(c_int, c_uint, bool); 4] = [
            (SND_PCM_FORMAT_FLOAT_LE, ch_req, false),
            (SND_PCM_FORMAT_S16_LE, ch_req, true),
            (SND_PCM_FORMAT_FLOAT_LE, 1, false),
            (SND_PCM_FORMAT_S16_LE, 1, true),
        ];

        let mut chosen = None;
        for (fmt, ch, is_s16) in attempts {
            let set_rc = unsafe {
                (lib.pcm_set_params)(
                    pcm,
                    fmt,
                    SND_PCM_ACCESS_RW_INTERLEAVED,
                    ch,
                    sample_rate as c_uint,
                    1,
                    latency_us,
                )
            };
            if set_rc >= 0 {
                chosen = Some((ch as usize, is_s16));
                break;
            }
        }

        let Some((actual_ch, use_s16)) = chosen else {
            unsafe { (lib.pcm_close)(pcm) };
            return Err(CaptureError::SampleRateUnsupported {
                device: target.to_string(),
                requested: sample_rate,
                supported: vec![44_100, 48_000],
            });
        };

        Ok(Self {
            lib,
            pcm,
            sample_rate,
            channels: actual_ch,
            use_s16,
            s16_scratch: if use_s16 {
                vec![0i16; 1024 * actual_ch]
            } else {
                Vec::new()
            },
            device_name: target.to_string(),
        })
    }
}

impl CaptureSource for AlsaCaptureSource {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    fn channels(&self) -> usize {
        self.channels
    }
    fn read_interleaved(&mut self, dst: &mut [f32]) -> Result<usize, CaptureError> {
        let frames = dst.len() / self.channels;
        if frames == 0 {
            return Ok(0);
        }
        let wait_rc = unsafe { (self.lib.pcm_wait)(self.pcm, 25) };
        if wait_rc == 0 {
            return Ok(0); // timed out cleanly so caller checks stop_flag
        }
        if wait_rc < 0 {
            let rec = unsafe { (self.lib.pcm_recover)(self.pcm, wait_rc, 1) };
            if rec < 0 {
                return Err(CaptureError::DeviceDisconnected(self.device_name.clone()));
            }
            return Ok(0);
        }

        let n = if self.use_s16 {
            let needed = frames * self.channels;
            if self.s16_scratch.len() < needed {
                self.s16_scratch.resize(needed, 0);
            }
            let r = unsafe {
                (self.lib.pcm_readi)(
                    self.pcm,
                    self.s16_scratch.as_mut_ptr() as *mut c_void,
                    frames as c_ulong,
                )
            };
            if r > 0 {
                let samples = (r as usize) * self.channels;
                for i in 0..samples {
                    dst[i] = (self.s16_scratch[i] as f32) / 32768.0;
                }
            }
            r
        } else {
            unsafe {
                (self.lib.pcm_readi)(self.pcm, dst.as_mut_ptr() as *mut c_void, frames as c_ulong)
            }
        };

        if n == -11 {
            // -EAGAIN on non-blocking PCM
            return Ok(0);
        }
        if n < 0 {
            let rec = unsafe { (self.lib.pcm_recover)(self.pcm, n as c_int, 1) };
            if rec < 0 {
                return Err(CaptureError::DeviceDisconnected(self.device_name.clone()));
            }
            return Ok(0);
        }
        Ok(n as usize)
    }
}

impl Drop for AlsaCaptureSource {
    fn drop(&mut self) {
        if !self.pcm.is_null() {
            unsafe { (self.lib.pcm_close)(self.pcm) };
            self.pcm = ptr::null_mut();
        }
    }
}
