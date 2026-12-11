// SPDX-License-Identifier: GPL-3.0-or-later
//! Real lossless 24-bit FLAC writer dynamically backed by Xiph.org `libFLAC` (BSD-3-Clause).

use std::ffi::{c_char, c_int, c_uint, c_void, CString};
use std::io;
use std::path::Path;
use std::ptr;
use std::sync::OnceLock;

#[repr(C)]
struct FlacStreamEncoderRaw {
    _private: [u8; 0],
}

type FnNew = unsafe extern "C" fn() -> *mut FlacStreamEncoderRaw;
type FnDelete = unsafe extern "C" fn(enc: *mut FlacStreamEncoderRaw);
type FnSetUint = unsafe extern "C" fn(enc: *mut FlacStreamEncoderRaw, val: c_uint) -> c_int;
type FnInitFile = unsafe extern "C" fn(
    enc: *mut FlacStreamEncoderRaw,
    filename: *const c_char,
    progress_cb: *const c_void,
    client_data: *mut c_void,
) -> c_int;
type FnProcessInterleaved = unsafe extern "C" fn(
    enc: *mut FlacStreamEncoderRaw,
    buffer: *const i32,
    samples: c_uint,
) -> c_int;
type FnFinish = unsafe extern "C" fn(enc: *mut FlacStreamEncoderRaw) -> c_int;

struct FlacLib {
    _handle: *mut c_void,
    new: FnNew,
    delete: FnDelete,
    set_channels: FnSetUint,
    set_bits_per_sample: FnSetUint,
    set_sample_rate: FnSetUint,
    set_compression_level: FnSetUint,
    init_file: FnInitFile,
    process_interleaved: FnProcessInterleaved,
    finish: FnFinish,
}

unsafe impl Send for FlacLib {}
unsafe impl Sync for FlacLib {}

#[cfg(unix)]
extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

#[cfg(windows)]
extern "system" {
    fn LoadLibraryA(lp_lib_file_name: *const c_char) -> *mut c_void;
    fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const c_char) -> *mut c_void;
}

static FLAC_LIB: OnceLock<Result<FlacLib, String>> = OnceLock::new();

fn load_flac_lib() -> io::Result<&'static FlacLib> {
    let res = FLAC_LIB.get_or_init(|| unsafe {
        let mut candidates: Vec<String> = Vec::new();
        if cfg!(target_os = "macos") {
            // Prefer self-contained app-bundle dylibs (`B2B Connect.app/Contents/Frameworks/`)
            if let Ok(exe) = std::env::current_exe() {
                if let Some(dir) = exe.parent() {
                    let fw = dir.join("..").join("Frameworks");
                    for lib in ["libFLAC.14.dylib", "libFLAC.12.dylib", "libFLAC.dylib"] {
                        candidates.push(fw.join(lib).to_string_lossy().into_owned());
                    }
                }
            }
            for c in [
                "@executable_path/../Frameworks/libFLAC.14.dylib",
                "@executable_path/../Frameworks/libFLAC.12.dylib",
                "@executable_path/../Frameworks/libFLAC.dylib",
                "libFLAC.14.dylib",
                "libFLAC.12.dylib",
                "libFLAC.dylib",
                "/opt/homebrew/lib/libFLAC.dylib",
                "/opt/homebrew/lib/libFLAC.14.dylib",
                "/opt/homebrew/lib/libFLAC.12.dylib",
                "/usr/local/lib/libFLAC.dylib",
                "/usr/local/lib/libFLAC.14.dylib",
                "/usr/local/lib/libFLAC.12.dylib",
            ] {
                candidates.push(c.to_string());
            }
        } else if cfg!(target_os = "windows") {
            for c in ["FLAC.dll", "libFLAC.dll", "libFLAC-14.dll", "libFLAC-12.dll"] {
                candidates.push(c.to_string());
            }
        } else {
            for c in [
                "libFLAC.so.14",
                "libFLAC.so.12",
                "libFLAC.so",
                "/usr/lib/x86_64-linux-gnu/libFLAC.so.14",
                "/usr/lib/x86_64-linux-gnu/libFLAC.so.12",
                "/usr/lib/aarch64-linux-gnu/libFLAC.so.14",
                "/usr/lib/aarch64-linux-gnu/libFLAC.so.12",
            ] {
                candidates.push(c.to_string());
            }
        }

        let mut handle = ptr::null_mut();
        for cand in &candidates {
            let Ok(c) = CString::new(cand.as_str()) else {
                continue;
            };
            #[cfg(unix)]
            {
                handle = dlopen(c.as_ptr(), 2);
            }
            #[cfg(windows)]
            {
                handle = LoadLibraryA(c.as_ptr());
            }
            if !handle.is_null() {
                break;
            }
        }
        if handle.is_null() {
            return Err(format!("unable to load libFLAC (tried {:?})", candidates));
        }

        macro_rules! sym {
            ($n:literal, $t:ty) => {{
                let c = CString::new($n).unwrap();
                #[cfg(unix)]
                let p = dlsym(handle, c.as_ptr());
                #[cfg(windows)]
                let p = GetProcAddress(handle, c.as_ptr());
                if p.is_null() {
                    return Err(format!("missing libFLAC symbol '{}'", $n));
                }
                std::mem::transmute::<*mut c_void, $t>(p)
            }};
        }

        Ok(FlacLib {
            _handle: handle,
            new: sym!("FLAC__stream_encoder_new", FnNew),
            delete: sym!("FLAC__stream_encoder_delete", FnDelete),
            set_channels: sym!("FLAC__stream_encoder_set_channels", FnSetUint),
            set_bits_per_sample: sym!("FLAC__stream_encoder_set_bits_per_sample", FnSetUint),
            set_sample_rate: sym!("FLAC__stream_encoder_set_sample_rate", FnSetUint),
            set_compression_level: sym!("FLAC__stream_encoder_set_compression_level", FnSetUint),
            init_file: sym!("FLAC__stream_encoder_init_file", FnInitFile),
            process_interleaved: sym!(
                "FLAC__stream_encoder_process_interleaved",
                FnProcessInterleaved
            ),
            finish: sym!("FLAC__stream_encoder_finish", FnFinish),
        })
    });

    match res {
        Ok(lib) => Ok(lib),
        Err(msg) => Err(io::Error::new(io::ErrorKind::NotFound, msg.clone())),
    }
}

pub fn is_flac_available() -> bool {
    load_flac_lib().is_ok()
}

pub struct LosslessFlacWriter {
    lib: &'static FlacLib,
    raw: *mut FlacStreamEncoderRaw,
    channels: usize,
    frames_written: u64,
    pcm_scratch: Vec<i32>,
    path: std::path::PathBuf,
    finished: bool,
}

unsafe impl Send for LosslessFlacWriter {}

impl LosslessFlacWriter {
    pub fn create(path: &Path, sample_rate: u32, channels: u16, compression_level: u32) -> io::Result<Self> {
        let lib = load_flac_lib()?;
        let raw = unsafe { (lib.new)() };
        if raw.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::OutOfMemory,
                "FLAC__stream_encoder_new failed",
            ));
        }

        let cpath = CString::new(path.to_string_lossy().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid FLAC output path"))?;

        let ok = unsafe {
            (lib.set_channels)(raw, channels as c_uint) != 0
                && (lib.set_bits_per_sample)(raw, 24) != 0
                && (lib.set_sample_rate)(raw, sample_rate as c_uint) != 0
                && (lib.set_compression_level)(raw, compression_level.min(8) as c_uint) != 0
                && (lib.init_file)(raw, cpath.as_ptr(), ptr::null(), ptr::null_mut()) == 0
        };
        if !ok {
            unsafe { (lib.delete)(raw) };
            return Err(io::Error::other("FLAC__stream_encoder_init_file failed"));
        }

        Ok(Self {
            lib,
            raw,
            channels: channels as usize,
            frames_written: 0,
            pcm_scratch: Vec::with_capacity(4096),
            path: path.to_path_buf(),
            finished: false,
        })
    }

    pub fn write_interleaved_f32(&mut self, samples: &[f32]) -> io::Result<()> {
        let frames = samples.len() / self.channels;
        if frames == 0 {
            return Ok(());
        }
        self.pcm_scratch.clear();
        for &s in &samples[..frames * self.channels] {
            let clean = if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 };
            self.pcm_scratch.push((clean * 8_388_607.0).round() as i32);
        }
        let ok = unsafe {
            (self.lib.process_interleaved)(self.raw, self.pcm_scratch.as_ptr(), frames as c_uint)
        };
        if ok == 0 {
            return Err(io::Error::other("FLAC__stream_encoder_process_interleaved failed"));
        }
        self.frames_written += frames as u64;
        Ok(())
    }

    pub fn finalize(mut self) -> io::Result<(u64, u64)> {
        if !self.finished && !self.raw.is_null() {
            let ok = unsafe { (self.lib.finish)(self.raw) };
            self.finished = true;
            if ok == 0 {
                return Err(io::Error::other(
                    "FLAC__stream_encoder_finish failed (disk full or I/O error)",
                ));
            }
        }
        let bytes = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        Ok((self.frames_written, bytes))
    }
}

impl Drop for LosslessFlacWriter {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            if !self.finished {
                unsafe { (self.lib.finish)(self.raw) };
                self.finished = true;
            }
            unsafe { (self.lib.delete)(self.raw) };
            self.raw = ptr::null_mut();
        }
    }
}
