// SPDX-License-Identifier: GPL-3.0-or-later
//! Local DJ booth monitoring playback engine with independent remote incoming volume control,
//! optional local passthrough mix, non-48 kHz automatic resampling, zero-click parameter smoothing,
//! underrun silence protection, and native OS output enumeration & live sinks.

use b2b_audio_engine::{RingConsumer, StereoResampler};
use b2b_audio_protocol::{db_to_linear, INTERNAL_SAMPLE_RATE};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[cfg(target_os = "linux")]
pub mod alsa_backend;
pub mod broadcast;
#[cfg(target_os = "macos")]
pub mod coreaudio_backend;
#[cfg(target_os = "windows")]
pub mod wasapi_backend;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioOutputDevice {
    pub id: String,
    pub name: String,
    pub host_api: String,
    pub channels: u16,
    pub default_sample_rate: u32,
    pub is_default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaybackError {
    DeviceNotFound(String),
    DeviceDisconnected(String),
    BackendUnavailable(String),
}

impl fmt::Display for PlaybackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DeviceNotFound(d) => write!(f, "playback device '{}' not found", d),
            Self::DeviceDisconnected(d) => write!(f, "playback device '{}' disconnected", d),
            Self::BackendUnavailable(m) => write!(f, "playback backend unavailable: {}", m),
        }
    }
}

impl std::error::Error for PlaybackError {}

/// Selects which audio source(s) feed the DJ's local headphone / booth monitoring output.
/// Changing this mode ONLY changes what the local DJ hears — never the broadcast Master Mix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MonitorSourceMode {
    /// Zero-echo club default: hear only the remote B2B partner.
    PartnerOnly = 0,
    /// Broadcast audition: hear the exact post-fader, post-limiter combined Master Bus (works solo too).
    MasterMix = 1,
    /// Independent booth blend: separate Hear Partner + Hear My Booth toggles and level sliders.
    CustomMix = 2,
}

impl MonitorSourceMode {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::MasterMix,
            2 => Self::CustomMix,
            _ => Self::PartnerOnly,
        }
    }

    pub fn from_str_name(s: &str) -> Option<Self> {
        match s {
            "partner_only" => Some(Self::PartnerOnly),
            "master_mix" => Some(Self::MasterMix),
            "custom_mix" => Some(Self::CustomMix),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::PartnerOnly => "partner_only",
            Self::MasterMix => "master_mix",
            Self::CustomMix => "custom_mix",
        }
    }
}

fn linear_to_db(lin: f32) -> f32 {
    if lin <= 1e-5 {
        -96.0
    } else {
        (20.0 * lin.log10()).clamp(-96.0, 12.0)
    }
}

/// Lock-free atomic controls for local headphone/booth monitoring.
/// Changing monitoring mode or gains ONLY affects what this DJ hears locally,
/// never altering the combined Master Mixer broadcast output or 3-track recording.
pub struct MonitorControls {
    mode: AtomicU8,
    remote_gain_bits: AtomicU32,
    local_passthrough_gain_bits: AtomicU32,
    local_monitor_gain_bits: AtomicU32,
    master_monitor_gain_bits: AtomicU32,
    partner_voice_gain_bits: AtomicU32,
    partner_voice_muted: AtomicBool,
    hear_remote: AtomicBool,
    hear_local: AtomicBool,
    feedback_guard_active: AtomicBool,
    muted: AtomicBool,
    underruns: AtomicU64,
}

impl MonitorControls {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            mode: AtomicU8::new(MonitorSourceMode::PartnerOnly as u8),
            remote_gain_bits: AtomicU32::new(1.0f32.to_bits()),
            // Legacy passthrough field stays 0.0 by default for `spawn_with_local_passthrough` callers.
            local_passthrough_gain_bits: AtomicU32::new(0.0f32.to_bits()),
            // Booth Monitor local & master gains default to unity (0.0 dB) when activated by mode/toggle.
            local_monitor_gain_bits: AtomicU32::new(1.0f32.to_bits()),
            master_monitor_gain_bits: AtomicU32::new(1.0f32.to_bits()),
            partner_voice_gain_bits: AtomicU32::new(1.0f32.to_bits()),
            partner_voice_muted: AtomicBool::new(false),
            hear_remote: AtomicBool::new(true),
            hear_local: AtomicBool::new(false),
            feedback_guard_active: AtomicBool::new(false),
            muted: AtomicBool::new(false),
            underruns: AtomicU64::new(0),
        })
    }

    pub fn set_mode(&self, mode: MonitorSourceMode) {
        self.mode.store(mode as u8, Ordering::Relaxed);
    }

    pub fn mode(&self) -> MonitorSourceMode {
        MonitorSourceMode::from_u8(self.mode.load(Ordering::Relaxed))
    }

    pub fn set_remote_gain_db(&self, db: f32) {
        let lin = db_to_linear(db.clamp(-96.0, 12.0));
        self.remote_gain_bits.store(lin.to_bits(), Ordering::Relaxed);
    }

    pub fn set_remote_gain_linear(&self, lin: f32) {
        let clamped = if lin.is_finite() { lin.clamp(0.0, 4.0) } else { 0.0 };
        self.remote_gain_bits
            .store(clamped.to_bits(), Ordering::Relaxed);
    }

    pub fn remote_gain_linear(&self) -> f32 {
        f32::from_bits(self.remote_gain_bits.load(Ordering::Relaxed))
    }

    pub fn remote_gain_db(&self) -> f32 {
        linear_to_db(self.remote_gain_linear())
    }

    pub fn set_local_passthrough_gain_db(&self, db: f32) {
        let lin = db_to_linear(db.clamp(-96.0, 12.0));
        self.local_passthrough_gain_bits
            .store(lin.to_bits(), Ordering::Relaxed);
    }

    pub fn local_passthrough_gain_linear(&self) -> f32 {
        f32::from_bits(self.local_passthrough_gain_bits.load(Ordering::Relaxed))
    }

    pub fn set_local_monitor_gain_db(&self, db: f32) {
        let lin = db_to_linear(db.clamp(-96.0, 12.0));
        self.local_monitor_gain_bits
            .store(lin.to_bits(), Ordering::Relaxed);
    }

    pub fn local_monitor_gain_linear(&self) -> f32 {
        f32::from_bits(self.local_monitor_gain_bits.load(Ordering::Relaxed))
    }

    pub fn local_monitor_gain_db(&self) -> f32 {
        linear_to_db(self.local_monitor_gain_linear())
    }

    pub fn set_master_monitor_gain_db(&self, db: f32) {
        let lin = db_to_linear(db.clamp(-96.0, 12.0));
        self.master_monitor_gain_bits
            .store(lin.to_bits(), Ordering::Relaxed);
    }

    pub fn master_monitor_gain_linear(&self) -> f32 {
        f32::from_bits(self.master_monitor_gain_bits.load(Ordering::Relaxed))
    }

    pub fn master_monitor_gain_db(&self) -> f32 {
        linear_to_db(self.master_monitor_gain_linear())
    }

    pub fn set_partner_voice_gain_db(&self, db: f32) {
        let lin = db_to_linear(db.clamp(-60.0, 12.0));
        self.partner_voice_gain_bits
            .store(lin.to_bits(), Ordering::Relaxed);
    }

    pub fn partner_voice_gain_linear(&self) -> f32 {
        f32::from_bits(self.partner_voice_gain_bits.load(Ordering::Relaxed))
    }

    pub fn partner_voice_gain_db(&self) -> f32 {
        linear_to_db(self.partner_voice_gain_linear())
    }

    pub fn set_partner_voice_muted(&self, muted: bool) {
        self.partner_voice_muted.store(muted, Ordering::Relaxed);
    }

    pub fn is_partner_voice_muted(&self) -> bool {
        self.partner_voice_muted.load(Ordering::Relaxed)
    }

    pub fn set_hear_remote(&self, enabled: bool) {
        self.hear_remote.store(enabled, Ordering::Relaxed);
    }

    pub fn is_hear_remote(&self) -> bool {
        self.hear_remote.load(Ordering::Relaxed)
    }

    pub fn set_hear_local(&self, enabled: bool) {
        self.hear_local.store(enabled, Ordering::Relaxed);
    }

    pub fn is_hear_local(&self) -> bool {
        self.hear_local.load(Ordering::Relaxed)
    }

    /// Automatic ear-protection interlock: when the DJ's capture input is a loopback of the
    /// same device as Local Monitoring Output, setting this to `true` hard-gates local booth
    /// and Master Mix monitoring to silence so feedback cannot build up.
    pub fn set_feedback_guard_active(&self, active: bool) {
        self.feedback_guard_active.store(active, Ordering::Relaxed);
    }

    pub fn is_feedback_guard_active(&self) -> bool {
        self.feedback_guard_active.load(Ordering::Relaxed)
    }

    /// Returns true if the currently selected monitoring mode would audition local/master audio
    /// and is actively being muted by the loopback feedback guard.
    pub fn is_feedback_currently_blocked(&self) -> bool {
        if !self.is_feedback_guard_active() {
            return false;
        }
        match self.mode() {
            MonitorSourceMode::PartnerOnly => false,
            MonitorSourceMode::MasterMix => true,
            MonitorSourceMode::CustomMix => self.is_hear_local(),
        }
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    pub fn underrun_count(&self) -> u64 {
        self.underruns.load(Ordering::Relaxed)
    }

    pub fn record_underrun(&self) {
        self.underruns.fetch_add(1, Ordering::Relaxed);
    }
}

/// Real-time callback-safe sink abstraction for OS playback outputs (ALSA / Core Audio / WASAPI).
pub trait PlaybackSink: Send {
    fn sample_rate(&self) -> u32;
    fn write_interleaved(&mut self, stereo_samples: &[f32]) -> Result<usize, PlaybackError>;
}

impl PlaybackSink for Box<dyn PlaybackSink> {
    fn sample_rate(&self) -> u32 {
        (**self).sample_rate()
    }
    fn write_interleaved(&mut self, stereo_samples: &[f32]) -> Result<usize, PlaybackError> {
        (**self).write_interleaved(stereo_samples)
    }
}

/// Single lockstep audio frame fed into [`PlaybackStreamHandle::spawn_booth_monitor`].
/// Packing remote music, local booth music, booth-safe Master Mix (excluding local voice),
/// and remote partner talkback voice into one SPSC ring makes inter-stream phase drift
/// and voice doubling mathematically impossible.
#[derive(Debug, Clone, Copy, Default)]
pub struct BoothFrame {
    pub remote_l: f32,
    pub remote_r: f32,
    pub local_l: f32,
    pub local_r: f32,
    pub master_l: f32,
    pub master_r: f32,
    pub voice_l: f32,
    pub voice_r: f32,
}

/// Dedicated real-time monitoring playback worker draining lock-free ring buffers, applying
/// 5 ms click-free gain smoothing and optional feedback-loop protection, resampling to the
/// sink's native sample rate if != 48 kHz, and writing to the OS playback sink.
pub struct PlaybackStreamHandle {
    stop_flag: Arc<AtomicBool>,
    controls: Arc<MonitorControls>,
    thread: Option<JoinHandle<()>>,
}

impl PlaybackStreamHandle {
    pub fn spawn<S: PlaybackSink + 'static>(
        sink: S,
        remote_rx: RingConsumer<f32>,
        controls: Arc<MonitorControls>,
    ) -> Self {
        Self::spawn_with_local_passthrough(sink, remote_rx, None, controls)
    }

    pub fn spawn_with_local_passthrough<S: PlaybackSink + 'static>(
        mut sink: S,
        mut remote_rx: RingConsumer<f32>,
        mut local_rx: Option<RingConsumer<f32>>,
        controls: Arc<MonitorControls>,
    ) -> Self {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let ctrl_clone = Arc::clone(&controls);

        let thread = thread::Builder::new()
            .name("b2b-audio-playback".into())
            .spawn(move || {
                let sink_rate = sink.sample_rate().max(8_000);
                let mut resampler = if sink_rate != INTERNAL_SAMPLE_RATE {
                    Some(StereoResampler::new(INTERNAL_SAMPLE_RATE, sink_rate))
                } else {
                    None
                };

                let block_frames = 256usize;
                let mut buf = vec![0.0f32; block_frames * 2];
                let mut local_buf = vec![0.0f32; block_frames * 2];
                let out_ratio = (sink_rate as usize)
                    .div_ceil(INTERNAL_SAMPLE_RATE as usize)
                    .max(1)
                    + 1;
                let mut resampled_buf = vec![0.0f32; block_frames * out_ratio.max(4) * 2];

                let mut current_remote_gain = ctrl_clone.remote_gain_linear();
                let mut current_local_gain = ctrl_clone.local_passthrough_gain_linear();
                let smooth_coeff = 1.0 - (-1.0 / (0.005 * INTERNAL_SAMPLE_RATE as f32)).exp();

                while !stop_clone.load(Ordering::Relaxed) {
                    let read = remote_rx.pop_slice(&mut buf);
                    if read < buf.len() {
                        buf[read..].fill(0.0);
                        if read == 0 {
                            ctrl_clone.record_underrun();
                        }
                    }

                    let local_read = if let Some(ref mut lrx) = local_rx {
                        let lr = lrx.pop_slice(&mut local_buf);
                        if lr < local_buf.len() {
                            local_buf[lr..].fill(0.0);
                        }
                        lr
                    } else {
                        0
                    };

                    let muted = ctrl_clone.is_muted();
                    let target_remote = if muted {
                        0.0
                    } else {
                        ctrl_clone.remote_gain_linear()
                    };
                    let target_local = if muted || ctrl_clone.is_feedback_guard_active() {
                        0.0
                    } else {
                        ctrl_clone.local_passthrough_gain_linear()
                    };

                    for frame in 0..block_frames {
                        current_remote_gain += smooth_coeff * (target_remote - current_remote_gain);
                        current_local_gain += smooth_coeff * (target_local - current_local_gain);
                        let rl = buf[frame * 2] * current_remote_gain;
                        let rr = buf[frame * 2 + 1] * current_remote_gain;
                        let (ll, lr) = if local_read > 0 && current_local_gain > 1e-6 {
                            (
                                local_buf[frame * 2] * current_local_gain,
                                local_buf[frame * 2 + 1] * current_local_gain,
                            )
                        } else {
                            (0.0, 0.0)
                        };
                        buf[frame * 2] = (rl + ll).clamp(-1.0, 1.0);
                        buf[frame * 2 + 1] = (rr + lr).clamp(-1.0, 1.0);
                    }

                    let out_slice = if let Some(ref mut rs) = resampler {
                        let out_frames = rs.process(&buf, &mut resampled_buf);
                        &resampled_buf[..out_frames * 2]
                    } else {
                        &buf[..]
                    };

                    if sink.write_interleaved(out_slice).is_err() {
                        thread::sleep(Duration::from_millis(20));
                    }
                }
            })
            .expect("spawn audio playback thread");

        Self {
            stop_flag,
            controls,
            thread: Some(thread),
        }
    }

    /// Spawn a 3-mode Booth Monitor playback worker (`PartnerOnly` / `MasterMix` / `CustomMix`)
    /// driven by a single lockstep [`BoothFrame`] ring.
    ///
    /// Applies a ~45 ms high-water clock-drift trim (down to ~20 ms) so slight CPU-vs-DAC clock
    /// skew never accumulates 170 ms of latency or triggers producer truncation clicks.
    pub fn spawn_booth_monitor<S: PlaybackSink + 'static>(
        mut sink: S,
        mut frame_rx: RingConsumer<BoothFrame>,
        controls: Arc<MonitorControls>,
    ) -> Self {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let ctrl_clone = Arc::clone(&controls);

        let thread = thread::Builder::new()
            .name("b2b-booth-monitor".into())
            .spawn(move || {
                let sink_rate = sink.sample_rate().max(8_000);
                let mut resampler = if sink_rate != INTERNAL_SAMPLE_RATE {
                    Some(StereoResampler::new(INTERNAL_SAMPLE_RATE, sink_rate))
                } else {
                    None
                };

                let block_frames = 256usize;
                let high_water_frames = 2_160usize; // ~45 ms @ 48 kHz
                let target_frames = 960usize; // ~20 ms @ 48 kHz
                let mut frame_buf = vec![BoothFrame::default(); block_frames];
                let mut trim_buf = vec![BoothFrame::default(); 256];
                let mut mix_buf = vec![0.0f32; block_frames * 2];
                let out_ratio = (sink_rate as usize)
                    .div_ceil(INTERNAL_SAMPLE_RATE as usize)
                    .max(1)
                    + 1;
                let mut resampled_buf = vec![0.0f32; block_frames * out_ratio.max(4) * 2];

                let mut cur_remote = 0.0f32;
                let mut cur_local = 0.0f32;
                let mut cur_master = 0.0f32;
                let mut cur_voice = 0.0f32;
                let smooth_coeff = 1.0 - (-1.0 / (0.005 * INTERNAL_SAMPLE_RATE as f32)).exp();

                while !stop_clone.load(Ordering::Relaxed) {
                    // Trim oldest backlog when hardware DAC clock runs slightly slower than producer
                    let queued = frame_rx.len();
                    if queued > high_water_frames {
                        let mut to_drop = queued - target_frames;
                        while to_drop > 0 {
                            let chunk = to_drop.min(trim_buf.len());
                            let popped = frame_rx.pop_slice(&mut trim_buf[..chunk]);
                            if popped == 0 {
                                break;
                            }
                            to_drop = to_drop.saturating_sub(popped);
                        }
                    }

                    let read = frame_rx.pop_slice(&mut frame_buf);
                    if read < frame_buf.len() {
                        frame_buf[read..].fill(BoothFrame::default());
                        if read == 0 {
                            ctrl_clone.record_underrun();
                        }
                    }

                    let muted = ctrl_clone.is_muted();
                    let guarded = ctrl_clone.is_feedback_guard_active();
                    let target_voice = if muted || ctrl_clone.is_partner_voice_muted() {
                        0.0
                    } else {
                        ctrl_clone.partner_voice_gain_linear()
                    };
                    let (target_remote, target_local, target_master) = if muted {
                        (0.0, 0.0, 0.0)
                    } else {
                        match ctrl_clone.mode() {
                            MonitorSourceMode::PartnerOnly => {
                                (ctrl_clone.remote_gain_linear(), 0.0, 0.0)
                            }
                            MonitorSourceMode::MasterMix => {
                                if guarded {
                                    // Hard ear-protection mute when input loopbacks monitor output!
                                    (0.0, 0.0, 0.0)
                                } else {
                                    (0.0, 0.0, ctrl_clone.master_monitor_gain_linear())
                                }
                            }
                            MonitorSourceMode::CustomMix => {
                                let tr = if ctrl_clone.is_hear_remote() {
                                    ctrl_clone.remote_gain_linear()
                                } else {
                                    0.0
                                };
                                let tl = if ctrl_clone.is_hear_local() && !guarded {
                                    ctrl_clone.local_monitor_gain_linear()
                                } else {
                                    0.0
                                };
                                (tr, tl, 0.0)
                            }
                        }
                    };

                    for (frame, bf) in frame_buf.iter().enumerate() {
                        cur_remote += smooth_coeff * (target_remote - cur_remote);
                        cur_local += smooth_coeff * (target_local - cur_local);
                        cur_master += smooth_coeff * (target_master - cur_master);
                        cur_voice += smooth_coeff * (target_voice - cur_voice);
                        let i = frame * 2;
                        let out_l = bf.remote_l * cur_remote
                            + bf.local_l * cur_local
                            + bf.master_l * cur_master
                            + bf.voice_l * cur_voice;
                        let out_r = bf.remote_r * cur_remote
                            + bf.local_r * cur_local
                            + bf.master_r * cur_master
                            + bf.voice_r * cur_voice;
                        mix_buf[i] = if out_l.is_finite() {
                            out_l.clamp(-1.0, 1.0)
                        } else {
                            0.0
                        };
                        mix_buf[i + 1] = if out_r.is_finite() {
                            out_r.clamp(-1.0, 1.0)
                        } else {
                            0.0
                        };
                    }

                    let out_slice = if let Some(ref mut rs) = resampler {
                        let out_frames = rs.process(&mix_buf, &mut resampled_buf);
                        &resampled_buf[..out_frames * 2]
                    } else {
                        &mix_buf[..]
                    };

                    if sink.write_interleaved(out_slice).is_err() {
                        thread::sleep(Duration::from_millis(20));
                    }
                }
            })
            .expect("spawn booth monitor playback thread");

        Self {
            stop_flag,
            controls,
            thread: Some(thread),
        }
    }

    pub fn controls(&self) -> Arc<MonitorControls> {
        Arc::clone(&self.controls)
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PlaybackStreamHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Independent lock-free playback stream for the **Master Broadcast Output** (e.g. VB-Cable
/// `CABLE Input`, VoiceMeeter VAIO, BlackHole, or spare playback output for OBS Studio).
/// Runs completely off the Local Booth Monitor thread so headphone glitches never stall OBS,
/// trims clock-drift latency at ~45 ms -> ~20 ms, and updates `stream_healthy` honestly on errors.
pub struct BroadcastStreamHandle {
    stop_flag: Arc<AtomicBool>,
    guarded: Arc<AtomicBool>,
    stream_healthy: Arc<AtomicBool>,
    underruns: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
}

impl BroadcastStreamHandle {
    pub fn spawn<S: PlaybackSink + 'static>(
        mut sink: S,
        mut master_rx: RingConsumer<f32>,
        guarded: Arc<AtomicBool>,
        stream_healthy: Arc<AtomicBool>,
    ) -> Self {
        stream_healthy.store(true, Ordering::Release);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let guard_clone = Arc::clone(&guarded);
        let healthy_clone = Arc::clone(&stream_healthy);
        let underruns = Arc::new(AtomicU64::new(0));
        let underruns_clone = Arc::clone(&underruns);

        let thread = thread::Builder::new()
            .name("b2b-broadcast-out".into())
            .spawn(move || {
                let sink_rate = sink.sample_rate().max(8_000);
                let mut resampler = if sink_rate != INTERNAL_SAMPLE_RATE {
                    Some(StereoResampler::new(INTERNAL_SAMPLE_RATE, sink_rate))
                } else {
                    None
                };

                let block_frames = 256usize;
                let high_water_samples = 2_160usize * 2; // ~45 ms stereo @ 48 kHz
                let target_samples = 960usize * 2; // ~20 ms stereo @ 48 kHz
                let mut buf = vec![0.0f32; block_frames * 2];
                let mut trim_buf = vec![0.0f32; 512];
                let out_ratio = (sink_rate as usize)
                    .div_ceil(INTERNAL_SAMPLE_RATE as usize)
                    .max(1)
                    + 1;
                let mut resampled_buf = vec![0.0f32; block_frames * out_ratio.max(4) * 2];

                let mut cur_gain = if guard_clone.load(Ordering::Relaxed) {
                    0.0f32
                } else {
                    1.0f32
                };
                let smooth_coeff = 1.0 - (-1.0 / (0.005 * INTERNAL_SAMPLE_RATE as f32)).exp();

                while !stop_clone.load(Ordering::Relaxed) {
                    // Trim oldest interleaved pairs if broadcast device clock runs slower than CPU
                    let queued = master_rx.len();
                    if queued > high_water_samples {
                        let mut to_drop = (queued - target_samples) & !1usize; // preserve stereo pair alignment!
                        while to_drop > 0 {
                            let chunk = to_drop.min(trim_buf.len()) & !1usize;
                            if chunk == 0 {
                                break;
                            }
                            let popped = master_rx.pop_slice(&mut trim_buf[..chunk]);
                            if popped == 0 {
                                break;
                            }
                            to_drop = to_drop.saturating_sub(popped);
                        }
                    }

                    let read = master_rx.pop_slice(&mut buf);
                    if read < buf.len() {
                        buf[read..].fill(0.0);
                        if read == 0 {
                            underruns_clone.fetch_add(1, Ordering::Relaxed);
                        }
                    }

                    let target_gain = if guard_clone.load(Ordering::Relaxed) {
                        0.0f32
                    } else {
                        1.0f32
                    };

                    for frame in 0..block_frames {
                        cur_gain += smooth_coeff * (target_gain - cur_gain);
                        let i = frame * 2;
                        buf[i] = (buf[i] * cur_gain).clamp(-1.0, 1.0);
                        buf[i + 1] = (buf[i + 1] * cur_gain).clamp(-1.0, 1.0);
                    }

                    let out_slice = if let Some(ref mut rs) = resampler {
                        let out_frames = rs.process(&buf, &mut resampled_buf);
                        &resampled_buf[..out_frames * 2]
                    } else {
                        &buf[..]
                    };

                    if sink.write_interleaved(out_slice).is_err() {
                        healthy_clone.store(false, Ordering::Relaxed);
                        thread::sleep(Duration::from_millis(20));
                    } else {
                        healthy_clone.store(true, Ordering::Relaxed);
                    }
                }
                healthy_clone.store(false, Ordering::Release);
            })
            .expect("spawn broadcast output thread");

        Self {
            stop_flag,
            guarded,
            stream_healthy,
            underruns,
            thread: Some(thread),
        }
    }

    pub fn is_guarded(&self) -> bool {
        self.guarded.load(Ordering::Relaxed)
    }

    pub fn is_healthy(&self) -> bool {
        self.stream_healthy.load(Ordering::Relaxed)
    }

    pub fn underrun_count(&self) -> u64 {
        self.underruns.load(Ordering::Relaxed)
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for BroadcastStreamHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Enumerate real local monitoring output devices available on the current OS.
pub fn enumerate_output_devices() -> Vec<AudioOutputDevice> {
    #[cfg(target_os = "linux")]
    let devices = alsa_backend::enumerate_alsa_outputs();
    #[cfg(target_os = "macos")]
    let devices = coreaudio_backend::enumerate_coreaudio_outputs();
    #[cfg(target_os = "windows")]
    let devices = wasapi_backend::enumerate_wasapi_outputs();
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    let devices = Vec::new();

    if !devices.is_empty() {
        return devices;
    }

    // Graceful fallback entry on headless CI machines with no physical sound card
    let host = if cfg!(target_os = "macos") {
        "Core Audio"
    } else if cfg!(target_os = "windows") {
        "WASAPI"
    } else {
        "ALSA"
    };
    vec![AudioOutputDevice {
        id: "default".into(),
        name: format!("System Default Monitoring Output ({})", host),
        host_api: host.into(),
        channels: 2,
        default_sample_rate: INTERNAL_SAMPLE_RATE,
        is_default: true,
    }]
}

/// Open a live OS monitoring playback sink for `device_id` (`"default"` uses the OS default output).
pub fn open_playback_sink(
    device_id: &str,
    sample_rate: u32,
) -> Result<Box<dyn PlaybackSink>, PlaybackError> {
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(alsa_backend::AlsaPlaybackSink::open(
            device_id,
            sample_rate,
        )?))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(Box::new(coreaudio_backend::CoreAudioPlaybackSink::open(
            device_id,
            sample_rate,
        )?))
    }
    #[cfg(target_os = "windows")]
    {
        Ok(Box::new(wasapi_backend::WasapiPlaybackSink::open(
            device_id,
            sample_rate,
        )?))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = (device_id, sample_rate);
        Err(PlaybackError::BackendUnavailable(
            "unsupported operating system".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use b2b_audio_engine::spsc_ring_buffer;
    use std::sync::Mutex;

    struct CollectorSink {
        rate: u32,
        captured: Arc<Mutex<Vec<f32>>>,
    }

    impl PlaybackSink for CollectorSink {
        fn sample_rate(&self) -> u32 {
            self.rate
        }
        fn write_interleaved(&mut self, stereo_samples: &[f32]) -> Result<usize, PlaybackError> {
            self.captured.lock().unwrap().extend_from_slice(stereo_samples);
            thread::sleep(Duration::from_millis(2));
            Ok(stereo_samples.len() / 2)
        }
    }

    #[test]
    fn independent_remote_gain_and_local_passthrough_and_44100_resampling() {
        let (mut tx, rx) = spsc_ring_buffer::<f32>(8192);
        let (mut ltx, lrx) = spsc_ring_buffer::<f32>(8192);
        let controls = MonitorControls::new();
        controls.set_remote_gain_db(-6.0206); // ~0.5x linear
        controls.set_local_passthrough_gain_db(-12.0412); // ~0.25x linear

        tx.push_slice(&vec![0.8f32; 2048]); // 0.8 * 0.5 = 0.4
        ltx.push_slice(&vec![0.4f32; 2048]); // 0.4 * 0.25 = 0.1 -> sum = 0.5

        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = CollectorSink {
            rate: 44_100, // exercise non-48 kHz sink resampling!
            captured: Arc::clone(&captured),
        };
        let mut handle =
            PlaybackStreamHandle::spawn_with_local_passthrough(sink, rx, Some(lrx), controls);
        thread::sleep(Duration::from_millis(40));
        handle.stop();

        let out = captured.lock().unwrap();
        assert!(out.len() >= 1000);
        let settled = out[900];
        assert!(
            (settled - 0.5).abs() < 0.03,
            "expected ~0.5 (remote 0.4 + local passthrough 0.1), got {}",
            settled
        );
    }

    #[test]
    fn booth_monitor_switches_between_partner_master_and_custom_modes() {
        // Test MasterMix mode plays master channel accurately from single lockstep BoothFrame ring
        let (mut tx, rx) = spsc_ring_buffer::<BoothFrame>(8192);
        let controls = MonitorControls::new();
        controls.set_mode(MonitorSourceMode::MasterMix);
        controls.set_master_monitor_gain_db(-6.0206); // ~0.5x linear

        let frames = vec![
            BoothFrame {
                remote_l: 0.2,
                remote_r: 0.2,
                local_l: 0.4,
                local_r: 0.4,
                master_l: 0.8,
                master_r: 0.8, // 0.8 * 0.5 = 0.4
                voice_l: 0.0,
                voice_r: 0.0,
            };
            2048
        ];
        tx.push_slice(&frames);

        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = CollectorSink {
            rate: 48_000,
            captured: Arc::clone(&captured),
        };
        let mut handle =
            PlaybackStreamHandle::spawn_booth_monitor(sink, rx, Arc::clone(&controls));
        thread::sleep(Duration::from_millis(50));
        handle.stop();

        let out = captured.lock().unwrap();
        assert!(out.len() >= 2000);
        let settled = out[1800];
        assert!(
            (settled - 0.4).abs() < 0.03,
            "MasterMix expected ~0.4, got {}",
            settled
        );

        // Test CustomMix with independent Hear Partner + Hear Local
        let (mut tx2, rx2) = spsc_ring_buffer::<BoothFrame>(8192);
        let controls2 = MonitorControls::new();
        controls2.set_mode(MonitorSourceMode::CustomMix);
        controls2.set_hear_remote(true);
        controls2.set_hear_local(true);
        controls2.set_remote_gain_db(-6.0206); // 0.5x
        controls2.set_local_monitor_gain_db(-6.0206); // 0.5x

        let frames2 = vec![
            BoothFrame {
                remote_l: 0.6, // 0.3
                remote_r: 0.6,
                local_l: 0.4, // 0.2 -> sum 0.5
                local_r: 0.4,
                master_l: 0.9,
                master_r: 0.9,
                voice_l: 0.0,
                voice_r: 0.0,
            };
            2048
        ];
        tx2.push_slice(&frames2);

        let captured2 = Arc::new(Mutex::new(Vec::new()));
        let sink2 = CollectorSink {
            rate: 48_000,
            captured: Arc::clone(&captured2),
        };
        let mut handle2 =
            PlaybackStreamHandle::spawn_booth_monitor(sink2, rx2, Arc::clone(&controls2));
        thread::sleep(Duration::from_millis(50));
        handle2.stop();

        let out2 = captured2.lock().unwrap();
        assert!(out2.len() >= 2000);
        assert!(
            (out2[1800] - 0.5).abs() < 0.03,
            "CustomMix expected ~0.5 (0.3 remote + 0.2 local), got {}",
            out2[1800]
        );
    }

    #[test]
    fn booth_monitor_mixes_partner_talkback_voice_cleanly_in_master_and_partner_modes() {
        let (mut tx, rx) = spsc_ring_buffer::<BoothFrame>(8192);
        let controls = MonitorControls::new();
        controls.set_mode(MonitorSourceMode::MasterMix);
        controls.set_master_monitor_gain_db(-6.0206); // 0.5x
        controls.set_partner_voice_gain_db(-6.0206); // 0.5x

        tx.push_slice(&vec![
            BoothFrame {
                remote_l: 0.0,
                remote_r: 0.0,
                local_l: 0.0,
                local_r: 0.0,
                master_l: 0.4, // 0.2
                master_r: 0.4,
                voice_l: 0.6, // 0.3 -> sum 0.5
                voice_r: 0.6,
            };
            2048
        ]);

        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = CollectorSink {
            rate: 48_000,
            captured: Arc::clone(&captured),
        };
        let mut handle =
            PlaybackStreamHandle::spawn_booth_monitor(sink, rx, Arc::clone(&controls));
        thread::sleep(Duration::from_millis(50));
        handle.stop();

        let out = captured.lock().unwrap();
        assert!(out.len() >= 2000);
        assert!(
            (out[1800] - 0.5).abs() < 0.03,
            "MasterMix + Partner Voice expected ~0.5, got {}",
            out[1800]
        );

        // Partner voice mute must silence voice while keeping music audible
        let (mut tx2, rx2) = spsc_ring_buffer::<BoothFrame>(8192);
        let controls2 = MonitorControls::new();
        controls2.set_mode(MonitorSourceMode::PartnerOnly);
        controls2.set_partner_voice_muted(true);
        tx2.push_slice(&vec![
            BoothFrame {
                remote_l: 0.25,
                remote_r: 0.25,
                voice_l: 0.5,
                voice_r: 0.5,
                ..BoothFrame::default()
            };
            2048
        ]);
        let captured2 = Arc::new(Mutex::new(Vec::new()));
        let sink2 = CollectorSink {
            rate: 48_000,
            captured: Arc::clone(&captured2),
        };
        let mut handle2 =
            PlaybackStreamHandle::spawn_booth_monitor(sink2, rx2, Arc::clone(&controls2));
        thread::sleep(Duration::from_millis(50));
        handle2.stop();

        let out2 = captured2.lock().unwrap();
        assert!(out2.len() >= 2000);
        assert!(
            (out2[1800] - 0.25).abs() < 0.03,
            "Partner voice muted expected ~0.25 remote music only, got {}",
            out2[1800]
        );
    }

    #[test]
    fn booth_monitor_feedback_guard_hard_mutes_master_and_local_passthrough() {
        let (mut tx, rx) = spsc_ring_buffer::<BoothFrame>(8192);
        let controls = MonitorControls::new();
        controls.set_mode(MonitorSourceMode::MasterMix);
        controls.set_feedback_guard_active(true);
        assert!(controls.is_feedback_currently_blocked());

        tx.push_slice(&vec![
            BoothFrame {
                remote_l: 0.7,
                remote_r: 0.7,
                local_l: 0.7,
                local_r: 0.7,
                master_l: 0.9,
                master_r: 0.9,
                voice_l: 0.0,
                voice_r: 0.0,
            };
            2048
        ]);

        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = CollectorSink {
            rate: 48_000,
            captured: Arc::clone(&captured),
        };
        let mut handle =
            PlaybackStreamHandle::spawn_booth_monitor(sink, rx, Arc::clone(&controls));
        thread::sleep(Duration::from_millis(45));
        handle.stop();

        let out = captured.lock().unwrap();
        assert!(out.len() >= 1000);
        let max_sample = out.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
        assert!(
            max_sample < 1e-4,
            "Feedback guard must hard-mute MasterMix, got peak {}",
            max_sample
        );
    }

    #[test]
    fn booth_monitor_trims_high_water_clock_drift_backlog() {
        // Fill 4000 frames (> 2160 high-water) with old 0.1 followed by fresh 0.75
        let (mut tx, rx) = spsc_ring_buffer::<BoothFrame>(8192);
        tx.push_slice(&vec![
            BoothFrame {
                master_l: 0.1,
                master_r: 0.1,
                ..BoothFrame::default()
            };
            3040
        ]);
        tx.push_slice(&vec![
            BoothFrame {
                master_l: 0.75,
                master_r: 0.75,
                ..BoothFrame::default()
            };
            960
        ]);

        let controls = MonitorControls::new();
        controls.set_mode(MonitorSourceMode::MasterMix);
        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = CollectorSink {
            rate: 48_000,
            captured: Arc::clone(&captured),
        };
        let mut handle = PlaybackStreamHandle::spawn_booth_monitor(sink, rx, controls);
        thread::sleep(Duration::from_millis(30));
        handle.stop();

        let out = captured.lock().unwrap();
        // High-water trim dropped the old 3040-frame backlog straight down to ~960 fresh frames!
        assert!(
            out.iter().take(1200).any(|&s| s > 0.65),
            "expected high-water clock-drift trim to jump to fresh 0.75 frames immediately"
        );
    }

    #[test]
    fn broadcast_stream_plays_master_mix_respects_guard_and_reports_sink_disconnect() {
        let (mut mtx, mrx) = spsc_ring_buffer::<f32>(8192);
        mtx.push_slice(&vec![0.6f32; 4096]);

        let guarded = Arc::new(AtomicBool::new(false));
        let healthy = Arc::new(AtomicBool::new(false));
        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = CollectorSink {
            rate: 44_100,
            captured: Arc::clone(&captured),
        };
        let mut handle =
            BroadcastStreamHandle::spawn(sink, mrx, Arc::clone(&guarded), Arc::clone(&healthy));
        thread::sleep(Duration::from_millis(45));
        assert!(handle.is_healthy());
        handle.stop();
        assert!(!healthy.load(Ordering::Acquire));

        let out = captured.lock().unwrap();
        assert!(out.len() >= 1000);
        assert!(
            (out[900] - 0.6).abs() < 0.04,
            "BroadcastStreamHandle expected ~0.6 after 44.1 kHz resampling, got {}",
            out[900]
        );

        // Verify guarded mode outputs silence
        let (mut mtx2, mrx2) = spsc_ring_buffer::<f32>(8192);
        mtx2.push_slice(&vec![0.8f32; 4096]);
        let guarded2 = Arc::new(AtomicBool::new(true));
        let healthy2 = Arc::new(AtomicBool::new(false));
        let captured2 = Arc::new(Mutex::new(Vec::new()));
        let sink2 = CollectorSink {
            rate: 48_000,
            captured: Arc::clone(&captured2),
        };
        let mut handle2 = BroadcastStreamHandle::spawn(sink2, mrx2, guarded2, healthy2);
        thread::sleep(Duration::from_millis(45));
        handle2.stop();

        let peak2 = captured2
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.abs())
            .fold(0.0f32, f32::max);
        assert!(peak2 < 1e-4, "Guarded broadcast must be silent, got {}", peak2);

        // Verify write_interleaved error immediately flips stream_healthy -> false (no stale green!)
        struct FailingSink;
        impl PlaybackSink for FailingSink {
            fn sample_rate(&self) -> u32 {
                48_000
            }
            fn write_interleaved(&mut self, _stereo_samples: &[f32]) -> Result<usize, PlaybackError> {
                Err(PlaybackError::DeviceDisconnected("USB device unplugged".into()))
            }
        }
        let (_mtx3, mrx3) = spsc_ring_buffer::<f32>(1024);
        let healthy3 = Arc::new(AtomicBool::new(true));
        let mut handle3 = BroadcastStreamHandle::spawn(
            FailingSink,
            mrx3,
            Arc::new(AtomicBool::new(false)),
            Arc::clone(&healthy3),
        );
        thread::sleep(Duration::from_millis(30));
        assert!(
            !handle3.is_healthy(),
            "Failing broadcast sink must immediately report stream_healthy=false"
        );
        handle3.stop();
    }

    #[test]
    fn enumerates_os_outputs_without_panicking() {
        let outs = enumerate_output_devices();
        assert!(!outs.is_empty());
    }
}
