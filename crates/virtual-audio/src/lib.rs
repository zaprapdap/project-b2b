// SPDX-License-Identifier: GPL-3.0-or-later
//! Platform-independent shared-memory IPC transport and device status monitor for the
//! **B2B Master** virtual audio device (Section 7.3).
//!
//! Binary layout of [`B2BMasterShmV1`] matches `drivers/shared/b2b_shm_ring.h` byte-for-byte
//! (verified by automated C11 <-> Rust ABI integration test).

use b2b_audio_capture::enumerate_input_devices;
use b2b_audio_protocol::{StereoMeterSnapshot, INTERNAL_SAMPLE_RATE};
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const B2B_SHM_MAGIC: u32 = 0x4232_424D;
pub const B2B_SHM_VERSION: u32 = 1;
pub const B2B_SHM_SAMPLE_RATE: u32 = INTERNAL_SAMPLE_RATE;
pub const B2B_SHM_CHANNELS: u32 = 2;
pub const B2B_SHM_CAPACITY_FRAMES: usize = 16_384;
pub const B2B_SHM_FRAME_MASK: u64 = (B2B_SHM_CAPACITY_FRAMES as u64) - 1;
pub const B2B_SHM_DEFAULT_PATH: &str = "/tmp/b2b_connect_master_v1.shm";

/// Exact Rust `#[repr(C)]` mirror of `B2BMasterShmV1` in `drivers/shared/b2b_shm_ring.h`.
#[repr(C)]
pub struct B2BMasterShmV1 {
    // Cache line 0 (bytes 0..63)
    pub magic: u32,
    pub version: u32,
    pub sample_rate: u32,
    pub channels: u32,
    pub capacity_frames: u32,
    pub producer_active: AtomicU32,
    pub producer_epoch: AtomicU64,
    pub producer_heartbeat_ns: AtomicU64,
    pub consumer_active: AtomicU32,
    pub _pad0: [u32; 5],

    // Cache line 1 (bytes 64..127)
    pub write_frame_index: AtomicU64,
    pub overrun_count: AtomicU64,
    pub _pad1: [u64; 6],

    // Cache line 2 (bytes 128..191)
    pub read_frame_index: AtomicU64,
    pub underrun_count: AtomicU64,
    pub _pad2: [u64; 6],

    // Bytes 192..: interleaved stereo float32 ring samples
    pub samples: [f32; B2B_SHM_CAPACITY_FRAMES * 2],
}

// Compile-time offset guarantees matching `drivers/shared/b2b_shm_ring.h`!
const _: () = {
    assert!(std::mem::offset_of!(B2BMasterShmV1, write_frame_index) == 64);
    assert!(std::mem::offset_of!(B2BMasterShmV1, read_frame_index) == 128);
    assert!(std::mem::offset_of!(B2BMasterShmV1, samples) == 192);
};

#[cfg(unix)]
mod os_mmap {
    use std::ffi::c_void;
    use std::fs::File;
    use std::io;
    use std::os::unix::io::AsRawFd;
    use std::ptr::{self, NonNull};

    const PROT_READ: i32 = 1;
    const PROT_WRITE: i32 = 2;
    const MAP_SHARED: i32 = 1;

    extern "C" {
        fn mmap(
            addr: *mut c_void,
            length: usize,
            prot: i32,
            flags: i32,
            fd: i32,
            offset: isize,
        ) -> *mut c_void;
        fn munmap(addr: *mut c_void, length: usize) -> i32;
    }

    pub unsafe fn map_rw(file: &File, len: usize) -> io::Result<NonNull<u8>> {
        let ptr = mmap(
            ptr::null_mut(),
            len,
            PROT_READ | PROT_WRITE,
            MAP_SHARED,
            file.as_raw_fd(),
            0,
        );
        if ptr == (-1isize as *mut c_void) || ptr.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(NonNull::new_unchecked(ptr.cast::<u8>()))
    }

    pub unsafe fn unmap(ptr: NonNull<u8>, len: usize) {
        let _ = munmap(ptr.as_ptr().cast::<c_void>(), len);
    }
}

#[cfg(windows)]
mod os_mmap {
    use std::ffi::c_void;
    use std::fs::File;
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::ptr::{self, NonNull};

    const PAGE_READWRITE: u32 = 0x04;
    const FILE_MAP_ALL_ACCESS: u32 = 0x000F_001F;

    extern "system" {
        fn CreateFileMappingW(
            h_file: *mut c_void,
            attrs: *mut c_void,
            fl_protect: u32,
            max_size_high: u32,
            max_size_low: u32,
            name: *const u16,
        ) -> *mut c_void;
        fn MapViewOfFile(
            h_mapping: *mut c_void,
            desired_access: u32,
            offset_high: u32,
            offset_low: u32,
            num_bytes: usize,
        ) -> *mut c_void;
        fn UnmapViewOfFile(base: *const c_void) -> i32;
        fn CloseHandle(h: *mut c_void) -> i32;
    }

    pub unsafe fn map_rw(file: &File, len: usize) -> io::Result<NonNull<u8>> {
        let mapping = CreateFileMappingW(
            file.as_raw_handle(),
            ptr::null_mut(),
            PAGE_READWRITE,
            (len >> 32) as u32,
            (len & 0xFFFF_FFFF) as u32,
            ptr::null(),
        );
        if mapping.is_null() {
            return Err(io::Error::last_os_error());
        }
        let view = MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, len);
        let _ = CloseHandle(mapping);
        if view.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(NonNull::new_unchecked(view.cast::<u8>()))
    }

    pub unsafe fn unmap(ptr: NonNull<u8>, _len: usize) {
        let _ = UnmapViewOfFile(ptr.as_ptr().cast::<c_void>());
    }
}

fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64
}

/// Statistics exported by the shared-memory virtual audio transport.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VirtualAudioStats {
    pub producer_active: bool,
    pub consumer_active: bool,
    pub epoch: u64,
    pub buffered_frames: u64,
    pub underrun_count: u64,
    pub overrun_count: u64,
}

/// Shared-memory handle used by the Rust Master Mixer to feed the `B2B Master` virtual audio device.
pub struct VirtualMasterProducer {
    _file: File,
    path: PathBuf,
    ptr: NonNull<B2BMasterShmV1>,
}

unsafe impl Send for VirtualMasterProducer {}

impl VirtualMasterProducer {
    pub fn open_default() -> io::Result<Self> {
        Self::open_at(Path::new(B2B_SHM_DEFAULT_PATH))
    }

    pub fn open_at(path: &Path) -> io::Result<Self> {
        let size = std::mem::size_of::<B2BMasterShmV1>();
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(path)?;
        file.set_len(size as u64)?;
        let raw = unsafe { os_mmap::map_rw(&file, size)? };
        let ptr = raw.cast::<B2BMasterShmV1>();

        // Initialize or cleanly recover existing shared-memory header
        unsafe {
            let shm = ptr.as_ptr();
            if (*shm).magic != B2B_SHM_MAGIC || (*shm).version != B2B_SHM_VERSION {
                std::ptr::write_bytes(raw.as_ptr(), 0, size);
                (*shm).magic = B2B_SHM_MAGIC;
                (*shm).version = B2B_SHM_VERSION;
                (*shm).sample_rate = B2B_SHM_SAMPLE_RATE;
                (*shm).channels = B2B_SHM_CHANNELS;
                (*shm).capacity_frames = B2B_SHM_CAPACITY_FRAMES as u32;
            }
            (*shm).producer_epoch.fetch_add(1, Ordering::AcqRel);
            (*shm).producer_heartbeat_ns.store(now_ns(), Ordering::Relaxed);
            (*shm).producer_active.store(1, Ordering::Release);
        }

        Ok(Self {
            _file: file,
            path: path.to_path_buf(),
            ptr,
        })
    }

    pub fn shm_path(&self) -> &Path {
        &self.path
    }

    /// Notify virtual device of sleep/wake or app-restart recovery by advancing epoch & realigning cursors.
    pub fn recover_after_wake(&mut self) {
        let shm = unsafe { self.ptr.as_ref() };
        let w = shm.write_frame_index.load(Ordering::Relaxed);
        shm.read_frame_index.store(w, Ordering::Release);
        shm.producer_epoch.fetch_add(1, Ordering::AcqRel);
        shm.producer_heartbeat_ns.store(now_ns(), Ordering::Relaxed);
        shm.producer_active.store(1, Ordering::Release);
    }

    /// Wait-free push of interleaved stereo `f32` Master Mixer frames into the virtual audio ring.
    /// Zero heap allocations, zero blocking syscalls.
    #[inline]
    pub fn write_frames(&mut self, stereo_interleaved: &[f32]) -> usize {
        let frames = stereo_interleaved.len() / 2;
        if frames == 0 {
            return 0;
        }
        let shm = unsafe { self.ptr.as_mut() };
        let w = shm.write_frame_index.load(Ordering::Relaxed);
        let r = shm.read_frame_index.load(Ordering::Acquire);
        let used = w.saturating_sub(r);
        let cap = B2B_SHM_CAPACITY_FRAMES as u64;

        let free = cap.saturating_sub(used) as usize;
        let to_write = frames.min(free);
        if to_write < frames {
            shm.overrun_count.fetch_add(1, Ordering::Relaxed);
        }

        for i in 0..to_write {
            let slot = ((w + i as u64) & B2B_SHM_FRAME_MASK) as usize;
            let l = stereo_interleaved[i * 2];
            let r_s = stereo_interleaved[i * 2 + 1];
            shm.samples[slot * 2] = if l.is_finite() { l } else { 0.0 };
            shm.samples[slot * 2 + 1] = if r_s.is_finite() { r_s } else { 0.0 };
        }

        shm.write_frame_index
            .store(w + to_write as u64, Ordering::Release);
        shm.producer_heartbeat_ns.store(now_ns(), Ordering::Relaxed);
        to_write
    }

    pub fn stats(&self) -> VirtualAudioStats {
        let shm = unsafe { self.ptr.as_ref() };
        let w = shm.write_frame_index.load(Ordering::Acquire);
        let r = shm.read_frame_index.load(Ordering::Acquire);
        VirtualAudioStats {
            producer_active: shm.producer_active.load(Ordering::Acquire) != 0,
            consumer_active: shm.consumer_active.load(Ordering::Acquire) != 0,
            epoch: shm.producer_epoch.load(Ordering::Acquire),
            buffered_frames: w.saturating_sub(r),
            underrun_count: shm.underrun_count.load(Ordering::Relaxed),
            overrun_count: shm.overrun_count.load(Ordering::Relaxed),
        }
    }
}

impl Drop for VirtualMasterProducer {
    fn drop(&mut self) {
        unsafe {
            self.ptr
                .as_ref()
                .producer_active
                .store(0, Ordering::Release);
            os_mmap::unmap(
                self.ptr.cast::<u8>(),
                std::mem::size_of::<B2BMasterShmV1>(),
            );
        }
    }
}

/// Shared-memory consumer mirror (used by user-mode bridges and automated integration tests).
pub struct VirtualMasterConsumer {
    _file: File,
    ptr: NonNull<B2BMasterShmV1>,
}

unsafe impl Send for VirtualMasterConsumer {}

impl VirtualMasterConsumer {
    pub fn open_at(path: &Path) -> io::Result<Self> {
        let size = std::mem::size_of::<B2BMasterShmV1>();
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let raw = unsafe { os_mmap::map_rw(&file, size)? };
        let ptr = raw.cast::<B2BMasterShmV1>();
        unsafe {
            if (*ptr.as_ptr()).magic != B2B_SHM_MAGIC || (*ptr.as_ptr()).version != B2B_SHM_VERSION
            {
                os_mmap::unmap(raw, size);
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid B2B Master shared memory header",
                ));
            }
            (*ptr.as_ptr()).consumer_active.store(1, Ordering::Release);
        }
        Ok(Self { _file: file, ptr })
    }

    pub fn read_frames(&mut self, dst_interleaved: &mut [f32]) -> usize {
        let frames = dst_interleaved.len() / 2;
        if frames == 0 {
            return 0;
        }
        let shm = unsafe { self.ptr.as_ref() };
        if shm.producer_active.load(Ordering::Acquire) == 0 {
            dst_interleaved[..frames * 2].fill(0.0);
            return 0;
        }
        let r = shm.read_frame_index.load(Ordering::Relaxed);
        let w = shm.write_frame_index.load(Ordering::Acquire);
        let avail = w.saturating_sub(r) as usize;
        let to_read = frames.min(avail);
        for i in 0..to_read {
            let slot = ((r + i as u64) & B2B_SHM_FRAME_MASK) as usize;
            dst_interleaved[i * 2] = shm.samples[slot * 2];
            dst_interleaved[i * 2 + 1] = shm.samples[slot * 2 + 1];
        }
        if to_read < frames {
            dst_interleaved[to_read * 2..frames * 2].fill(0.0);
            shm.underrun_count.fetch_add(1, Ordering::Relaxed);
        }
        shm.read_frame_index
            .store(r + to_read as u64, Ordering::Release);
        to_read
    }
}

impl Drop for VirtualMasterConsumer {
    fn drop(&mut self) {
        unsafe {
            self.ptr
                .as_ref()
                .consumer_active
                .store(0, Ordering::Release);
            os_mmap::unmap(
                self.ptr.cast::<u8>(),
                std::mem::size_of::<B2BMasterShmV1>(),
            );
        }
    }
}

/// Honest livestream status states surfaced in the UI (Section 12.4).
/// Never falsely claims OBS is receiving audio if not verifiable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LivestreamStatus {
    pub b2b_master_installed: bool,
    pub device_ready: bool,
    pub audio_active: bool,
    pub recording_active: bool,
    pub obs_process_detected: bool,
    pub consumer_attached: bool,
    pub state_label: String,
}

/// Detect whether the OS exposes the `"B2B Master"` virtual audio device.
pub fn is_b2b_master_device_installed() -> bool {
    enumerate_input_devices().iter().any(|d| d.is_b2b_master)
}

/// Best-effort non-intrusive detection of whether OBS Studio is running on the system.
/// Does NOT claim OBS is actively capturing `B2B Master` unless `consumer_attached` is also true.
pub fn detect_obs_process() -> bool {
    #[cfg(target_os = "linux")]
    {
        if let Ok(entries) = std::fs::read_dir("/proc") {
            for entry in entries.flatten() {
                if let Ok(comm) = std::fs::read_to_string(entry.path().join("comm")) {
                    let c = comm.trim();
                    if c == "obs" || c == "obs-studio" {
                        return true;
                    }
                }
            }
        }
        false
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

pub fn evaluate_livestream_status(
    master_meter: &StereoMeterSnapshot,
    shm_stats: Option<VirtualAudioStats>,
    recording_active: bool,
) -> LivestreamStatus {
    let installed = is_b2b_master_device_installed();
    let consumer_attached = shm_stats.map(|s| s.consumer_active).unwrap_or(false);
    let device_ready = installed || shm_stats.map(|s| s.producer_active).unwrap_or(false);
    let audio_active = !master_meter.silent;
    let obs_detected = detect_obs_process();

    let state_label = if recording_active && audio_active {
        "Recording Active — Audio Active".into()
    } else if !device_ready {
        "Device Unavailable".into()
    } else if !audio_active {
        "Device Ready — No Signal".into()
    } else if obs_detected && consumer_attached {
        "Audio Active (OBS Running & Consumer Attached)".into()
    } else if obs_detected {
        "Audio Active (OBS Running — Select 'B2B Master' in OBS)".into()
    } else {
        "Audio Active — Ready for OBS".into()
    };

    LivestreamStatus {
        b2b_master_installed: installed,
        device_ready,
        audio_active,
        recording_active,
        obs_process_detected: obs_detected,
        consumer_attached,
        state_label,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn shared_memory_ring_handles_audio_underrun_overrun_and_wake_recovery() {
        let path = std::env::temp_dir().join("b2b_shm_unit_test.shm");
        let _ = std::fs::remove_file(&path);

        let mut prod = VirtualMasterProducer::open_at(&path).unwrap();
        let mut cons = VirtualMasterConsumer::open_at(&path).unwrap();

        let tx = vec![0.6f32; 1024]; // 512 stereo frames
        assert_eq!(prod.write_frames(&tx), 512);

        let mut rx = vec![0.0f32; 2048]; // ask for 1024 frames -> 512 live + 512 zero-filled underrun
        let got = cons.read_frames(&mut rx);
        assert_eq!(got, 512);
        assert!((rx[0] - 0.6).abs() < 1e-6);
        assert!((rx[1023] - 0.6).abs() < 1e-6);
        assert_eq!(rx[1024], 0.0); // cleanly zero-filled on underrun!
        assert_eq!(prod.stats().underrun_count, 1);

        // Trigger overrun by attempting >16384 frames without reading
        let huge = vec![0.2f32; (B2B_SHM_CAPACITY_FRAMES + 100) * 2];
        let written = prod.write_frames(&huge);
        assert_eq!(written, B2B_SHM_CAPACITY_FRAMES);
        assert_eq!(prod.stats().overrun_count, 1);

        // Sleep/wake recovery bumps epoch and clears stale backlog
        let prev_epoch = prod.stats().epoch;
        prod.recover_after_wake();
        assert_eq!(prod.stats().epoch, prev_epoch + 1);
        assert_eq!(prod.stats().buffered_frames, 0);

        drop(cons);
        drop(prod);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn verifies_exact_c11_header_binary_abi_and_cross_language_ipc() {
        // Compile a real native C11 (Unix) or C++17 (Windows) consumer directly including
        // `drivers/shared/b2b_shm_ring.h` to prove byte-exact layout & atomic interoperability
        // with Rust `VirtualMasterProducer`.
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let header_dir = manifest_dir.join("../../drivers/shared");
        let shm_path = std::env::temp_dir().join("b2b_abi_check.shm");
        let _ = std::fs::remove_file(&shm_path);

        #[cfg(unix)]
        let (c_src, c_bin) = {
            let c_src = std::env::temp_dir().join("b2b_abi_check.c");
            let c_bin = std::env::temp_dir().join("b2b_abi_check_bin");
            let code = r#"
#include <stdio.h>
#include <stddef.h>
#include <fcntl.h>
#include <sys/mman.h>
#include <unistd.h>
#include <math.h>
#include "b2b_shm_ring.h"

int main(int argc, char **argv) {
    if (argc < 2) return 2;
    if (offsetof(B2BMasterShmV1, write_frame_index) != 64) return 10;
    if (offsetof(B2BMasterShmV1, read_frame_index) != 128) return 11;
    if (offsetof(B2BMasterShmV1, samples) != 192) return 12;

    int fd = open(argv[1], O_RDWR);
    if (fd < 0) return 13;
    B2BMasterShmV1 *shm = mmap(NULL, sizeof(B2BMasterShmV1), PROT_READ|PROT_WRITE, MAP_SHARED, fd, 0);
    close(fd);
    if (shm == MAP_FAILED) return 14;
    if (!b2b_shm_validate(shm)) return 15;

    float out[512];
    uint32_t read = b2b_shm_read_frames(shm, out, 256);
    if (read != 256) return 16;
    if (fabsf(out[0] - 0.75f) > 1e-5f || fabsf(out[1] + 0.25f) > 1e-5f) return 17;

    /* Next read hits underrun and MUST zero-fill cleanly */
    uint32_t read2 = b2b_shm_read_frames(shm, out, 64);
    if (read2 != 0) return 18;
    for (int i = 0; i < 128; i++) {
        if (out[i] != 0.0f) return 19;
    }

    munmap(shm, sizeof(B2BMasterShmV1));
    return 0;
}
"#;
            std::fs::write(&c_src, code).unwrap();
            let cc_status = Command::new("cc")
                .args(["-std=c11", "-O2", "-Wall", "-Wextra", "-I"])
                .arg(&header_dir)
                .arg(&c_src)
                .arg("-o")
                .arg(&c_bin)
                .arg("-lm")
                .status()
                .expect("invoke cc for C11 ABI check");
            assert!(cc_status.success(), "C11 ABI test failed to compile");
            (c_src, c_bin)
        };

        #[cfg(windows)]
        let (c_src, c_bin) = {
            let c_src = std::env::temp_dir().join("b2b_abi_check.cpp");
            let c_bin = std::env::temp_dir().join("b2b_abi_check_bin.exe");
            let c_obj = std::env::temp_dir().join("b2b_abi_check.obj");
            let code = r#"
#include <windows.h>
#include <cmath>
#include <cstddef>
#include <cstdio>
#include "b2b_shm_ring.h"

int main(int argc, char **argv) {
    if (argc < 2) return 2;
    if (offsetof(B2BMasterShmV1, write_frame_index) != 64) return 10;
    if (offsetof(B2BMasterShmV1, read_frame_index) != 128) return 11;
    if (offsetof(B2BMasterShmV1, samples) != 192) return 12;

    HANDLE hFile = CreateFileA(
        argv[1],
        GENERIC_READ | GENERIC_WRITE,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        NULL,
        OPEN_EXISTING,
        FILE_ATTRIBUTE_NORMAL,
        NULL
    );
    if (hFile == INVALID_HANDLE_VALUE) return 13;
    HANDLE hMap = CreateFileMappingA(hFile, NULL, PAGE_READWRITE, 0, (DWORD)sizeof(B2BMasterShmV1), NULL);
    CloseHandle(hFile);
    if (!hMap) return 14;
    B2BMasterShmV1 *shm = (B2BMasterShmV1 *)MapViewOfFile(hMap, FILE_MAP_ALL_ACCESS, 0, 0, sizeof(B2BMasterShmV1));
    CloseHandle(hMap);
    if (!shm) return 14;
    if (!b2b_shm_validate(shm)) return 15;

    float out[512];
    uint32_t read = b2b_shm_read_frames(shm, out, 256);
    if (read != 256) return 16;
    if (std::fabs(out[0] - 0.75f) > 1e-5f || std::fabs(out[1] + 0.25f) > 1e-5f) return 17;

    uint32_t read2 = b2b_shm_read_frames(shm, out, 64);
    if (read2 != 0) return 18;
    for (int i = 0; i < 128; i++) {
        if (out[i] != 0.0f) return 19;
    }

    UnmapViewOfFile(shm);
    return 0;
}
"#;
            std::fs::write(&c_src, code).unwrap();
            let cc_status = Command::new("cl")
                .args(["/nologo", "/std:c++17", "/EHsc", "/O2"])
                .arg(format!("/I{}", header_dir.display()))
                .arg(&c_src)
                .arg(format!("/Fo{}", c_obj.display()))
                .arg(format!("/Fe{}", c_bin.display()))
                .status()
                .expect("invoke cl.exe for Windows C++17 ABI check");
            let _ = std::fs::remove_file(&c_obj);
            assert!(cc_status.success(), "Windows C++17 ABI test failed to compile");
            (c_src, c_bin)
        };

        let mut prod = VirtualMasterProducer::open_at(&shm_path).unwrap();
        let mut stereo = vec![0.0f32; 256 * 2];
        for i in 0..256 {
            stereo[2 * i] = 0.75;
            stereo[2 * i + 1] = -0.25;
        }
        assert_eq!(prod.write_frames(&stereo), 256);

        let run_status = Command::new(&c_bin)
            .arg(&shm_path)
            .status()
            .expect("execute cross-language ABI consumer");
        assert!(
            run_status.success(),
            "cross-language shared-memory consumer failed with code {:?}",
            run_status.code()
        );
        assert_eq!(prod.stats().underrun_count, 1);

        drop(prod);
        let _ = std::fs::remove_file(&c_src);
        let _ = std::fs::remove_file(&c_bin);
        let _ = std::fs::remove_file(&shm_path);
    }
}
