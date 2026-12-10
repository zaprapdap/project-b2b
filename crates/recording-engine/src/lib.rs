// SPDX-License-Identifier: GPL-3.0-or-later
//! Multitrack 3-stream B2B Session Recorder (Section 8.2).
//!
//! Simultaneously records three sample-locked 48 kHz stereo streams:
//! - Track 1: DJ 1 (`track_01_dj1.{wav|flac}`)
//! - Track 2: DJ 2 (`track_02_dj2.{wav|flac}`)
//! - Track 3: Combined Master (`track_03_master.{wav|flac}`)
//!
//! Uses 3 wait-free SPSC ring buffers pushed in lockstep whole stereo frames so tracks never
//! desynchronize or split L/R channels on overrun, supports automatic RF64 (>4 GiB) WAV
//! headers, real UTC BWF timestamps, error surfacing (`last_error()`), and clean `Drop`.

pub mod flac;
pub mod wav;

use b2b_audio_engine::{spsc_ring_buffer, RingProducer};
use b2b_audio_protocol::INTERNAL_SAMPLE_RATE;
use b2b_session_protocol::json::{JsonObjectBuilder, JsonValue};
use flac::LosslessFlacWriter;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use wav::{CrashSafeWavWriter, WavSampleFormat};

/// Return the default user-writable recordings folder (`~/Music/B2B Connect Recordings`),
/// never pointing at volatile `/tmp`.
pub fn default_recording_dir() -> PathBuf {
    #[cfg(windows)]
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from);
    #[cfg(not(windows))]
    let home = std::env::var_os("HOME").map(PathBuf::from);

    if let Some(h) = home {
        h.join("Music").join("B2B Connect Recordings")
    } else {
        PathBuf::from("B2B Connect Recordings")
    }
}

/// Convert Unix epoch seconds to UTC `(YYYY-MM-DD, HH:MM:SS)` using Howard Hinnant's exact civil algorithm.
fn unix_secs_to_utc_date_time(unix_secs: u64) -> (String, String) {
    let secs_of_day = unix_secs % 86_400;
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    let z = (unix_secs / 86_400) as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = if m <= 2 { y + 1 } else { y };

    (
        format!("{:04}-{:02}-{:02}", year, m, d),
        format!("{:02}:{:02}:{:02}", hour, minute, second),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordingFormat {
    WavFloat32,
    WavPcm24,
    Flac24,
}

impl RecordingFormat {
    pub const fn extension(self) -> &'static str {
        match self {
            Self::WavFloat32 | Self::WavPcm24 => "wav",
            Self::Flac24 => "flac",
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WavFloat32 => "wav_float32",
            Self::WavPcm24 => "wav_pcm24",
            Self::Flac24 => "flac_24bit",
        }
    }
}

#[derive(Debug, Clone)]
pub struct RecordingConfig {
    pub output_dir: PathBuf,
    pub session_id: String,
    pub room_code: String,
    pub dj1_name: String,
    pub dj2_name: String,
    pub format: RecordingFormat,
    /// Honest estimated remote capture-to-mix offset (ms) derived from RTCP/WAN clock offset,
    /// NOT claiming Internet packet arrival equals remote acoustic playback time.
    pub dj2_estimated_capture_offset_ms: Option<f64>,
    pub dj2_offset_confidence_ms: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct RecordingSummary {
    pub session_dir: PathBuf,
    pub track_dj1: PathBuf,
    pub track_dj2: PathBuf,
    pub track_master: PathBuf,
    pub manifest_path: PathBuf,
    pub frames_recorded: u64,
    pub dropped_samples: u64,
    pub format: RecordingFormat,
}

enum TrackWriter {
    Wav(CrashSafeWavWriter),
    Flac(LosslessFlacWriter),
}

impl TrackWriter {
    fn create(
        path: &Path,
        fmt: RecordingFormat,
        desc: &str,
        date: &str,
        time: &str,
    ) -> io::Result<Self> {
        match fmt {
            RecordingFormat::WavFloat32 => Ok(Self::Wav(CrashSafeWavWriter::create(
                path,
                INTERNAL_SAMPLE_RATE,
                2,
                WavSampleFormat::Float32,
                desc,
                date,
                time,
            )?)),
            RecordingFormat::WavPcm24 => Ok(Self::Wav(CrashSafeWavWriter::create(
                path,
                INTERNAL_SAMPLE_RATE,
                2,
                WavSampleFormat::Pcm24,
                desc,
                date,
                time,
            )?)),
            RecordingFormat::Flac24 => Ok(Self::Flac(LosslessFlacWriter::create(
                path,
                INTERNAL_SAMPLE_RATE,
                2,
                5,
            )?)),
        }
    }

    fn write(&mut self, samples: &[f32]) -> io::Result<()> {
        match self {
            Self::Wav(w) => w.write_interleaved_f32(samples),
            Self::Flac(f) => f.write_interleaved_f32(samples),
        }
    }

    fn sync_crash_headers(&mut self) -> io::Result<()> {
        match self {
            Self::Wav(w) => w.sync_headers(),
            Self::Flac(_) => Ok(()),
        }
    }

    fn finalize(self) -> io::Result<(u64, u64)> {
        match self {
            Self::Wav(w) => w.finalize(),
            Self::Flac(f) => f.finalize(),
        }
    }
}

/// Real-time safe handle pushed to from the audio mixer thread.
/// Performs ZERO allocations, ZERO locks, and ZERO disk I/O inside [`Self::push_block`].
pub struct MultitrackRecorder {
    tx_dj1: RingProducer<f32>,
    tx_dj2: RingProducer<f32>,
    tx_master: RingProducer<f32>,
    stop_flag: Arc<AtomicBool>,
    active: Arc<AtomicBool>,
    has_error: Arc<AtomicBool>,
    last_error: Arc<Mutex<Option<String>>>,
    dropped_samples: Arc<AtomicU64>,
    frames_written: Arc<AtomicU64>,
    worker: Option<JoinHandle<io::Result<RecordingSummary>>>,
    session_dir: PathBuf,
    format: RecordingFormat,
}

impl MultitrackRecorder {
    /// Explicitly start a 3-track recording session (never called automatically without user action).
    pub fn start(cfg: RecordingConfig) -> io::Result<Self> {
        let now_dur = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let now_ms = now_dur.as_millis() as u64;
        let (date_str, time_str) = unix_secs_to_utc_date_time(now_dur.as_secs());

        let folder_name = format!(
            "b2b_{}_{}",
            cfg.room_code.replace(['/', '\\', ' ', ':'], "_"),
            now_ms
        );
        let session_dir = cfg.output_dir.join(folder_name);
        fs::create_dir_all(&session_dir)?;

        let ext = cfg.format.extension();
        let track_dj1 = session_dir.join(format!("track_01_dj1.{}", ext));
        let track_dj2 = session_dir.join(format!("track_02_dj2.{}", ext));
        let track_master = session_dir.join(format!("track_03_master.{}", ext));
        let manifest_path = session_dir.join("session_manifest.json");

        let mut w1 = TrackWriter::create(
            &track_dj1,
            cfg.format,
            &format!("B2B Connect Track 1 - {}", cfg.dj1_name),
            &date_str,
            &time_str,
        )?;
        let mut w2 = TrackWriter::create(
            &track_dj2,
            cfg.format,
            &format!("B2B Connect Track 2 - {}", cfg.dj2_name),
            &date_str,
            &time_str,
        )?;
        let mut w3 = TrackWriter::create(
            &track_master,
            cfg.format,
            "B2B Connect Track 3 - Combined B2B Master",
            &date_str,
            &time_str,
        )?;

        // 4 seconds of stereo 48 kHz float headroom per ring (~384k floats) prevents disk jitter drops
        let ring_cap = 524_288;
        let (tx_dj1, mut rx_dj1) = spsc_ring_buffer::<f32>(ring_cap);
        let (tx_dj2, mut rx_dj2) = spsc_ring_buffer::<f32>(ring_cap);
        let (tx_master, mut rx_master) = spsc_ring_buffer::<f32>(ring_cap);

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_c = Arc::clone(&stop_flag);
        let active = Arc::new(AtomicBool::new(true));
        let active_c = Arc::clone(&active);
        let has_error = Arc::new(AtomicBool::new(false));
        let has_err_c = Arc::clone(&has_error);
        let last_error = Arc::new(Mutex::new(None));
        let last_err_c = Arc::clone(&last_error);
        let dropped_samples = Arc::new(AtomicU64::new(0));
        let dropped_c = Arc::clone(&dropped_samples);
        let frames_written = Arc::new(AtomicU64::new(0));
        let frames_c = Arc::clone(&frames_written);

        let session_dir_c = session_dir.clone();
        let fmt = cfg.format;

        // Write initial manifest immediately so metadata exists even before clean stop
        let _ = write_manifest(
            &manifest_path,
            &cfg,
            now_ms,
            0,
            &track_dj1,
            &track_dj2,
            &track_master,
            (0, 0, 0),
        );

        let worker = thread::Builder::new()
            .name("b2b-recorder-disk".into())
            .spawn(move || {
                let mut buf1 = vec![0.0f32; 8192];
                let mut buf2 = vec![0.0f32; 8192];
                let mut buf3 = vec![0.0f32; 8192];
                let mut last_sync = Instant::now();

                let result: io::Result<RecordingSummary> = (|| {
                    loop {
                        let mut did_work = false;

                        // Pop whole stereo pairs (even counts) so L/R never splits across calls
                        let n1 = rx_dj1.len() & !1;
                        if n1 > 0 {
                            let take = n1.min(buf1.len());
                            let got = rx_dj1.pop_slice(&mut buf1[..take]);
                            w1.write(&buf1[..got])?;
                            did_work = true;
                        }
                        let n2 = rx_dj2.len() & !1;
                        if n2 > 0 {
                            let take = n2.min(buf2.len());
                            let got = rx_dj2.pop_slice(&mut buf2[..take]);
                            w2.write(&buf2[..got])?;
                            did_work = true;
                        }
                        let n3 = rx_master.len() & !1;
                        if n3 > 0 {
                            let take = n3.min(buf3.len());
                            let got = rx_master.pop_slice(&mut buf3[..take]);
                            w3.write(&buf3[..got])?;
                            frames_c.fetch_add((got / 2) as u64, Ordering::Relaxed);
                            did_work = true;
                        }

                        if last_sync.elapsed() >= Duration::from_secs(1) {
                            w1.sync_crash_headers()?;
                            w2.sync_crash_headers()?;
                            w3.sync_crash_headers()?;
                            last_sync = Instant::now();
                        }

                        if !did_work {
                            if stop_c.load(Ordering::Acquire) {
                                break;
                            }
                            thread::sleep(Duration::from_millis(5));
                        }
                    }

                    let (_, b1) = w1.finalize()?;
                    let (_, b2) = w2.finalize()?;
                    let (total_frames, b3) = w3.finalize()?;
                    frames_c.store(total_frames, Ordering::Relaxed);

                    write_manifest(
                        &manifest_path,
                        &cfg,
                        now_ms,
                        total_frames,
                        &track_dj1,
                        &track_dj2,
                        &track_master,
                        (b1, b2, b3),
                    )?;

                    Ok(RecordingSummary {
                        session_dir: session_dir_c,
                        track_dj1,
                        track_dj2,
                        track_master,
                        manifest_path,
                        frames_recorded: total_frames,
                        dropped_samples: dropped_c.load(Ordering::Relaxed),
                        format: fmt,
                    })
                })();

                if let Err(ref e) = result {
                    if let Ok(mut guard) = last_err_c.lock() {
                        *guard = Some(e.to_string());
                    }
                    has_err_c.store(true, Ordering::Release);
                }
                active_c.store(false, Ordering::Release);
                result
            })?;

        Ok(Self {
            tx_dj1,
            tx_dj2,
            tx_master,
            stop_flag,
            active,
            has_error,
            last_error,
            dropped_samples,
            frames_written,
            worker: Some(worker),
            session_dir,
            format: fmt,
        })
    }

    /// Push synchronized stereo blocks for DJ 1, DJ 2, and Master from the real-time audio thread.
    /// Wait-free, zero allocations, zero syscalls.
    ///
    /// Computes the minimum whole-frame capacity across all 3 rings so all 3 tracks stay
    /// sample-locked and never split L/R stereo pairs even during severe disk-I/O overruns.
    #[inline]
    pub fn push_block(&mut self, dj1: &[f32], dj2: &[f32], master: &[f32]) {
        let req_frames = (dj1.len().min(dj2.len()).min(master.len())) / 2;
        if req_frames == 0 {
            return;
        }
        let min_free_samples = self
            .tx_dj1
            .available_write()
            .min(self.tx_dj2.available_write())
            .min(self.tx_master.available_write());
        let fit_frames = req_frames.min(min_free_samples / 2);
        let fit_samples = fit_frames * 2;

        if fit_samples > 0 {
            let _ = self.tx_dj1.push_slice(&dj1[..fit_samples]);
            let _ = self.tx_dj2.push_slice(&dj2[..fit_samples]);
            let _ = self.tx_master.push_slice(&master[..fit_samples]);
        }

        let dropped_frames = req_frames - fit_frames;
        if dropped_frames > 0 {
            self.dropped_samples
                .fetch_add((dropped_frames * 2 * 3) as u64, Ordering::Relaxed);
        }
    }

    pub fn is_active(&self) -> bool {
        self.worker.is_some() && self.active.load(Ordering::Acquire)
    }

    /// Lock-free check for whether the background recording worker encountered a disk I/O error.
    #[inline]
    pub fn has_error(&self) -> bool {
        self.has_error.load(Ordering::Acquire)
    }

    /// Return the disk-writer error if the recording worker stopped due to an I/O failure (e.g. disk full).
    /// Lock-free fast path returns `None` without touching any mutex when no error has occurred.
    pub fn last_error(&self) -> Option<String> {
        if !self.has_error() {
            return None;
        }
        self.last_error.lock().ok().and_then(|g| g.clone())
    }

    pub fn frames_written(&self) -> u64 {
        self.frames_written.load(Ordering::Relaxed)
    }

    pub fn session_dir(&self) -> &Path {
        &self.session_dir
    }

    pub fn format(&self) -> RecordingFormat {
        self.format
    }

    /// Stop recording cleanly, draining all buffered samples and finalizing WAV/FLAC headers & manifest.
    pub fn stop(mut self) -> io::Result<RecordingSummary> {
        self.stop_flag.store(true, Ordering::Release);
        match self.worker.take() {
            Some(handle) => handle
                .join()
                .map_err(|_| io::Error::other("recording thread panicked"))?,
            None => Err(io::Error::other("recorder already stopped")),
        }
    }
}

impl Drop for MultitrackRecorder {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn write_manifest(
    path: &Path,
    cfg: &RecordingConfig,
    started_at_unix_ms: u64,
    total_frames: u64,
    p1: &Path,
    p2: &Path,
    p3: &Path,
    sizes: (u64, u64, u64),
) -> io::Result<()> {
    let duration_secs = (total_frames as f64) / (INTERNAL_SAMPLE_RATE as f64);
    let tracks = JsonValue::Array(vec![
        JsonObjectBuilder::new()
            .str("id", "track_01_dj1")
            .str("label", &cfg.dj1_name)
            .str("file", p1.file_name().unwrap().to_string_lossy())
            .u64("bytes", sizes.0)
            .build(),
        JsonObjectBuilder::new()
            .str("id", "track_02_dj2")
            .str("label", &cfg.dj2_name)
            .str("file", p2.file_name().unwrap().to_string_lossy())
            .u64("bytes", sizes.1)
            .build(),
        JsonObjectBuilder::new()
            .str("id", "track_03_master")
            .str("label", "B2B Master Combined")
            .str("file", p3.file_name().unwrap().to_string_lossy())
            .u64("bytes", sizes.2)
            .build(),
    ]);

    let mut root = JsonObjectBuilder::new()
        .str("session_id", &cfg.session_id)
        .str("room_code", &cfg.room_code)
        .str("format", cfg.format.as_str())
        .u64("sample_rate", INTERNAL_SAMPLE_RATE as u64)
        .u64("channels", 2)
        .u64("started_at_unix_ms", started_at_unix_ms)
        .u64("total_frames", total_frames)
        .f64("duration_seconds", duration_secs)
        .str(
            "timeline_alignment_note",
            "All 3 tracks share the Master Host sample clock starting at frame 0. Remote DJ 2 arrival includes network + jitter latency; estimated capture offset is recorded separately rather than conflating arrival time with remote playback time.",
        )
        .value("tracks", tracks);

    if let Some(off) = cfg.dj2_estimated_capture_offset_ms {
        root = root.f64("dj2_estimated_capture_offset_ms", off);
    }
    if let Some(conf) = cfg.dj2_offset_confidence_ms {
        root = root.f64("dj2_offset_confidence_ms", conf);
    }

    fs::write(path, root.build().to_json_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wav::read_wav_f32;

    #[test]
    fn utc_date_time_formatter_matches_known_epochs() {
        assert_eq!(
            unix_secs_to_utc_date_time(0),
            ("1970-01-01".into(), "00:00:00".into())
        );
        // 2024-02-29T23:59:59Z (leap year)
        assert_eq!(
            unix_secs_to_utc_date_time(1_709_251_199),
            ("2024-02-29".into(), "23:59:59".into())
        );
    }

    #[test]
    fn wav_writer_upgrades_in_place_to_rf64_above_threshold() {
        let path = std::env::temp_dir().join("b2b_rf64_upgrade_test.wav");
        let _ = fs::remove_file(&path);
        let mut w = CrashSafeWavWriter::create(
            &path,
            48_000,
            2,
            WavSampleFormat::Float32,
            "RF64 Test",
            "2026-12-10",
            "12:34:56",
        )
        .unwrap();
        // Force RF64 threshold to 4 KiB to test upgrade path without writing 4 GiB
        w.set_rf64_threshold_for_test(4096);
        let samples = vec![0.35f32; 4096]; // 16 KiB > 4 KiB
        w.write_interleaved_f32(&samples).unwrap();
        let (frames, _) = w.finalize().unwrap();
        assert_eq!(frames, 2048);

        let raw = fs::read(&path).unwrap();
        assert_eq!(&raw[0..4], b"RF64");
        assert_eq!(&raw[12..16], b"ds64");

        let (sr, ch, back) = read_wav_f32(&path).unwrap();
        assert_eq!((sr, ch, back.len()), (48_000, 2, 4096));
        assert!((back[100] - 0.35).abs() < 1e-6);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn records_three_synchronized_wav_tracks_and_manifest() {
        let tmp = std::env::temp_dir().join("b2b_rec_test_wav");
        let _ = fs::remove_dir_all(&tmp);
        let cfg = RecordingConfig {
            output_dir: tmp.clone(),
            session_id: "sess-rec-1".into(),
            room_code: "ABCD-EFGH".into(),
            dj1_name: "DJ Stockholm".into(),
            dj2_name: "DJ Berlin".into(),
            format: RecordingFormat::WavFloat32,
            dj2_estimated_capture_offset_ms: Some(74.5),
            dj2_offset_confidence_ms: Some(4.2),
        };
        let mut rec = MultitrackRecorder::start(cfg).unwrap();

        let frames = 4800usize; // 100 ms
        let dj1 = vec![0.25f32; frames * 2];
        let dj2 = vec![0.50f32; frames * 2];
        let master = vec![0.75f32; frames * 2];
        rec.push_block(&dj1, &dj2, &master);

        let summary = rec.stop().unwrap();
        assert_eq!(summary.dropped_samples, 0);
        assert_eq!(summary.frames_recorded, frames as u64);

        let (sr1, ch1, s1) = read_wav_f32(&summary.track_dj1).unwrap();
        let (sr2, ch2, s2) = read_wav_f32(&summary.track_dj2).unwrap();
        let (sr3, ch3, s3) = read_wav_f32(&summary.track_master).unwrap();
        assert_eq!((sr1, ch1, s1.len()), (48_000, 2, frames * 2));
        assert_eq!((sr2, ch2, s2.len()), (48_000, 2, frames * 2));
        assert_eq!((sr3, ch3, s3.len()), (48_000, 2, frames * 2));
        assert!((s1[100] - 0.25).abs() < 1e-6);
        assert!((s2[100] - 0.50).abs() < 1e-6);
        assert!((s3[100] - 0.75).abs() < 1e-6);

        let manifest = fs::read_to_string(&summary.manifest_path).unwrap();
        assert!(manifest.contains("dj2_estimated_capture_offset_ms"));
        assert!(manifest.contains("track_03_master.wav"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn records_three_lossless_flac_tracks_via_real_libflac() {
        assert!(
            flac::is_flac_available(),
            "libFLAC should be available on test host"
        );
        let tmp = std::env::temp_dir().join("b2b_rec_test_flac");
        let _ = fs::remove_dir_all(&tmp);
        let cfg = RecordingConfig {
            output_dir: tmp.clone(),
            session_id: "sess-rec-flac".into(),
            room_code: "2345-6789".into(),
            dj1_name: "DJ A".into(),
            dj2_name: "DJ B".into(),
            format: RecordingFormat::Flac24,
            dj2_estimated_capture_offset_ms: None,
            dj2_offset_confidence_ms: None,
        };
        let mut rec = MultitrackRecorder::start(cfg).unwrap();
        let frames = 9600usize; // 200 ms
        let mut dj1 = vec![0.0f32; frames * 2];
        let mut dj2 = vec![0.0f32; frames * 2];
        let mut master = vec![0.0f32; frames * 2];
        for i in 0..frames {
            let t = i as f32 / 48_000.0;
            let a = 0.4 * (std::f32::consts::TAU * 440.0 * t).sin();
            let b = 0.4 * (std::f32::consts::TAU * 554.37 * t).sin();
            dj1[2 * i] = a;
            dj1[2 * i + 1] = a;
            dj2[2 * i] = b;
            dj2[2 * i + 1] = b;
            master[2 * i] = a + b;
            master[2 * i + 1] = a + b;
        }
        rec.push_block(&dj1, &dj2, &master);
        let summary = rec.stop().unwrap();
        assert_eq!(summary.dropped_samples, 0);
        // Verify genuine FLAC magic header ("fLaC") on all 3 tracks
        for p in [&summary.track_dj1, &summary.track_dj2, &summary.track_master] {
            let bytes = fs::read(p).unwrap();
            assert!(bytes.len() > 200, "FLAC track too small: {:?}", p);
            assert_eq!(&bytes[0..4], b"fLaC", "invalid FLAC magic header on {:?}", p);
        }
        let _ = fs::remove_dir_all(&tmp);
    }
}
