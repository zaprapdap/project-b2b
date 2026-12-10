// SPDX-License-Identifier: GPL-3.0-or-later
//! Platform-independent shared-memory IPC transport and device status monitor for the
//! **B2B Master** virtual audio device (Section 7.3).
//!
//! Binary layout of [`B2BMasterShmV1`] matches `drivers/shared/b2b_shm_ring.h` byte-for-byte
//! (131,264 bytes, 64-byte cache-line aligned, verified by automated C11/C++17 <-> Rust ABI tests).
//! Uses purely atomic shared-reference access (zero `&mut` aliasing UB across processes).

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
pub const B2B_SHM_STALE_HEARTBEAT_NS: u64 = 2_000_000_000; // 2 seconds

#[cfg(target_os = "macos")]
pub const B2B_SHM_DEFAULT_PATH: &str = "/Users/Shared/B2BConnect/b2b_connect_master_v1.shm";
#[cfg(not(target_os = "macos"))]
pub const B2B_SHM_DEFAULT_PATH: &str = "/tmp/b2b_connect_master_v1.shm";

/// Resolve the OS-appropriate default shared-memory ring file path.
///
/// Honors `B2B_SHM_PATH` when set. Otherwise:
/// - **macOS**: `/Users/Shared/B2BConnect/b2b_connect_master_v1.shm` (accessible to sandboxed `_coreaudiod`)
/// - **Linux**: `$XDG_RUNTIME_DIR/b2b-connect/master_v1.shm` (fallback `/tmp/b2b-connect-<uid>/master_v1.shm`)
/// - **Windows**: `%LOCALAPPDATA%\B2BConnect\b2b_connect_master_v1.shm`
pub fn default_shm_path() -> PathBuf {
    if let Ok(env_path) = std::env::var("B2B_SHM_PATH") {
        let trimmed = env_path.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }

    #[cfg(target_os = "macos")]
    {
        PathBuf::from("/Users/Shared/B2BConnect/b2b_connect_master_v1.shm")
    }

    #[cfg(target_os = "windows")]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let trimmed = local.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join("B2BConnect")
                    .join("b2b_connect_master_v1.shm");
            }
        }
        std::env::temp_dir()
            .join("B2BConnect")
            .join("b2b_connect_master_v1.shm")
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Ok(xdg) = std::env::var("XDG_RUNTIME_DIR") {
            let trimmed = xdg.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join("b2b-connect")
                    .join("master_v1.shm");
            }
        }
        let uid = unsafe { geteuid() };
        PathBuf::from(format!("/tmp/b2b-connect-{}/master_v1.shm", uid))
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
extern "C" {
    fn geteuid() -> u32;
}

/// Exact Rust `#[repr(C, align(64))]` mirror of `B2BMasterShmV1` in `drivers/shared/b2b_shm_ring.h`.
/// Uses `AtomicU32` sample cells so cross-process shared-memory reads/writes never form `&mut` aliasing UB.
#[repr(C, align(64))]
pub struct B2BMasterShmV1 {
    // Cache line 0 (bytes 0..63)
    pub magic: AtomicU32,
    pub version: AtomicU32,
    pub sample_rate: AtomicU32,
    pub channels: AtomicU32,
    pub capacity_frames: AtomicU32,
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

    // Bytes 192..131263: interleaved stereo float32 ring samples stored as raw IEEE-754 bits
    pub samples: [AtomicU32; B2B_SHM_CAPACITY_FRAMES * 2],
}

// Compile-time layout guarantees matching `drivers/shared/b2b_shm_ring.h`!
const _: () = {
    assert!(std::mem::align_of::<B2BMasterShmV1>() == 64);
    assert!(std::mem::size_of::<B2BMasterShmV1>() == 131_264);
    assert!(std::mem::offset_of!(B2BMasterShmV1, write_frame_index) == 64);
    assert!(std::mem::offset_of!(B2BMasterShmV1, read_frame_index) == 128);
    assert!(std::mem::offset_of!(B2BMasterShmV1, samples) == 192);
};

#[cfg(unix)]
fn open_shm_file_safe(path: &Path, create: bool) -> io::Result<File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

    if create {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let existed = parent.exists();
                if !existed {
                    std::fs::create_dir_all(parent)?;
                }
                #[cfg(target_os = "macos")]
                {
                    // Allow sandboxed _coreaudiod (UID 202) traversal under /Users/Shared/B2BConnect
                    if parent.starts_with("/Users/Shared") {
                        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o775));
                    }
                }
                #[cfg(not(target_os = "macos"))]
                if !existed {
                    let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
                }
            }
        }
    }

    // Arch-accurate O_NOFOLLOW prevents symlink attacks in shared directories
    #[cfg(target_os = "macos")]
    const O_NOFOLLOW: i32 = 0x0100;
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    const O_NOFOLLOW: i32 = 0x20000;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    const O_NOFOLLOW: i32 = 0x10000;
    #[cfg(not(any(
        target_os = "macos",
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64")
    )))]
    const O_NOFOLLOW: i32 = 0;

    let mut opts = OpenOptions::new();
    opts.read(true).write(true).custom_flags(O_NOFOLLOW);
    if create {
        opts.create(true);
        #[cfg(target_os = "macos")]
        {
            if path.starts_with("/Users/Shared") {
                opts.mode(0o666);
            } else {
                opts.mode(0o600);
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            opts.mode(0o600);
        }
    }

    let file = opts.open(path)?;
    #[cfg(target_os = "macos")]
    if create && path.starts_with("/Users/Shared") {
        // fchmod bypasses default umask (0o022) so coreaudiod (_coreaudiod UID 202) can open O_RDWR
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o666));
    }
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "B2B Master SHM path is not a regular file",
        ));
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let my_uid = unsafe { geteuid() };
        if meta.uid() != my_uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "B2B Master SHM file is owned by a different user",
            ));
        }
    }
    Ok(file)
}

#[cfg(windows)]
fn open_shm_file_safe(path: &Path, create: bool) -> io::Result<File> {
    if create {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                std::fs::create_dir_all(parent)?;
            }
        }
    }
    let mut opts = OpenOptions::new();
    opts.read(true).write(true);
    if create {
        opts.create(true);
    }
    let file = opts.open(path)?;
    if !file.metadata()?.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "B2B Master SHM path is not a regular file",
        ));
    }
    Ok(file)
}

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
        Self::open_at(&default_shm_path())
    }

    pub fn open_at(path: &Path) -> io::Result<Self> {
        let size = std::mem::size_of::<B2BMasterShmV1>();
        let file = open_shm_file_safe(path, true)?;
        file.set_len(size as u64)?;
        let raw = unsafe { os_mmap::map_rw(&file, size)? };
        let ptr = raw.cast::<B2BMasterShmV1>();

        // Initialize or cleanly recover existing shared-memory header using atomic ops (no &mut UB)
        unsafe {
            let shm = ptr.as_ref();
            if shm.magic.load(Ordering::Acquire) != B2B_SHM_MAGIC
                || shm.version.load(Ordering::Acquire) != B2B_SHM_VERSION
            {
                std::ptr::write_bytes(raw.as_ptr(), 0, size);
                shm.version.store(B2B_SHM_VERSION, Ordering::Relaxed);
                shm.sample_rate.store(B2B_SHM_SAMPLE_RATE, Ordering::Relaxed);
                shm.channels.store(B2B_SHM_CHANNELS, Ordering::Relaxed);
                shm.capacity_frames
                    .store(B2B_SHM_CAPACITY_FRAMES as u32, Ordering::Relaxed);
                shm.magic.store(B2B_SHM_MAGIC, Ordering::Release);
            }
            shm.producer_epoch.fetch_add(1, Ordering::AcqRel);
            shm.producer_heartbeat_ns.store(now_ns(), Ordering::Relaxed);
            shm.producer_active.store(1, Ordering::Release);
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

    /// Notify virtual device of sleep/wake or app-restart recovery by advancing `producer_epoch`.
    /// Strictly preserves single-writer ownership: NEVER writes consumer-owned `read_frame_index`.
    pub fn recover_after_wake(&mut self) {
        let shm = unsafe { self.ptr.as_ref() };
        shm.producer_epoch.fetch_add(1, Ordering::AcqRel);
        shm.producer_heartbeat_ns.store(now_ns(), Ordering::Relaxed);
        shm.producer_active.store(1, Ordering::Release);
    }

    /// Wait-free push of interleaved stereo `f32` Master Mixer frames into the virtual audio ring.
    /// Zero heap allocations, zero blocking syscalls, zero `&mut` aliasing UB.
    #[inline]
    pub fn write_frames(&mut self, stereo_interleaved: &[f32]) -> usize {
        let frames = stereo_interleaved.len() / 2;
        if frames == 0 {
            return 0;
        }
        let shm = unsafe { self.ptr.as_ref() };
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
            let clean_l = if l.is_finite() { l } else { 0.0 };
            let clean_r = if r_s.is_finite() { r_s } else { 0.0 };
            shm.samples[slot * 2].store(clean_l.to_bits(), Ordering::Relaxed);
            shm.samples[slot * 2 + 1].store(clean_r.to_bits(), Ordering::Relaxed);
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
    last_seen_epoch: u64,
}

unsafe impl Send for VirtualMasterConsumer {}

impl VirtualMasterConsumer {
    pub fn open_at(path: &Path) -> io::Result<Self> {
        let size = std::mem::size_of::<B2BMasterShmV1>();
        let file = open_shm_file_safe(path, false)?;
        if file.metadata()?.len() < size as u64 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "B2B Master SHM file smaller than B2BMasterShmV1 layout",
            ));
        }
        let raw = unsafe { os_mmap::map_rw(&file, size)? };
        let ptr = raw.cast::<B2BMasterShmV1>();
        let initial_epoch = unsafe {
            let shm = ptr.as_ref();
            if shm.magic.load(Ordering::Acquire) != B2B_SHM_MAGIC
                || shm.version.load(Ordering::Acquire) != B2B_SHM_VERSION
            {
                os_mmap::unmap(raw, size);
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid B2B Master shared memory header",
                ));
            }
            shm.consumer_active.store(1, Ordering::Release);
            shm.producer_epoch.load(Ordering::Acquire)
        };
        Ok(Self {
            _file: file,
            ptr,
            last_seen_epoch: initial_epoch,
        })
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

        // Enforce 2-second stale heartbeat threshold so a crashed producer outputs silence, not stale noise
        let hb = shm.producer_heartbeat_ns.load(Ordering::Relaxed);
        let now = now_ns();
        if hb > 0 && now > hb && (now - hb) > B2B_SHM_STALE_HEARTBEAT_NS {
            dst_interleaved[..frames * 2].fill(0.0);
            return 0;
        }

        let epoch = shm.producer_epoch.load(Ordering::Acquire);
        let mut r = shm.read_frame_index.load(Ordering::Relaxed);
        let w = shm.write_frame_index.load(Ordering::Acquire);

        // Consumer-side cursor realignment on producer sleep/wake or restart epoch bump
        if epoch != self.last_seen_epoch {
            self.last_seen_epoch = epoch;
            r = w;
            shm.read_frame_index.store(r, Ordering::Release);
        }
        if w < r || (w - r) > B2B_SHM_CAPACITY_FRAMES as u64 {
            r = w.saturating_sub(1024);
        }

        let avail = w.saturating_sub(r) as usize;
        let to_read = frames.min(avail);
        for i in 0..to_read {
            let slot = ((r + i as u64) & B2B_SHM_FRAME_MASK) as usize;
            let l = f32::from_bits(shm.samples[slot * 2].load(Ordering::Relaxed));
            let r_s = f32::from_bits(shm.samples[slot * 2 + 1].load(Ordering::Relaxed));
            dst_interleaved[i * 2] = if l.is_finite() { l } else { 0.0 };
            dst_interleaved[i * 2 + 1] = if r_s.is_finite() { r_s } else { 0.0 };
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

    #[cfg(target_os = "macos")]
    {
        use std::ffi::{c_char, c_int, c_void, CStr};
        extern "C" {
            fn proc_listallpids(buffer: *mut c_void, buffersize: c_int) -> c_int;
            fn proc_name(pid: c_int, buffer: *mut c_void, buffersize: u32) -> c_int;
        }
        unsafe {
            let count = proc_listallpids(std::ptr::null_mut(), 0);
            if count <= 0 {
                return false;
            }
            let cap = (count as usize).saturating_add(64).min(8192);
            let mut pids = vec![0i32; cap];
            let filled = proc_listallpids(
                pids.as_mut_ptr().cast::<c_void>(),
                (pids.len() * std::mem::size_of::<i32>()) as c_int,
            );
            if filled <= 0 {
                return false;
            }
            let n = (filled as usize).min(pids.len());
            let mut name_buf = [0 as c_char; 256];
            for &pid in &pids[..n] {
                if pid <= 0 {
                    continue;
                }
                let r = proc_name(
                    pid,
                    name_buf.as_mut_ptr().cast::<c_void>(),
                    name_buf.len() as u32,
                );
                if r > 0 {
                    name_buf[name_buf.len() - 1] = 0;
                    let name = CStr::from_ptr(name_buf.as_ptr())
                        .to_string_lossy()
                        .to_ascii_lowercase();
                    if name == "obs" || name == "obs studio" || name == "obs-studio" {
                        return true;
                    }
                }
            }
            false
        }
    }

    #[cfg(target_os = "windows")]
    {
        use std::ffi::c_void;
        const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
        const INVALID_HANDLE_VALUE: *mut c_void = -1isize as *mut c_void;

        #[repr(C)]
        struct ProcessEntry32W {
            dw_size: u32,
            cnt_usage: u32,
            th32_process_id: u32,
            th32_default_heap_id: usize,
            th32_module_id: u32,
            cnt_threads: u32,
            th32_parent_process_id: u32,
            pc_pri_class_base: i32,
            dw_flags: u32,
            sz_exe_file: [u16; 260],
        }

        extern "system" {
            fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut c_void;
            fn Process32FirstW(snapshot: *mut c_void, entry: *mut ProcessEntry32W) -> i32;
            fn Process32NextW(snapshot: *mut c_void, entry: *mut ProcessEntry32W) -> i32;
            fn CloseHandle(h: *mut c_void) -> i32;
        }

        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap.is_null() || snap == INVALID_HANDLE_VALUE {
                return false;
            }
            let mut entry: ProcessEntry32W = std::mem::zeroed();
            entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
            let mut found = false;
            if Process32FirstW(snap, &mut entry) != 0 {
                loop {
                    let end = entry
                        .sz_exe_file
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.sz_exe_file.len());
                    let exe = String::from_utf16_lossy(&entry.sz_exe_file[..end])
                        .to_ascii_lowercase();
                    if exe == "obs64.exe" || exe == "obs32.exe" || exe == "obs.exe" {
                        found = true;
                        break;
                    }
                    if Process32NextW(snap, &mut entry) == 0 {
                        break;
                    }
                }
            }
            let _ = CloseHandle(snap);
            found
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        false
    }
}

/// Zero-syscall fast path used by high-frequency UI/audio polling loops with cached probe flags.
pub fn evaluate_livestream_status_with_probes(
    master_meter: &StereoMeterSnapshot,
    shm_stats: Option<VirtualAudioStats>,
    recording_active: bool,
    b2b_master_installed: bool,
    obs_process_detected: bool,
) -> LivestreamStatus {
    let producer_active = shm_stats.map(|s| s.producer_active).unwrap_or(false);
    let consumer_attached = shm_stats.map(|s| s.consumer_active).unwrap_or(false);
    let device_ready = b2b_master_installed || producer_active;
    let audio_active = producer_active && !master_meter.silent;

    let state_label = if recording_active && audio_active {
        "Recording Active — Audio Active".into()
    } else if !device_ready {
        "Device Unavailable".into()
    } else if !audio_active {
        "Device Ready — No Signal".into()
    } else if obs_process_detected && consumer_attached {
        "Audio Active (OBS Running & Consumer Attached)".into()
    } else if obs_process_detected {
        "Audio Active (OBS Running — Select 'B2B Master' in OBS)".into()
    } else {
        "Audio Active — Ready for OBS".into()
    };

    LivestreamStatus {
        b2b_master_installed,
        device_ready,
        audio_active,
        recording_active,
        obs_process_detected,
        consumer_attached,
        state_label,
    }
}

pub fn evaluate_livestream_status(
    master_meter: &StereoMeterSnapshot,
    shm_stats: Option<VirtualAudioStats>,
    recording_active: bool,
) -> LivestreamStatus {
    evaluate_livestream_status_with_probes(
        master_meter,
        shm_stats,
        recording_active,
        is_b2b_master_device_installed(),
        detect_obs_process(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn shared_memory_ring_handles_audio_underrun_overrun_stale_heartbeat_and_consumer_epoch_realign()
    {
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
        assert_eq!(rx[1024], 0.0);
        assert_eq!(prod.stats().underrun_count, 1);

        // Trigger overrun by attempting >16384 frames without reading
        let huge = vec![0.2f32; (B2B_SHM_CAPACITY_FRAMES + 100) * 2];
        let written = prod.write_frames(&huge);
        assert_eq!(written, B2B_SHM_CAPACITY_FRAMES);
        assert_eq!(prod.stats().overrun_count, 1);

        // Sleep/wake recovery bumps epoch ONLY (never mutates consumer read_frame_index from producer)
        let prev_epoch = prod.stats().epoch;
        prod.recover_after_wake();
        assert_eq!(prod.stats().epoch, prev_epoch + 1);

        // Consumer observes new epoch on next read_frames, realigns cursor, drops stale backlog cleanly
        let mut post_wake = vec![0.9f32; 128];
        let got_after_wake = cons.read_frames(&mut post_wake);
        assert_eq!(got_after_wake, 0);
        assert!(post_wake.iter().all(|&s| s == 0.0));
        assert_eq!(prod.stats().buffered_frames, 0);

        // Verify stale heartbeat (>2s old) produces silence even if frames are queued
        assert_eq!(prod.write_frames(&tx), 512);
        unsafe {
            prod.ptr
                .as_ref()
                .producer_heartbeat_ns
                .store(now_ns().saturating_sub(5_000_000_000), Ordering::Relaxed);
        }
        let mut stale_out = vec![0.5f32; 256];
        assert_eq!(cons.read_frames(&mut stale_out), 0);
        assert!(stale_out.iter().all(|&s| s == 0.0));

        drop(cons);
        drop(prod);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn verifies_exact_c11_header_binary_abi_and_cross_language_ipc() {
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
#include <stdalign.h>
#include <fcntl.h>
#include <sys/mman.h>
#include <unistd.h>
#include <math.h>
#include "b2b_shm_ring.h"

int main(int argc, char **argv) {
    if (argc < 2) return 2;
    if (alignof(B2BMasterShmV1) != 64) return 8;
    if (sizeof(B2BMasterShmV1) != 131264) return 9;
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
    if (alignof(B2BMasterShmV1) != 64) return 8;
    if (sizeof(B2BMasterShmV1) != 131264) return 9;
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
