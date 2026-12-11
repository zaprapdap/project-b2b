// SPDX-License-Identifier: GPL-3.0-or-later
//! Real-time Opus stereo music encoder and decoder backed by Xiph.org `libopus`.
//!
//! Uses runtime dynamic loading (`dlopen` on Unix, `LoadLibraryA` on Windows) so the
//! crate links cleanly against system-installed or app-bundled `libopus` (`libopus.so.0`,
//! `libopus.0.dylib`, `opus.dll`) without requiring `-dev` header packages at compile time.

use b2b_audio_protocol::{
    AudioProfileConfig, AudioQualityProfile, OpusFrameSize, INTERNAL_CHANNELS, INTERNAL_SAMPLE_RATE,
};
use std::ffi::{c_char, c_float, c_int, c_uchar, c_void, CStr, CString};
use std::fmt;
use std::ptr;
use std::sync::OnceLock;

// Verified official libopus C API constants from Xiph.org `opus_defines.h`.
const OPUS_OK: c_int = 0;
const OPUS_APPLICATION_VOIP: c_int = 2048;
const OPUS_APPLICATION_AUDIO: c_int = 2049;
const OPUS_SIGNAL_VOICE: c_int = 3001;
const OPUS_SIGNAL_MUSIC: c_int = 3002;
const OPUS_BANDWIDTH_FULLBAND: c_int = 1105;

const OPUS_SET_BITRATE_REQUEST: c_int = 4002;
const OPUS_GET_BITRATE_REQUEST: c_int = 4003;
const OPUS_SET_VBR_REQUEST: c_int = 4006;
const OPUS_SET_BANDWIDTH_REQUEST: c_int = 4008;
const OPUS_SET_COMPLEXITY_REQUEST: c_int = 4010;
const OPUS_SET_INBAND_FEC_REQUEST: c_int = 4012;
const OPUS_SET_PACKET_LOSS_PERC_REQUEST: c_int = 4014;
const OPUS_SET_DTX_REQUEST: c_int = 4016;
const OPUS_SET_FORCE_CHANNELS_REQUEST: c_int = 4022;
const OPUS_SET_SIGNAL_REQUEST: c_int = 4024;
const OPUS_GET_LOOKAHEAD_REQUEST: c_int = 4027;
const OPUS_RESET_STATE: c_int = 4028;

#[repr(C)]
struct OpusEncoderRaw {
    _private: [u8; 0],
}

#[repr(C)]
struct OpusDecoderRaw {
    _private: [u8; 0],
}

type FnEncoderCreate =
    unsafe extern "C" fn(fs: i32, channels: c_int, application: c_int, error: *mut c_int) -> *mut OpusEncoderRaw;
type FnEncoderDestroy = unsafe extern "C" fn(st: *mut OpusEncoderRaw);
type FnEncodeFloat = unsafe extern "C" fn(
    st: *mut OpusEncoderRaw,
    pcm: *const c_float,
    frame_size: c_int,
    data: *mut c_uchar,
    max_data_bytes: i32,
) -> i32;
type FnEncoderCtlInt = unsafe extern "C" fn(st: *mut OpusEncoderRaw, request: c_int, ...) -> c_int;

type FnDecoderCreate =
    unsafe extern "C" fn(fs: i32, channels: c_int, error: *mut c_int) -> *mut OpusDecoderRaw;
type FnDecoderDestroy = unsafe extern "C" fn(st: *mut OpusDecoderRaw);
type FnDecodeFloat = unsafe extern "C" fn(
    st: *mut OpusDecoderRaw,
    data: *const c_uchar,
    len: i32,
    pcm: *mut c_float,
    frame_size: c_int,
    decode_fec: c_int,
) -> c_int;
type FnDecoderCtl = unsafe extern "C" fn(st: *mut OpusDecoderRaw, request: c_int, ...) -> c_int;
type FnGetVersionString = unsafe extern "C" fn() -> *const c_char;
type FnStrerror = unsafe extern "C" fn(error: c_int) -> *const c_char;

struct OpusLib {
    _handle: *mut c_void,
    encoder_create: FnEncoderCreate,
    encoder_destroy: FnEncoderDestroy,
    encode_float: FnEncodeFloat,
    encoder_ctl: FnEncoderCtlInt,
    decoder_create: FnDecoderCreate,
    decoder_destroy: FnDecoderDestroy,
    decode_float: FnDecodeFloat,
    decoder_ctl: FnDecoderCtl,
    get_version_string: FnGetVersionString,
    strerror: FnStrerror,
}

// SAFETY: libopus function pointers are immutable process-global symbols once loaded.
unsafe impl Send for OpusLib {}
unsafe impl Sync for OpusLib {}

#[cfg(unix)]
extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

#[cfg(unix)]
const RTLD_NOW: c_int = 2;

#[cfg(windows)]
extern "system" {
    fn LoadLibraryA(lp_lib_file_name: *const c_char) -> *mut c_void;
    fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const c_char) -> *mut c_void;
}

static OPUS_LIB: OnceLock<Result<OpusLib, String>> = OnceLock::new();

fn load_opus_lib() -> Result<&'static OpusLib, CodecError> {
    let res = OPUS_LIB.get_or_init(|| unsafe {
        let mut candidates: Vec<String> = Vec::new();
        if cfg!(target_os = "macos") {
            // Prefer self-contained app-bundle dylibs (`B2B Connect.app/Contents/Frameworks/`)
            if let Ok(exe) = std::env::current_exe() {
                if let Some(dir) = exe.parent() {
                    let fw = dir.join("..").join("Frameworks");
                    candidates.push(fw.join("libopus.0.dylib").to_string_lossy().into_owned());
                    candidates.push(fw.join("libopus.dylib").to_string_lossy().into_owned());
                }
            }
            for c in [
                "@executable_path/../Frameworks/libopus.0.dylib",
                "@executable_path/../Frameworks/libopus.dylib",
                "libopus.0.dylib",
                "libopus.dylib",
                "/opt/homebrew/lib/libopus.0.dylib",
                "/usr/local/lib/libopus.0.dylib",
            ] {
                candidates.push(c.to_string());
            }
        } else if cfg!(target_os = "windows") {
            for c in ["opus.dll", "libopus-0.dll", "libopus.dll"] {
                candidates.push(c.to_string());
            }
        } else {
            for c in [
                "libopus.so.0",
                "libopus.so",
                "/usr/lib/x86_64-linux-gnu/libopus.so.0",
                "/usr/lib/aarch64-linux-gnu/libopus.so.0",
            ] {
                candidates.push(c.to_string());
            }
        }

        let mut handle: *mut c_void = ptr::null_mut();
        for cand in &candidates {
            let Ok(cname) = CString::new(cand.as_str()) else {
                continue;
            };
            #[cfg(unix)]
            {
                handle = dlopen(cname.as_ptr(), RTLD_NOW);
            }
            #[cfg(windows)]
            {
                handle = LoadLibraryA(cname.as_ptr());
            }
            if !handle.is_null() {
                break;
            }
        }
        if handle.is_null() {
            return Err(format!(
                "failed to load libopus shared library (tried {:?})",
                candidates
            ));
        }

        macro_rules! load_sym {
            ($name:literal, $ty:ty) => {{
                let cname = CString::new($name).unwrap();
                #[cfg(unix)]
                let sym = dlsym(handle, cname.as_ptr());
                #[cfg(windows)]
                let sym = GetProcAddress(handle, cname.as_ptr());
                if sym.is_null() {
                    return Err(format!("missing libopus symbol '{}'", $name));
                }
                std::mem::transmute::<*mut c_void, $ty>(sym)
            }};
        }

        Ok(OpusLib {
            _handle: handle,
            encoder_create: load_sym!("opus_encoder_create", FnEncoderCreate),
            encoder_destroy: load_sym!("opus_encoder_destroy", FnEncoderDestroy),
            encode_float: load_sym!("opus_encode_float", FnEncodeFloat),
            encoder_ctl: load_sym!("opus_encoder_ctl", FnEncoderCtlInt),
            decoder_create: load_sym!("opus_decoder_create", FnDecoderCreate),
            decoder_destroy: load_sym!("opus_decoder_destroy", FnDecoderDestroy),
            decode_float: load_sym!("opus_decode_float", FnDecodeFloat),
            decoder_ctl: load_sym!("opus_decoder_ctl", FnDecoderCtl),
            get_version_string: load_sym!("opus_get_version_string", FnGetVersionString),
            strerror: load_sym!("opus_strerror", FnStrerror),
        })
    });

    match res {
        Ok(lib) => Ok(lib),
        Err(msg) => Err(CodecError::LibraryLoad(msg.clone())),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodecError {
    LibraryLoad(String),
    OpusCode { code: i32, detail: String },
    InvalidBufferSize { expected: usize, actual: usize },
}

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LibraryLoad(m) => write!(f, "libopus load error: {}", m),
            Self::OpusCode { code, detail } => write!(f, "libopus error {}: {}", code, detail),
            Self::InvalidBufferSize { expected, actual } => {
                write!(f, "invalid PCM buffer length: expected {}, got {}", expected, actual)
            }
        }
    }
}

impl std::error::Error for CodecError {}

fn opus_err(lib: &OpusLib, code: c_int) -> CodecError {
    let detail = unsafe {
        let ptr = (lib.strerror)(code);
        if ptr.is_null() {
            "unknown opus error".to_string()
        } else {
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    };
    CodecError::OpusCode { code, detail }
}

/// Returns the loaded `libopus` version string (e.g., `"libopus 1.4"`).
pub fn opus_version() -> Result<String, CodecError> {
    let lib = load_opus_lib()?;
    let ptr = unsafe { (lib.get_version_string)() };
    if ptr.is_null() {
        return Ok("libopus (unknown)".to_string());
    }
    Ok(unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() })
}

/// Real-time 48 kHz Stereo Opus Music Encoder.
///
/// Configured specifically for DJ music streams: fullband, stereo locked, music signal bias,
/// DTX disabled (so quiet breakdowns/reverb tails never abruptly gate), and in-band FEC enabled.
pub struct OpusMusicEncoder {
    lib: &'static OpusLib,
    raw: *mut OpusEncoderRaw,
    config: AudioProfileConfig,
    current_bitrate_bps: u32,
}

// SAFETY: An OpusEncoderRaw instance is owned exclusively by one OpusMusicEncoder and
// requires `&mut self` for all mutations.
unsafe impl Send for OpusMusicEncoder {}

impl OpusMusicEncoder {
    pub fn new(profile: AudioQualityProfile) -> Result<Self, CodecError> {
        let lib = load_opus_lib()?;
        let config = profile.config();
        let mut err: c_int = OPUS_OK;
        let raw = unsafe {
            (lib.encoder_create)(
                INTERNAL_SAMPLE_RATE as i32,
                INTERNAL_CHANNELS as c_int,
                OPUS_APPLICATION_AUDIO,
                &mut err,
            )
        };
        if raw.is_null() || err != OPUS_OK {
            return Err(opus_err(lib, err));
        }

        let mut enc = Self {
            lib,
            raw,
            config,
            current_bitrate_bps: config.target_bitrate_bps,
        };
        enc.apply_config(config)?;
        Ok(enc)
    }

    pub fn apply_profile(&mut self, profile: AudioQualityProfile) -> Result<(), CodecError> {
        self.apply_config(profile.config())
    }

    pub fn apply_config(&mut self, cfg: AudioProfileConfig) -> Result<(), CodecError> {
        self.config = cfg;
        self.ctl_set(OPUS_SET_SIGNAL_REQUEST, OPUS_SIGNAL_MUSIC)?;
        self.ctl_set(OPUS_SET_BANDWIDTH_REQUEST, OPUS_BANDWIDTH_FULLBAND)?;
        self.ctl_set(OPUS_SET_FORCE_CHANNELS_REQUEST, INTERNAL_CHANNELS as i32)?;
        self.ctl_set(OPUS_SET_VBR_REQUEST, 1)?;
        self.ctl_set(OPUS_SET_DTX_REQUEST, 0)?;
        self.ctl_set(OPUS_SET_COMPLEXITY_REQUEST, cfg.complexity as i32)?;
        self.ctl_set(OPUS_SET_INBAND_FEC_REQUEST, if cfg.inband_fec { 1 } else { 0 })?;
        self.ctl_set(
            OPUS_SET_PACKET_LOSS_PERC_REQUEST,
            cfg.initial_expected_loss_pct.min(100) as i32,
        )?;
        self.set_bitrate(cfg.target_bitrate_bps)?;
        Ok(())
    }

    pub fn set_bitrate(&mut self, bitrate_bps: u32) -> Result<(), CodecError> {
        let clamped = bitrate_bps.clamp(32_000, 510_000);
        self.ctl_set(OPUS_SET_BITRATE_REQUEST, clamped as i32)?;
        self.current_bitrate_bps = clamped;
        Ok(())
    }

    pub fn current_bitrate(&self) -> u32 {
        self.current_bitrate_bps
    }

    pub fn query_encoder_bitrate(&mut self) -> Result<u32, CodecError> {
        let mut value: i32 = 0;
        let rc = unsafe { (self.lib.encoder_ctl)(self.raw, OPUS_GET_BITRATE_REQUEST, &mut value) };
        if rc != OPUS_OK {
            return Err(opus_err(self.lib, rc));
        }
        Ok(value as u32)
    }

    pub fn set_expected_packet_loss_pct(&mut self, loss_pct: u32) -> Result<(), CodecError> {
        self.ctl_set(OPUS_SET_PACKET_LOSS_PERC_REQUEST, loss_pct.min(100) as i32)
    }

    pub fn lookahead_samples(&mut self) -> Result<u32, CodecError> {
        let mut value: i32 = 0;
        let rc =
            unsafe { (self.lib.encoder_ctl)(self.raw, OPUS_GET_LOOKAHEAD_REQUEST, &mut value) };
        if rc != OPUS_OK {
            return Err(opus_err(self.lib, rc));
        }
        Ok(value.max(0) as u32)
    }

    pub fn frame_size(&self) -> OpusFrameSize {
        self.config.frame_size
    }

    pub fn profile_config(&self) -> AudioProfileConfig {
        self.config
    }

    /// Encode one interleaved stereo f32 frame into `out_packet` without heap allocation.
    pub fn encode_f32(
        &mut self,
        interleaved_stereo: &[f32],
        out_packet: &mut [u8],
    ) -> Result<usize, CodecError> {
        let expected = self.config.frame_size.interleaved_len();
        if interleaved_stereo.len() != expected {
            return Err(CodecError::InvalidBufferSize {
                expected,
                actual: interleaved_stereo.len(),
            });
        }
        let samples_per_ch = self.config.frame_size.samples_per_channel() as c_int;
        let n = unsafe {
            (self.lib.encode_float)(
                self.raw,
                interleaved_stereo.as_ptr(),
                samples_per_ch,
                out_packet.as_mut_ptr(),
                out_packet.len() as i32,
            )
        };
        if n < 0 {
            return Err(opus_err(self.lib, n));
        }
        Ok(n as usize)
    }

    pub fn reset(&mut self) -> Result<(), CodecError> {
        let rc = unsafe { (self.lib.encoder_ctl)(self.raw, OPUS_RESET_STATE) };
        if rc != OPUS_OK {
            return Err(opus_err(self.lib, rc));
        }
        Ok(())
    }

    fn ctl_set(&mut self, request: c_int, value: i32) -> Result<(), CodecError> {
        let rc = unsafe { (self.lib.encoder_ctl)(self.raw, request, value) };
        if rc != OPUS_OK {
            return Err(opus_err(self.lib, rc));
        }
        Ok(())
    }
}

impl Drop for OpusMusicEncoder {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { (self.lib.encoder_destroy)(self.raw) };
            self.raw = ptr::null_mut();
        }
    }
}

/// Real-time 48 kHz Stereo Opus Decoder with In-Band FEC and Packet Loss Concealment (PLC).
pub struct OpusMusicDecoder {
    lib: &'static OpusLib,
    raw: *mut OpusDecoderRaw,
    frame_size: OpusFrameSize,
}

unsafe impl Send for OpusMusicDecoder {}

impl OpusMusicDecoder {
    pub fn new(frame_size: OpusFrameSize) -> Result<Self, CodecError> {
        let lib = load_opus_lib()?;
        let mut err: c_int = OPUS_OK;
        let raw = unsafe {
            (lib.decoder_create)(
                INTERNAL_SAMPLE_RATE as i32,
                INTERNAL_CHANNELS as c_int,
                &mut err,
            )
        };
        if raw.is_null() || err != OPUS_OK {
            return Err(opus_err(lib, err));
        }
        Ok(Self {
            lib,
            raw,
            frame_size,
        })
    }

    pub fn frame_size(&self) -> OpusFrameSize {
        self.frame_size
    }

    pub fn set_frame_size(&mut self, frame_size: OpusFrameSize) {
        self.frame_size = frame_size;
    }

    /// Decode a received Opus packet (or recover the previous lost packet via `decode_fec = true`).
    pub fn decode_f32(
        &mut self,
        packet: &[u8],
        out_interleaved: &mut [f32],
        decode_fec: bool,
    ) -> Result<usize, CodecError> {
        let expected = self.frame_size.interleaved_len();
        if out_interleaved.len() < expected {
            return Err(CodecError::InvalidBufferSize {
                expected,
                actual: out_interleaved.len(),
            });
        }
        let samples_per_ch = self.frame_size.samples_per_channel() as c_int;
        let decoded = unsafe {
            (self.lib.decode_float)(
                self.raw,
                packet.as_ptr(),
                packet.len() as i32,
                out_interleaved.as_mut_ptr(),
                samples_per_ch,
                if decode_fec { 1 } else { 0 },
            )
        };
        if decoded < 0 {
            return Err(opus_err(self.lib, decoded));
        }
        Ok(decoded as usize)
    }

    /// Invoke Opus native Packet Loss Concealment (passes NULL payload to `opus_decode_float`).
    pub fn decode_plc(&mut self, out_interleaved: &mut [f32]) -> Result<usize, CodecError> {
        let expected = self.frame_size.interleaved_len();
        if out_interleaved.len() < expected {
            return Err(CodecError::InvalidBufferSize {
                expected,
                actual: out_interleaved.len(),
            });
        }
        let samples_per_ch = self.frame_size.samples_per_channel() as c_int;
        let decoded = unsafe {
            (self.lib.decode_float)(
                self.raw,
                ptr::null(),
                0,
                out_interleaved.as_mut_ptr(),
                samples_per_ch,
                0,
            )
        };
        if decoded < 0 {
            return Err(opus_err(self.lib, decoded));
        }
        Ok(decoded as usize)
    }

    pub fn reset(&mut self) -> Result<(), CodecError> {
        let rc = unsafe { (self.lib.decoder_ctl)(self.raw, OPUS_RESET_STATE) };
        if rc != OPUS_OK {
            return Err(opus_err(self.lib, rc));
        }
        Ok(())
    }
}

impl Drop for OpusMusicDecoder {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { (self.lib.decoder_destroy)(self.raw) };
            self.raw = ptr::null_mut();
        }
    }
}

/// Dedicated 48 kHz Mono Opus VoIP Encoder for DJ Booth Talkback & On-Air Mic.
///
/// Runs completely independently of [`OpusMusicEncoder`] (36 kbps speech-tuned VoIP with
/// in-band FEC and DTX enabled) so DJ music never touches voice processing.
pub struct OpusVoiceEncoder {
    lib: &'static OpusLib,
    raw: *mut OpusEncoderRaw,
}

unsafe impl Send for OpusVoiceEncoder {}

impl OpusVoiceEncoder {
    pub fn new() -> Result<Self, CodecError> {
        let lib = load_opus_lib()?;
        let mut err: c_int = OPUS_OK;
        let raw = unsafe {
            (lib.encoder_create)(
                INTERNAL_SAMPLE_RATE as i32,
                1,
                OPUS_APPLICATION_VOIP,
                &mut err,
            )
        };
        if raw.is_null() || err != OPUS_OK {
            return Err(opus_err(lib, err));
        }
        let enc = Self { lib, raw };
        unsafe {
            let _ = (lib.encoder_ctl)(enc.raw, OPUS_SET_BITRATE_REQUEST, 36_000 as c_int);
            let _ = (lib.encoder_ctl)(enc.raw, OPUS_SET_VBR_REQUEST, 1 as c_int);
            let _ = (lib.encoder_ctl)(enc.raw, OPUS_SET_COMPLEXITY_REQUEST, 6 as c_int);
            let _ = (lib.encoder_ctl)(enc.raw, OPUS_SET_SIGNAL_REQUEST, OPUS_SIGNAL_VOICE);
            let _ = (lib.encoder_ctl)(enc.raw, OPUS_SET_INBAND_FEC_REQUEST, 1 as c_int);
            let _ = (lib.encoder_ctl)(enc.raw, OPUS_SET_PACKET_LOSS_PERC_REQUEST, 5 as c_int);
            let _ = (lib.encoder_ctl)(enc.raw, OPUS_SET_DTX_REQUEST, 1 as c_int);
        }
        Ok(enc)
    }

    /// Encode one 48 kHz mono voice frame (`pcm_mono.len() == 960` for 20 ms) into `out_packet`.
    pub fn encode_f32(&mut self, pcm_mono: &[f32], out_packet: &mut [u8]) -> Result<usize, CodecError> {
        if !matches!(pcm_mono.len(), 120 | 240 | 480 | 960 | 1920 | 2880) {
            return Err(CodecError::InvalidBufferSize {
                expected: 960,
                actual: pcm_mono.len(),
            });
        }
        if out_packet.is_empty() || out_packet.len() > i32::MAX as usize {
            return Err(CodecError::OpusCode {
                code: -1,
                detail: "invalid Opus voice output buffer length".into(),
            });
        }
        let n = unsafe {
            (self.lib.encode_float)(
                self.raw,
                pcm_mono.as_ptr(),
                pcm_mono.len() as c_int,
                out_packet.as_mut_ptr(),
                out_packet.len() as i32,
            )
        };
        if n < 0 {
            return Err(opus_err(self.lib, n));
        }
        Ok(n as usize)
    }
}

impl Drop for OpusVoiceEncoder {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { (self.lib.encoder_destroy)(self.raw) };
            self.raw = ptr::null_mut();
        }
    }
}

/// Dedicated 48 kHz Mono Opus Voice Decoder with FEC & PLC for DJ Booth Talkback.
pub struct OpusVoiceDecoder {
    lib: &'static OpusLib,
    raw: *mut OpusDecoderRaw,
}

unsafe impl Send for OpusVoiceDecoder {}

impl OpusVoiceDecoder {
    pub fn new() -> Result<Self, CodecError> {
        let lib = load_opus_lib()?;
        let mut err: c_int = OPUS_OK;
        let raw = unsafe { (lib.decoder_create)(INTERNAL_SAMPLE_RATE as i32, 1, &mut err) };
        if raw.is_null() || err != OPUS_OK {
            return Err(opus_err(lib, err));
        }
        Ok(Self { lib, raw })
    }

    pub fn decode_f32(
        &mut self,
        packet: &[u8],
        out_mono: &mut [f32],
        decode_fec: bool,
    ) -> Result<usize, CodecError> {
        if packet.is_empty()
            || packet.len() > i32::MAX as usize
            || out_mono.is_empty()
            || out_mono.len() > c_int::MAX as usize
        {
            return Err(CodecError::OpusCode {
                code: -1,
                detail: "invalid Opus voice decode buffer length".into(),
            });
        }
        let decoded = unsafe {
            (self.lib.decode_float)(
                self.raw,
                packet.as_ptr(),
                packet.len() as i32,
                out_mono.as_mut_ptr(),
                out_mono.len() as c_int,
                if decode_fec { 1 } else { 0 },
            )
        };
        if decoded < 0 {
            return Err(opus_err(self.lib, decoded));
        }
        let valid = (decoded as usize).min(out_mono.len());
        for s in &mut out_mono[..valid] {
            *s = if s.is_finite() {
                s.clamp(-1.5, 1.5)
            } else {
                0.0
            };
        }
        Ok(valid)
    }

    pub fn decode_plc(&mut self, out_mono: &mut [f32]) -> Result<usize, CodecError> {
        if out_mono.is_empty() || out_mono.len() > c_int::MAX as usize {
            return Err(CodecError::OpusCode {
                code: -1,
                detail: "invalid Opus voice PLC buffer length".into(),
            });
        }
        let decoded = unsafe {
            (self.lib.decode_float)(
                self.raw,
                ptr::null(),
                0,
                out_mono.as_mut_ptr(),
                out_mono.len() as c_int,
                0,
            )
        };
        if decoded < 0 {
            return Err(opus_err(self.lib, decoded));
        }
        let valid = (decoded as usize).min(out_mono.len());
        for s in &mut out_mono[..valid] {
            *s = if s.is_finite() {
                s.clamp(-1.5, 1.5)
            } else {
                0.0
            };
        }
        Ok(valid)
    }
}

impl Drop for OpusVoiceDecoder {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { (self.lib.decoder_destroy)(self.raw) };
            self.raw = ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    #[test]
    fn loads_real_libopus_and_reports_version() {
        let ver = opus_version().expect("libopus should load on system");
        assert!(ver.to_lowercase().contains("opus"), "unexpected version: {}", ver);
    }

    #[test]
    fn stereo_channel_separation_and_roundtrip_fidelity() {
        let mut enc = OpusMusicEncoder::new(AudioQualityProfile::HighQuality).unwrap();
        let mut dec = OpusMusicDecoder::new(OpusFrameSize::Ms20).unwrap();
        assert_eq!(enc.query_encoder_bitrate().unwrap(), 288_000);
        assert!(enc.lookahead_samples().unwrap() > 0);

        let spc = OpusFrameSize::Ms20.samples_per_channel();
        let mut pcm_in = vec![0.0f32; spc * 2];
        let mut packet = vec![0u8; 4000];
        let mut pcm_out = vec![0.0f32; spc * 2];

        // Feed 10 frames (200 ms) with 440 Hz on LEFT ONLY and silence on RIGHT
        // to verify stereo channel ordering and zero L/R swap.
        let mut left_energy = 0.0f64;
        let mut right_energy = 0.0f64;
        for frame_idx in 0..10 {
            for i in 0..spc {
                let t = ((frame_idx * spc + i) as f32) / (INTERNAL_SAMPLE_RATE as f32);
                pcm_in[2 * i] = 0.5 * (TAU * 440.0 * t).sin();
                pcm_in[2 * i + 1] = 0.0;
            }
            let nbytes = enc.encode_f32(&pcm_in, &mut packet).unwrap();
            assert!(nbytes > 20 && nbytes < 2000);
            let decoded = dec.decode_f32(&packet[..nbytes], &mut pcm_out, false).unwrap();
            assert_eq!(decoded, spc);

            if frame_idx >= 3 {
                for i in 0..spc {
                    left_energy += (pcm_out[2 * i] as f64).powi(2);
                    right_energy += (pcm_out[2 * i + 1] as f64).powi(2);
                }
            }
        }
        assert!(left_energy > 100.0, "left channel lost signal: {}", left_energy);
        let separation_db = 10.0 * (left_energy / right_energy.max(1e-12)).log10();
        assert!(
            separation_db > 45.0,
            "stereo separation too low ({:.1} dB) — channel bleed or swap!",
            separation_db
        );
    }

    #[test]
    fn adaptive_bitrate_and_plc_concealment_work() {
        let mut enc = OpusMusicEncoder::new(AudioQualityProfile::Performance).unwrap();
        let mut dec = OpusMusicDecoder::new(OpusFrameSize::Ms20).unwrap();
        let spc = OpusFrameSize::Ms20.samples_per_channel();
        let mut pcm_in = vec![0.0f32; spc * 2];
        let mut packet = vec![0u8; 4000];
        let mut pcm_out = vec![0.0f32; spc * 2];

        for frame_idx in 0..6 {
            for i in 0..spc {
                let t = ((frame_idx * spc + i) as f32) / (INTERNAL_SAMPLE_RATE as f32);
                pcm_in[2 * i] = 0.4 * (TAU * 220.0 * t).sin();
                pcm_in[2 * i + 1] = 0.4 * (TAU * 330.0 * t).sin();
            }
            let nbytes = enc.encode_f32(&pcm_in, &mut packet).unwrap();
            dec.decode_f32(&packet[..nbytes], &mut pcm_out, false).unwrap();
        }

        // Dynamic bitrate adjustment mid-stream without reset
        enc.set_bitrate(96_000).unwrap();
        assert_eq!(enc.query_encoder_bitrate().unwrap(), 96_000);
        enc.set_expected_packet_loss_pct(15).unwrap();

        // Simulate lost packet via real Opus PLC
        let plc_samples = dec.decode_plc(&mut pcm_out).unwrap();
        assert_eq!(plc_samples, spc);
        let energy: f32 = pcm_out.iter().map(|s| s * s).sum();
        assert!(
            energy > 0.5 && pcm_out.iter().all(|s| s.is_finite()),
            "PLC must smoothly extrapolate finite non-zero waveform (energy={})",
            energy
        );
    }

    #[test]
    fn mono_voice_encoder_and_decoder_roundtrip_and_plc() {
        let mut enc = OpusVoiceEncoder::new().unwrap();
        let mut dec = OpusVoiceDecoder::new().unwrap();
        let spc = 960usize;
        let mut pcm_in = vec![0.0f32; spc];
        let mut packet = vec![0u8; 512];
        let mut pcm_out = vec![0.0f32; spc];

        let mut energy = 0.0f32;
        for blk in 0..6 {
            for i in 0..spc {
                let t = (blk * spc + i) as f32 / INTERNAL_SAMPLE_RATE as f32;
                pcm_in[i] = 0.35 * (TAU * 320.0 * t).sin();
            }
            let n = enc.encode_f32(&pcm_in, &mut packet).unwrap();
            assert!(n > 2 && n < 400);
            let frames = dec.decode_f32(&packet[..n], &mut pcm_out, false).unwrap();
            assert_eq!(frames, spc);
            if blk >= 2 {
                energy += pcm_out.iter().map(|s| s * s).sum::<f32>();
            }
        }
        assert!(energy > 10.0, "voice roundtrip energy too low: {}", energy);
        let plc = dec.decode_plc(&mut pcm_out).unwrap();
        assert_eq!(plc, spc);
        assert!(pcm_out.iter().all(|s| s.is_finite()));
    }
}
