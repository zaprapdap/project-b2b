// SPDX-License-Identifier: GPL-3.0-or-later
//! Unified B2B Connect Engine Orchestrator shared by `b2b-node` CLI and `apps/desktop` (Tauri 2).
//!
//! Keeps all real-time audio processing, mixing, Opus coding, DTLS-SRTP transport,
//! virtual audio feeding, recording, clock-drift compensation, and optional sync strictly
//! decoupled from the UI thread.

use b2b_audio_codec::{OpusMusicDecoder, OpusMusicEncoder, OpusVoiceDecoder, OpusVoiceEncoder};
use b2b_audio_engine::{
    seq_diff, soft_limit_broadcast_sample, AdaptiveJitterBuffer, ClockDriftController, JitterPop,
    MusicAutoDucker, StereoMeter, StereoResampler, TalkbackControls, VoiceConditioner,
};
use b2b_audio_mixer::{ChannelControls, MasterControls, MasterMixer, MixerMeterSnapshot};
use b2b_audio_playback::MonitorControls;
use b2b_audio_protocol::{
    linear_to_dbfs, AudioBufferHealth, AudioQualityProfile, OpusFrameSize, StereoMeterSnapshot,
    INTERNAL_SAMPLE_RATE, METER_FLOOR_DBFS, VOICE_FRAME_SAMPLES_20MS,
};
use b2b_network_engine::{
    IceServerEndpoint, NetworkMetrics, PeerTransport, SessionDescription, TransportEvent,
    TransportState,
};
use b2b_recording_engine::{
    MultitrackRecorder, RecordingConfig, RecordingFormat, RecordingSummary,
};
use b2b_session_manager::{ActiveSession, SignalingClient};
use b2b_session_protocol::{ParticipantInfo, SignalingMessage};
use b2b_sync_engine::{AudioBpmDetector, LocalLinkDirective, SyncEngine};
use b2b_sync_protocol::{SyncMessage, SyncMode, SyncProvenance, SyncRole, SyncTimelineSnapshot};
use b2b_telemetry::DiagnosticLog;
use b2b_virtual_audio::{
    evaluate_livestream_status, evaluate_livestream_status_with_probes, LivestreamStatus,
    VirtualAudioStats, VirtualMasterProducer,
};
use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const NEGOTIATION_POLL_INTERVAL: Duration = Duration::from_millis(250);
const SIGNALING_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
const DRIFT_ENGAGE_DEADBAND_PPM: f64 = 25.0;
const LINK_SOURCE_STALE_US: u64 = 3_000_000;

/// Resolve the default signaling server URL from runtime env `B2B_SIGNALING_URL`,
/// build-time env `B2B_DEFAULT_SIGNALING_URL`, or local loopback fallback for development.
pub fn default_signaling_url() -> String {
    std::env::var("B2B_SIGNALING_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            option_env!("B2B_DEFAULT_SIGNALING_URL")
                .unwrap_or("ws://127.0.0.1:8787/ws")
                .to_string()
        })
}

/// Shared lock-free mixer/monitoring/talkback controls and optional pre-opened virtual master handle
/// injected by the Desktop app so UI controls stay bound seamlessly across session transitions
/// without ever opening a duplicate shared-memory producer.
pub struct RuntimeSharedControls {
    pub dj1_ctrl: Arc<ChannelControls>,
    pub dj2_ctrl: Arc<ChannelControls>,
    pub master_ctrl: Arc<MasterControls>,
    pub monitor_ctrl: Arc<MonitorControls>,
    pub talkback_ctrl: Arc<TalkbackControls>,
    pub virtual_master: Option<VirtualMasterProducer>,
    pub sync_role: SyncRole,
    pub sync_mode: SyncMode,
    pub tempo_following: bool,
    pub log: DiagnosticLog,
}

/// Audio outputs produced by one deterministic [`B2BPeerRuntime::process_tick_with_mic`] tick.
///
/// Separates `master_broadcast` (sent to OBS & Track 3 recording — includes authorized ON AIR
/// mic voices) from `master_booth` (pure ducked music excluding local & partner voice so the
/// Booth Monitor mixes `partner_voice` exactly ONCE with zero self-echo and zero voice doubling).
pub struct TickAudioOutput<'a> {
    /// Decoded remote DJ stereo music (48 kHz interleaved f32).
    pub remote_music: &'a [f32],
    /// Combined Broadcast Master Bus (music + authorized ON AIR mic voices, never private intercom).
    pub master_broadcast: &'a [f32],
    /// Booth-safe Master Mix (ducked music only; no local voice, no partner voice).
    pub master_booth: &'a [f32],
    /// Decoded remote partner talkback voice expanded to dual-mono stereo (always audible in booth).
    pub partner_voice: &'a [f32],
}

struct VoicePacket {
    seq: u16,
    on_air: bool,
    payload: Vec<u8>,
}

enum VoicePop {
    Packet { payload: Vec<u8>, on_air: bool },
    RecoverWithFec { payload: Vec<u8>, on_air: bool },
    ConcealLoss { on_air: bool },
    Idle,
}

/// Talkspurt-aware jitter reorder queue for intermittent PT=112 mono Opus VoIP frames.
/// Resets cleanly after 3 missing frames (60 ms) when Push-to-Talk is released so long pauses
/// between announcements never spike jitter depth or trigger stale PLC buzz.
struct TalkbackJitterQueue {
    queue: BTreeMap<i64, VoicePacket>,
    highest_ext_seq: Option<i64>,
    next_play_seq: Option<u16>,
    primed: bool,
    priming_ticks: u32,
    consecutive_misses: u32,
    last_on_air: bool,
}

impl TalkbackJitterQueue {
    fn new() -> Self {
        Self {
            queue: BTreeMap::new(),
            highest_ext_seq: None,
            next_play_seq: None,
            primed: false,
            priming_ticks: 0,
            consecutive_misses: 0,
            last_on_air: false,
        }
    }

    fn extend_seq(&mut self, seq: u16) -> i64 {
        match self.highest_ext_seq {
            None => {
                let ext = seq as i64;
                self.highest_ext_seq = Some(ext);
                ext
            }
            Some(hi) => {
                let hi_u16 = (hi & 0xFFFF) as u16;
                let delta = seq_diff(seq, hi_u16) as i64;
                let ext = hi + delta;
                if ext > hi {
                    self.highest_ext_seq = Some(ext);
                }
                ext
            }
        }
    }

    fn push(&mut self, seq: u16, on_air: bool, payload: Vec<u8>) {
        if let Some(next_seq) = self.next_play_seq {
            if seq_diff(seq, next_seq) < 0 {
                return;
            }
        }
        let ext = self.extend_seq(seq);
        self.queue.insert(
            ext,
            VoicePacket {
                seq,
                on_air,
                payload,
            },
        );
        // Cap voice buffer latency at 8 frames (~160 ms)
        while self.queue.len() > 8 {
            if let Some((&oldest_key, _)) = self.queue.iter().next() {
                self.queue.remove(&oldest_key);
                if let Some((_, next_pkt)) = self.queue.iter().next() {
                    self.next_play_seq = Some(next_pkt.seq);
                }
            }
        }
    }

    fn pop_next(&mut self) -> VoicePop {
        if !self.primed {
            if self.queue.is_empty() {
                self.priming_ticks = 0;
                return VoicePop::Idle;
            }
            // Pre-buffer 2 frames (40 ms), or prime after 1 tick so ultra-short taps never stall
            if self.queue.len() < 2 && self.priming_ticks == 0 {
                self.priming_ticks += 1;
                return VoicePop::Idle;
            }
            self.primed = true;
            self.priming_ticks = 0;
            self.consecutive_misses = 0;
            if let Some((_, first)) = self.queue.iter().next() {
                self.next_play_seq = Some(first.seq);
            }
        }

        let Some(expected) = self.next_play_seq else {
            return VoicePop::Idle;
        };

        let exact_key = self
            .queue
            .iter()
            .find(|(_, p)| p.seq == expected)
            .map(|(&k, _)| k);
        if let Some(k) = exact_key {
            let pkt = self.queue.remove(&k).unwrap();
            self.next_play_seq = Some(expected.wrapping_add(1));
            self.consecutive_misses = 0;
            self.last_on_air = pkt.on_air;
            return VoicePop::Packet {
                payload: pkt.payload,
                on_air: pkt.on_air,
            };
        }

        let next_expected = expected.wrapping_add(1);
        let fec = self
            .queue
            .values()
            .find(|p| p.seq == next_expected)
            .map(|p| (p.payload.clone(), p.on_air));
        self.next_play_seq = Some(next_expected);
        self.consecutive_misses += 1;

        if let Some((payload, on_air)) = fec {
            self.last_on_air = on_air;
            return VoicePop::RecoverWithFec { payload, on_air };
        }

        if self.consecutive_misses >= 3 {
            // End of talkspurt (e.g. partner released PTT): reset cleanly to idle silence
            self.queue.clear();
            self.highest_ext_seq = None;
            self.next_play_seq = None;
            self.primed = false;
            self.priming_ticks = 0;
            self.consecutive_misses = 0;
            self.last_on_air = false;
            return VoicePop::Idle;
        }

        VoicePop::ConcealLoss {
            on_air: self.last_on_air,
        }
    }
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn create_peer_transport(
    is_offerer: bool,
    profile: AudioQualityProfile,
    session: &ActiveSession,
    log: &DiagnosticLog,
) -> Result<PeerTransport, String> {
    let any_addr: SocketAddr = "0.0.0.0:0".parse().unwrap();
    let mut transport = match PeerTransport::new(any_addr, is_offerer, profile) {
        Ok(t) => t,
        Err(_) => PeerTransport::new("127.0.0.1:0".parse().unwrap(), is_offerer, profile)
            .map_err(|e| e.to_string())?,
    };

    if !session.ice_servers.is_empty() {
        let endpoints: Vec<IceServerEndpoint> = session
            .ice_servers
            .iter()
            .map(|s| IceServerEndpoint {
                urls: s.urls.clone(),
                username: s.username.clone(),
                credential: s.credential.clone(),
            })
            .collect();
        let warnings = transport.gather_ice_servers(&endpoints);
        for w in warnings {
            log.warn("network", w);
        }
    }
    Ok(transport)
}

/// Timeout-safe, cancellable wait for `PeerJoined` on the host's signaling socket.
/// Sends periodic WebSocket keepalive `Ping` messages so a host can wait indefinitely for DJ 2
/// without hitting the signaling server's idle timeout, and does NOT require holding any engine mutex.
pub fn wait_for_peer_joined(
    sig: &mut SignalingClient,
    cancel: &AtomicBool,
) -> Result<ParticipantInfo, String> {
    sig.set_read_timeout(Some(NEGOTIATION_POLL_INTERVAL))
        .map_err(|e| e.to_string())?;
    let mut last_ping = Instant::now();

    loop {
        if cancel.load(Ordering::Acquire) {
            return Err("session negotiation cancelled".into());
        }
        if last_ping.elapsed() >= SIGNALING_KEEPALIVE_INTERVAL {
            sig.send(&SignalingMessage::Ping {
                ts_ms: unix_now_ms(),
            })
            .map_err(|e| e.to_string())?;
            last_ping = Instant::now();
        }
        match sig.recv_poll().map_err(|e| e.to_string())? {
            Some(SignalingMessage::PeerJoined { participant }) => return Ok(participant),
            Some(SignalingMessage::Ping { ts_ms }) => {
                let _ = sig.send(&SignalingMessage::Pong { ts_ms });
            }
            Some(SignalingMessage::SessionTerminated { reason, .. }) => {
                return Err(format!("session closed while waiting for partner: {}", reason));
            }
            Some(SignalingMessage::Error { code, message }) => {
                return Err(format!("signaling error ({}): {}", code, message));
            }
            Some(_) | None => {}
        }
    }
}

/// Timeout-safe, cancellable wait for `SdpAnswer` on the host's signaling socket.
pub fn wait_for_sdp_answer(
    sig: &mut SignalingClient,
    cancel: &AtomicBool,
) -> Result<SessionDescription, String> {
    sig.set_read_timeout(Some(NEGOTIATION_POLL_INTERVAL))
        .map_err(|e| e.to_string())?;
    let mut last_ping = Instant::now();

    loop {
        if cancel.load(Ordering::Acquire) {
            return Err("session negotiation cancelled".into());
        }
        if last_ping.elapsed() >= SIGNALING_KEEPALIVE_INTERVAL {
            sig.send(&SignalingMessage::Ping {
                ts_ms: unix_now_ms(),
            })
            .map_err(|e| e.to_string())?;
            last_ping = Instant::now();
        }
        match sig.recv_poll().map_err(|e| e.to_string())? {
            Some(SignalingMessage::SdpAnswer { sdp, .. }) => {
                return SessionDescription::parse(&sdp);
            }
            Some(SignalingMessage::Ping { ts_ms }) => {
                let _ = sig.send(&SignalingMessage::Pong { ts_ms });
            }
            Some(SignalingMessage::SessionTerminated { reason, .. }) => {
                return Err(format!("session closed before SDP answer: {}", reason));
            }
            Some(SignalingMessage::Error { code, message }) => {
                return Err(format!("signaling error ({}): {}", code, message));
            }
            Some(_) | None => {}
        }
    }
}

/// Timeout-safe, cancellable wait for `SdpOffer` on the guest's signaling socket.
pub fn wait_for_sdp_offer(
    sig: &mut SignalingClient,
    cancel: &AtomicBool,
) -> Result<(String, SessionDescription), String> {
    sig.set_read_timeout(Some(NEGOTIATION_POLL_INTERVAL))
        .map_err(|e| e.to_string())?;
    let mut last_ping = Instant::now();

    loop {
        if cancel.load(Ordering::Acquire) {
            return Err("session negotiation cancelled".into());
        }
        if last_ping.elapsed() >= SIGNALING_KEEPALIVE_INTERVAL {
            sig.send(&SignalingMessage::Ping {
                ts_ms: unix_now_ms(),
            })
            .map_err(|e| e.to_string())?;
            last_ping = Instant::now();
        }
        match sig.recv_poll().map_err(|e| e.to_string())? {
            Some(SignalingMessage::SdpOffer { from_peer, sdp, .. }) => {
                return Ok((from_peer, SessionDescription::parse(&sdp)?));
            }
            Some(SignalingMessage::Ping { ts_ms }) => {
                let _ = sig.send(&SignalingMessage::Pong { ts_ms });
            }
            Some(SignalingMessage::SessionTerminated { reason, .. }) => {
                return Err(format!("session closed before SDP offer: {}", reason));
            }
            Some(SignalingMessage::Error { code, message }) => {
                return Err(format!("signaling error ({}): {}", code, message));
            }
            Some(_) | None => {}
        }
    }
}

/// Live B2B Peer Runtime coordinating Opus audio, DTLS-SRTP transport, Master Mixer,
/// B2B Master virtual audio output, explicit multitrack recording, clock-drift ASRC,
/// and optional sync.
pub struct B2BPeerRuntime {
    pub session: ActiveSession,
    pub transport: PeerTransport,
    pub encoder: OpusMusicEncoder,
    pub decoder: OpusMusicDecoder,
    pub jitter_buffer: AdaptiveJitterBuffer,
    pub mixer: MasterMixer,
    pub monitor_controls: Arc<MonitorControls>,
    pub talkback_controls: Arc<TalkbackControls>,
    pub local_meter: StereoMeter,
    pub remote_meter: StereoMeter,
    pub virtual_master: Option<VirtualMasterProducer>,
    pub recorder: Option<MultitrackRecorder>,
    pub sync_engine: SyncEngine,
    pub bpm_detector: AudioBpmDetector,
    pub log: DiagnosticLog,
    started_at: Instant,
    opus_tx_scratch: Vec<u8>,
    decode_pcm_scratch: Vec<f32>,
    remote_pcm_scratch: Vec<f32>,
    master_pcm_scratch: Vec<f32>,
    master_booth_pcm_scratch: Vec<f32>,
    voice_encoder: OpusVoiceEncoder,
    voice_decoder: OpusVoiceDecoder,
    voice_conditioner: VoiceConditioner,
    music_ducker: MusicAutoDucker,
    voice_jitter_queue: TalkbackJitterQueue,
    voice_tx_fifo: VecDeque<f32>,
    voice_tx_encode_scratch: Vec<f32>,
    voice_tx_opus_scratch: Vec<u8>,
    voice_rx_decode_scratch: Vec<f32>,
    voice_rx_fifo: VecDeque<f32>,
    voice_rx_cur_on_air: bool,
    local_voice_mono_scratch: Vec<f32>,
    partner_voice_mono_scratch: Vec<f32>,
    partner_voice_stereo_scratch: Vec<f32>,
    local_on_air_gain: f32,
    partner_on_air_gain: f32,
    drift_ctrl: ClockDriftController,
    drift_resampler: StereoResampler,
    drift_resample_scratch: Vec<f32>,
    drift_fifo: VecDeque<f32>,
    recorder_error_logged: bool,
    last_link_update_us: Option<u64>,
    last_fast_sync_tx_us: u64,
}

impl B2BPeerRuntime {
    /// Host a new account-free B2B session via `signaling_url`, gathering real LAN + STUN/TURN
    /// ICE candidates and opening `B2B Master` shared memory.
    pub fn host_and_connect(
        signaling_url: &str,
        dj_name: &str,
        profile: AudioQualityProfile,
        virtual_shm_path: Option<&Path>,
    ) -> Result<(Self, SignalingClient), String> {
        let log = DiagnosticLog::new(256);
        let virtual_master = match virtual_shm_path {
            Some(p) => Some(VirtualMasterProducer::open_at(p).map_err(|e| e.to_string())?),
            None => VirtualMasterProducer::open_default().ok(),
        };
        let shared = RuntimeSharedControls {
            dj1_ctrl: ChannelControls::new("dj1", 0.0),
            dj2_ctrl: ChannelControls::new("dj2", 0.0),
            master_ctrl: MasterControls::new(),
            monitor_ctrl: MonitorControls::new(),
            talkback_ctrl: TalkbackControls::new(),
            virtual_master,
            sync_role: SyncRole::Master,
            sync_mode: SyncMode::BpmOnly,
            tempo_following: true,
            log,
        };
        Self::host_with_controls(signaling_url, dj_name, profile, shared)
    }

    /// Host a new B2B session using pre-bound shared atomic controls and single-owner virtual master.
    pub fn host_with_controls(
        signaling_url: &str,
        dj_name: &str,
        profile: AudioQualityProfile,
        shared: RuntimeSharedControls,
    ) -> Result<(Self, SignalingClient), String> {
        let mut sig = SignalingClient::connect(signaling_url).map_err(|e| e.to_string())?;
        let session = sig.create_session(dj_name).map_err(|e| e.to_string())?;
        shared.log.info(
            "session",
            format!(
                "Created room {} (invite: {})",
                session.room_code, session.invite_url
            ),
        );

        let transport = create_peer_transport(true, profile, &session, &shared.log)?;
        let rt = Self::from_parts(session, transport, profile, shared)?;
        Ok((rt, sig))
    }

    /// Join an existing B2B session by room code or invitation link.
    pub fn join_and_prepare(
        signaling_url: &str,
        room_or_invite: &str,
        dj_name: &str,
        profile: AudioQualityProfile,
    ) -> Result<(Self, SignalingClient), String> {
        let shared = RuntimeSharedControls {
            dj1_ctrl: ChannelControls::new("dj1", 0.0),
            dj2_ctrl: ChannelControls::new("dj2", 0.0),
            master_ctrl: MasterControls::new(),
            monitor_ctrl: MonitorControls::new(),
            talkback_ctrl: TalkbackControls::new(),
            virtual_master: None,
            sync_role: SyncRole::Follower,
            sync_mode: SyncMode::BpmOnly,
            tempo_following: true,
            log: DiagnosticLog::new(256),
        };
        Self::join_with_controls(signaling_url, room_or_invite, dj_name, profile, shared)
    }

    /// Join an existing B2B session using pre-bound shared atomic controls.
    pub fn join_with_controls(
        signaling_url: &str,
        room_or_invite: &str,
        dj_name: &str,
        profile: AudioQualityProfile,
        shared: RuntimeSharedControls,
    ) -> Result<(Self, SignalingClient), String> {
        let mut sig = SignalingClient::connect(signaling_url).map_err(|e| e.to_string())?;
        let session = sig
            .join_session(room_or_invite, dj_name)
            .map_err(|e| e.to_string())?;
        shared
            .log
            .info("session", format!("Joined room {}", session.room_code));

        let transport = create_peer_transport(false, profile, &session, &shared.log)?;
        let rt = Self::from_parts(session, transport, profile, shared)?;
        Ok((rt, sig))
    }

    fn from_parts(
        session: ActiveSession,
        transport: PeerTransport,
        profile: AudioQualityProfile,
        shared: RuntimeSharedControls,
    ) -> Result<Self, String> {
        let encoder = OpusMusicEncoder::new(profile).map_err(|e| e.to_string())?;
        let decoder =
            OpusMusicDecoder::new(profile.config().frame_size).map_err(|e| e.to_string())?;
        let voice_encoder = OpusVoiceEncoder::new().map_err(|e| e.to_string())?;
        let voice_decoder = OpusVoiceDecoder::new().map_err(|e| e.to_string())?;
        let jitter_buffer = AdaptiveJitterBuffer::new(profile.config());
        let mixer = MasterMixer::with_controls(
            vec![shared.dj1_ctrl, shared.dj2_ctrl],
            shared.master_ctrl,
        );
        let spc = profile.config().frame_size.samples_per_channel();
        let frame_interleaved = profile.config().frame_size.interleaved_len();
        let mut sync_engine = SyncEngine::new(shared.sync_role);
        sync_engine.set_is_host(session.is_host);
        sync_engine.set_sync_mode(shared.sync_mode);
        sync_engine.set_tempo_following(shared.tempo_following);

        Ok(Self {
            session,
            transport,
            encoder,
            decoder,
            jitter_buffer,
            mixer,
            monitor_controls: shared.monitor_ctrl,
            talkback_controls: shared.talkback_ctrl,
            local_meter: StereoMeter::new(),
            remote_meter: StereoMeter::new(),
            virtual_master: shared.virtual_master,
            recorder: None,
            sync_engine,
            bpm_detector: AudioBpmDetector::new(),
            log: shared.log,
            started_at: Instant::now(),
            opus_tx_scratch: vec![0u8; 4000],
            decode_pcm_scratch: vec![0.0f32; frame_interleaved],
            remote_pcm_scratch: vec![0.0f32; frame_interleaved],
            master_pcm_scratch: vec![0.0f32; frame_interleaved],
            master_booth_pcm_scratch: vec![0.0f32; frame_interleaved],
            voice_encoder,
            voice_decoder,
            voice_conditioner: VoiceConditioner::new(),
            music_ducker: MusicAutoDucker::new(),
            voice_jitter_queue: TalkbackJitterQueue::new(),
            voice_tx_fifo: VecDeque::with_capacity(VOICE_FRAME_SAMPLES_20MS * 3),
            voice_tx_encode_scratch: vec![0.0f32; VOICE_FRAME_SAMPLES_20MS],
            voice_tx_opus_scratch: vec![0u8; 1024],
            voice_rx_decode_scratch: vec![0.0f32; VOICE_FRAME_SAMPLES_20MS],
            voice_rx_fifo: VecDeque::with_capacity(VOICE_FRAME_SAMPLES_20MS * 4),
            voice_rx_cur_on_air: false,
            local_voice_mono_scratch: vec![0.0f32; spc],
            partner_voice_mono_scratch: vec![0.0f32; spc],
            partner_voice_stereo_scratch: vec![0.0f32; frame_interleaved],
            local_on_air_gain: 0.0,
            partner_on_air_gain: 0.0,
            drift_ctrl: ClockDriftController::new(),
            drift_resampler: StereoResampler::new(INTERNAL_SAMPLE_RATE, INTERNAL_SAMPLE_RATE),
            drift_resample_scratch: vec![0.0f32; (frame_interleaved + 256) * 2],
            drift_fifo: VecDeque::with_capacity(frame_interleaved * 4),
            recorder_error_logged: false,
            last_link_update_us: None,
            last_fast_sync_tx_us: 0,
        })
    }

    /// Reclaim the single-owner `VirtualMasterProducer` when tearing down an active session.
    pub fn take_virtual_master(&mut self) -> Option<VirtualMasterProducer> {
        self.virtual_master.take()
    }

    /// Dynamically switch audio quality profile across Opus encoder, decoder, jitter buffer,
    /// transport bitrate controller, and preallocated PCM scratch buffers.
    pub fn apply_quality_profile(&mut self, profile: AudioQualityProfile) -> Result<(), String> {
        let cfg = profile.config();
        self.encoder
            .apply_profile(profile)
            .map_err(|e| e.to_string())?;
        self.decoder.set_frame_size(cfg.frame_size);
        self.jitter_buffer.update_profile(cfg);
        self.transport.set_quality_profile(profile);

        let spc = cfg.frame_size.samples_per_channel();
        let frame_interleaved = cfg.frame_size.interleaved_len();
        self.decode_pcm_scratch.resize(frame_interleaved, 0.0);
        self.remote_pcm_scratch.resize(frame_interleaved, 0.0);
        self.master_pcm_scratch.resize(frame_interleaved, 0.0);
        self.master_booth_pcm_scratch.resize(frame_interleaved, 0.0);
        self.local_voice_mono_scratch.resize(spc, 0.0);
        self.partner_voice_mono_scratch.resize(spc, 0.0);
        self.partner_voice_stereo_scratch
            .resize(frame_interleaved, 0.0);
        let needed_resample = (frame_interleaved + 256) * 2;
        if self.drift_resample_scratch.len() < needed_resample {
            self.drift_resample_scratch.resize(needed_resample, 0.0);
        }
        self.drift_fifo.clear();
        self.drift_ctrl.reset();
        self.drift_resampler = StereoResampler::new(INTERNAL_SAMPLE_RATE, INTERNAL_SAMPLE_RATE);
        Ok(())
    }

    /// Complete SDP Offer/Answer signaling exchange for the Host side.
    pub fn negotiate_as_host(&mut self, sig: &mut SignalingClient) -> Result<String, String> {
        let never = AtomicBool::new(false);
        self.negotiate_as_host_cancellable(sig, &never)
    }

    /// Cancellable, keepalive-aware Host SDP Offer/Answer signaling exchange.
    pub fn negotiate_as_host_cancellable(
        &mut self,
        sig: &mut SignalingClient,
        cancel: &AtomicBool,
    ) -> Result<String, String> {
        let participant = wait_for_peer_joined(sig, cancel)?;
        let remote_peer_id = participant.peer_id.clone();
        self.session.participants.push(participant.clone());
        self.log
            .info("session", format!("Peer joined: {}", participant.dj_name));

        let offer = self.transport.create_local_sdp().to_sdp();
        sig.send(&SignalingMessage::SdpOffer {
            session_id: self.session.session_id.clone(),
            from_peer: self.session.local_peer_id.clone(),
            to_peer: remote_peer_id.clone(),
            sdp: offer,
            ice_restart: false,
        })
        .map_err(|e| e.to_string())?;

        let answer = wait_for_sdp_answer(sig, cancel)?;
        self.transport
            .set_remote_sdp(answer)
            .map_err(|e| e.to_string())?;
        Ok(remote_peer_id)
    }

    /// Complete SDP Offer/Answer signaling exchange for the Guest side.
    pub fn negotiate_as_guest(&mut self, sig: &mut SignalingClient) -> Result<String, String> {
        let never = AtomicBool::new(false);
        self.negotiate_as_guest_cancellable(sig, &never)
    }

    /// Cancellable, keepalive-aware Guest SDP Offer/Answer signaling exchange.
    pub fn negotiate_as_guest_cancellable(
        &mut self,
        sig: &mut SignalingClient,
        cancel: &AtomicBool,
    ) -> Result<String, String> {
        let (from_peer, offer) = wait_for_sdp_offer(sig, cancel)?;
        self.transport
            .set_remote_sdp(offer)
            .map_err(|e| e.to_string())?;
        let answer = self.transport.create_local_sdp().to_sdp();
        sig.send(&SignalingMessage::SdpAnswer {
            session_id: self.session.session_id.clone(),
            from_peer: self.session.local_peer_id.clone(),
            to_peer: from_peer.clone(),
            sdp: answer,
        })
        .map_err(|e| e.to_string())?;
        Ok(from_peer)
    }

    pub fn dj1_controls(&self) -> Arc<ChannelControls> {
        self.mixer.channel_controls(0).unwrap()
    }

    pub fn dj2_controls(&self) -> Arc<ChannelControls> {
        self.mixer.channel_controls(1).unwrap()
    }

    pub fn master_controls(&self) -> Arc<MasterControls> {
        self.mixer.master_controls()
    }

    /// Build a `RecordingConfig` snapshot without performing disk I/O (allows starting the
    /// recorder off the engine mutex).
    pub fn prepare_recording_config(
        &self,
        output_dir: PathBuf,
        format: RecordingFormat,
    ) -> Result<RecordingConfig, String> {
        if self.recorder.is_some() {
            return Err("recording already active".into());
        }
        let dj1_name = self
            .session
            .participants
            .iter()
            .find(|p| p.peer_id == self.session.local_peer_id)
            .map(|p| p.dj_name.clone())
            .unwrap_or_else(|| "Local DJ".into());
        let dj2_name = self
            .session
            .participants
            .iter()
            .find(|p| p.peer_id != self.session.local_peer_id)
            .map(|p| p.dj_name.clone())
            .unwrap_or_else(|| "Remote DJ".into());
        let net = self.transport.metrics();
        let jb = self.jitter_buffer.health();
        let est_offset = net
            .estimated_one_way_network_delay_ms
            .map(|ow| ow as f64 + jb.current_depth_ms as f64 + 26.5);

        Ok(RecordingConfig {
            output_dir,
            session_id: self.session.session_id.clone(),
            room_code: self.session.room_code.clone(),
            dj1_name,
            dj2_name,
            format,
            dj2_estimated_capture_offset_ms: est_offset,
            dj2_offset_confidence_ms: Some(net.jitter_ms as f64 + 5.0),
        })
    }

    /// Attach a previously started `MultitrackRecorder` to the live audio tick path.
    pub fn attach_recorder(&mut self, rec: MultitrackRecorder) -> Result<(), String> {
        if self.recorder.is_some() {
            return Err("recording already active".into());
        }
        self.log.info(
            "recording",
            format!("Started 3-track {:?} recording", rec.format()),
        );
        self.recorder_error_logged = false;
        self.recorder = Some(rec);
        Ok(())
    }

    /// Detach the active `MultitrackRecorder` so disk finalization can execute off-lock.
    pub fn take_recorder(&mut self) -> Option<MultitrackRecorder> {
        self.recorder_error_logged = false;
        self.recorder.take()
    }

    /// Explicitly start 3-track session recording (Track 1: DJ 1, Track 2: DJ 2, Track 3: Master).
    pub fn start_recording(
        &mut self,
        output_dir: PathBuf,
        format: RecordingFormat,
    ) -> Result<(), String> {
        let cfg = self.prepare_recording_config(output_dir, format)?;
        let rec = MultitrackRecorder::start(cfg).map_err(|e| e.to_string())?;
        self.attach_recorder(rec)
    }

    pub fn stop_recording(&mut self) -> Result<RecordingSummary, String> {
        let Some(rec) = self.recorder.take() else {
            return Err("no recording active".into());
        };
        let summary = rec.stop().map_err(|e| e.to_string())?;
        self.log.info(
            "recording",
            format!("Stopped recording: {} frames saved", summary.frames_recorded),
        );
        Ok(summary)
    }

    /// Decode a popped jitter-buffer action into `self.decode_pcm_scratch`, guaranteeing zero-fill
    /// on error or short decode so stale audio never leaks.
    fn decode_pop_into_scratch(&mut self, pop: JitterPop, spc: usize) -> bool {
        let decoded = match pop {
            JitterPop::Packet(p) => self
                .decoder
                .decode_f32(&p, &mut self.decode_pcm_scratch, false),
            JitterPop::RecoverWithFec(p) => self
                .decoder
                .decode_f32(&p, &mut self.decode_pcm_scratch, true),
            JitterPop::ConcealLoss => self.decoder.decode_plc(&mut self.decode_pcm_scratch),
            JitterPop::Buffering => {
                self.decode_pcm_scratch.fill(0.0);
                return false;
            }
        };

        match decoded {
            Ok(frames) => {
                let valid = frames.min(spc) * 2;
                if valid < self.decode_pcm_scratch.len() {
                    self.decode_pcm_scratch[valid..].fill(0.0);
                }
                true
            }
            Err(_) => {
                self.decode_pcm_scratch.fill(0.0);
                true
            }
        }
    }

    /// Execute one deterministic real-time audio/network/mix/record/sync tick without a booth mic.
    ///
    /// Returns `(remote_monitor_stereo, master_broadcast_stereo)`.
    pub fn process_tick(&mut self, local_dj_stereo: &[f32]) -> Result<(&[f32], &[f32]), String> {
        let out = self.process_tick_with_mic(local_dj_stereo, None)?;
        Ok((out.remote_music, out.master_broadcast))
    }

    /// Execute one deterministic real-time audio/network/mix/talkback/record/sync tick.
    ///
    /// - Keeps DJ stereo music (`PT=111`) 100% untouched by voice filtering or noise gates.
    /// - Processes optional `local_mic_stereo` through `VoiceConditioner` (smart XLR mono fold,
    ///   80 Hz HPF, 3-preset RMS gate, -1 dBFS ceiling), encodes mono 48 kHz Opus VoIP (`PT=112`),
    ///   and transmits with RTP Marker = `on_air`.
    /// - Decodes incoming partner talkback (`PT=112`) via `TalkbackJitterQueue` + `OpusVoiceDecoder`.
    /// - Routes `master_broadcast` (ducked music + authorized ON AIR voices, NEVER private intercom)
    ///   to `B2B Master` and Track 3 recording; keeps Tracks 1 & 2 pure DJ music stems.
    /// - Routes `master_booth` (ducked music excluding local & partner voice) + `partner_voice`
    ///   separately so the Booth Monitor has zero self-echo and never doubles partner voice.
    pub fn process_tick_with_mic(
        &mut self,
        local_dj_stereo: &[f32],
        local_mic_stereo: Option<&[f32]>,
    ) -> Result<TickAudioOutput<'_>, String> {
        let spc = self.encoder.frame_size().samples_per_channel();
        let expected_len = spc * 2;
        if local_dj_stereo.len() != expected_len {
            return Err(format!(
                "expected {} stereo floats, got {}",
                expected_len,
                local_dj_stereo.len()
            ));
        }

        let now_us = self.started_at.elapsed().as_micros() as u64;
        self.local_meter.process_stereo(local_dj_stereo);

        // Universal audio-analysis BPM fallback ONLY when acting as Sync Master without a fresh direct API/Link source (M2)
        if self.sync_engine.role() == SyncRole::Master {
            let current = self.sync_engine.projected_shared_timeline(now_us);
            let link_fresh = self
                .last_link_update_us
                .map(|ts| now_us.saturating_sub(ts) < LINK_SOURCE_STALE_US)
                .unwrap_or(false);
            let has_direct_source = current.provenance == SyncProvenance::DirectAppApi
                || (current.provenance == SyncProvenance::LocalLinkBridge && link_fresh);
            if !has_direct_source {
                self.bpm_detector.push_stereo(local_dj_stereo);
                let detected = self.bpm_detector.snapshot(now_us);
                if detected.provenance == SyncProvenance::AudioAnalysis {
                    self.sync_engine.update_local_timeline(detected);
                } else if current.provenance == SyncProvenance::LocalLinkBridge {
                    // Link went stale and no audio beat is detected: clear ghost BPM
                    self.sync_engine.clear_local_timeline();
                }
            }
        }

        // 0. Condition optional local Booth Mic (completely isolated from stereo DJ music!)
        let (local_speaking, local_mic_level_db) = match local_mic_stereo {
            Some(mic)
                if mic.len() >= expected_len && !self.talkback_controls.is_same_device_blocked() =>
            {
                self.voice_conditioner.process_stereo_to_mono(
                    &mic[..expected_len],
                    &mut self.local_voice_mono_scratch[..spc],
                    &self.talkback_controls,
                )
            }
            _ => {
                self.voice_conditioner.reset();
                self.local_voice_mono_scratch[..spc].fill(0.0);
                (false, METER_FLOOR_DBFS)
            }
        };
        self.talkback_controls
            .set_local_telemetry(local_speaking, local_mic_level_db);
        let local_on_air_flag = self.talkback_controls.is_on_air();

        // 1. Encode & send local DJ stereo music (PT=111) + active Booth Mic (PT=112) over SRTP
        if self.transport.state() == TransportState::Connected {
            let nbytes = self
                .encoder
                .encode_f32(local_dj_stereo, &mut self.opus_tx_scratch)
                .map_err(|e| e.to_string())?;
            let _ = self
                .transport
                .send_opus_frame(&self.opus_tx_scratch[..nbytes], spc as u32);

            if local_speaking {
                self.voice_tx_fifo
                    .extend(&self.local_voice_mono_scratch[..spc]);
                while self.voice_tx_fifo.len() >= VOICE_FRAME_SAMPLES_20MS {
                    for s in &mut self.voice_tx_encode_scratch {
                        *s = self.voice_tx_fifo.pop_front().unwrap_or(0.0);
                    }
                    if let Ok(vbytes) = self.voice_encoder.encode_f32(
                        &self.voice_tx_encode_scratch,
                        &mut self.voice_tx_opus_scratch,
                    ) {
                        let _ = self.transport.send_talkback_frame(
                            &self.voice_tx_opus_scratch[..vbytes],
                            VOICE_FRAME_SAMPLES_20MS as u32,
                            local_on_air_flag,
                        );
                    }
                }
            } else {
                self.voice_tx_fifo.clear();
            }
        } else {
            self.voice_tx_fifo.clear();
        }

        // 2. Poll network socket & handle incoming encrypted media/talkback/control/bitrate events
        self.transport.poll().map_err(|e| e.to_string())?;
        while let Some(ev) = self.transport.next_event() {
            match ev {
                TransportEvent::OpusMedia {
                    seq,
                    rtp_timestamp,
                    payload,
                    arrival_us,
                    ..
                } => {
                    self.jitter_buffer
                        .push(seq, rtp_timestamp, payload, arrival_us);
                }
                TransportEvent::TalkbackMedia {
                    seq,
                    on_air,
                    payload,
                    ..
                } => {
                    self.voice_jitter_queue.push(seq, on_air, payload);
                }
                TransportEvent::ControlMessage(bytes) => {
                    if let Ok(sync_msg) = SyncMessage::from_json_bytes(&bytes) {
                        if let Some(reply) = self.sync_engine.handle_incoming(sync_msg, now_us) {
                            let _ = self.transport.send_control_message(&reply.to_json_bytes());
                        }
                    }
                }
                TransportEvent::BitrateRecommendation(new_bps) => {
                    let _ = self.encoder.set_bitrate(new_bps);
                    self.log.info(
                        "network",
                        format!("Adaptive bitrate adjusted to {} kbps", new_bps / 1000),
                    );
                }
                TransportEvent::StateChanged(st) => {
                    self.log
                        .info("network", format!("Transport state -> {:?}", st));
                }
            }
        }

        // 3. Pop & decode remote DJ stereo frame with PI clock-drift ASRC
        let dt_sec = (spc as f64) / (INTERNAL_SAMPLE_RATE as f64);
        if self.drift_fifo.len() >= expected_len {
            // Clock-drift slowdown accumulated a full frame: serve directly without popping JB
            for s in &mut self.remote_pcm_scratch {
                *s = self.drift_fifo.pop_front().unwrap_or(0.0);
            }
            let health = self.jitter_buffer.health();
            let ppm = self.drift_ctrl.update(
                health.current_depth_ms as f64,
                health.target_depth_ms as f64,
                dt_sec,
            );
            self.jitter_buffer.set_drift_compensation_ppm(ppm as f32);
        } else {
            let pop = self.jitter_buffer.pop_next();
            if !self.decode_pop_into_scratch(pop, spc) {
                // Buffering: output clean silence and reset drift ASRC
                self.remote_pcm_scratch.fill(0.0);
                self.drift_ctrl.reset();
                self.drift_fifo.clear();
                self.drift_resampler =
                    StereoResampler::new(INTERNAL_SAMPLE_RATE, INTERNAL_SAMPLE_RATE);
                self.jitter_buffer.set_drift_compensation_ppm(0.0);
            } else {
                let health = self.jitter_buffer.health();
                let ppm = self.drift_ctrl.update(
                    health.current_depth_ms as f64,
                    health.target_depth_ms as f64,
                    dt_sec,
                );
                self.jitter_buffer.set_drift_compensation_ppm(ppm as f32);

                if ppm.abs() > DRIFT_ENGAGE_DEADBAND_PPM || !self.drift_fifo.is_empty() {
                    self.drift_resampler.set_drift_ppm(ppm);
                    let out_frames = self.drift_resampler.process(
                        &self.decode_pcm_scratch,
                        &mut self.drift_resample_scratch,
                    );
                    self.drift_fifo
                        .extend(&self.drift_resample_scratch[..out_frames * 2]);

                    // If speedup left us short of a full frame and JB has more queued, drain 1 extra
                    if self.drift_fifo.len() < expected_len
                        && self.jitter_buffer.health().current_depth_ms
                            >= self.encoder.frame_size().duration_ms() * 0.5
                    {
                        let extra_pop = self.jitter_buffer.pop_next();
                        if self.decode_pop_into_scratch(extra_pop, spc) {
                            let extra_frames = self.drift_resampler.process(
                                &self.decode_pcm_scratch,
                                &mut self.drift_resample_scratch,
                            );
                            self.drift_fifo
                                .extend(&self.drift_resample_scratch[..extra_frames * 2]);
                        }
                    }

                    // Cap drift FIFO to avoid unbounded latency accumulation
                    let max_fifo = expected_len * 3;
                    if self.drift_fifo.len() > max_fifo {
                        let drop_samples = (self.drift_fifo.len() - expected_len * 2) & !1;
                        self.drift_fifo.drain(..drop_samples);
                    }

                    for s in &mut self.remote_pcm_scratch {
                        *s = self.drift_fifo.pop_front().unwrap_or(0.0);
                    }
                } else {
                    self.remote_pcm_scratch
                        .copy_from_slice(&self.decode_pcm_scratch);
                }
            }
        }
        self.remote_meter.process_stereo(&self.remote_pcm_scratch);

        // 3b. Pop & decode remote partner talkback voice (PT=112 -> dual-mono booth voice)
        while self.voice_rx_fifo.len() < spc {
            match self.voice_jitter_queue.pop_next() {
                VoicePop::Packet { payload, on_air } => {
                    self.voice_rx_cur_on_air = on_air;
                    match self
                        .voice_decoder
                        .decode_f32(&payload, &mut self.voice_rx_decode_scratch, false)
                    {
                        Ok(n) => {
                            let valid = n.min(self.voice_rx_decode_scratch.len());
                            self.voice_rx_fifo
                                .extend(&self.voice_rx_decode_scratch[..valid]);
                        }
                        Err(_) => break,
                    }
                }
                VoicePop::RecoverWithFec { payload, on_air } => {
                    self.voice_rx_cur_on_air = on_air;
                    match self
                        .voice_decoder
                        .decode_f32(&payload, &mut self.voice_rx_decode_scratch, true)
                    {
                        Ok(n) => {
                            let valid = n.min(self.voice_rx_decode_scratch.len());
                            self.voice_rx_fifo
                                .extend(&self.voice_rx_decode_scratch[..valid]);
                        }
                        Err(_) => break,
                    }
                }
                VoicePop::ConcealLoss { on_air } => {
                    self.voice_rx_cur_on_air = on_air;
                    match self
                        .voice_decoder
                        .decode_plc(&mut self.voice_rx_decode_scratch)
                    {
                        Ok(n) => {
                            let valid = n.min(self.voice_rx_decode_scratch.len());
                            self.voice_rx_fifo
                                .extend(&self.voice_rx_decode_scratch[..valid]);
                        }
                        Err(_) => break,
                    }
                }
                VoicePop::Idle => {
                    if self.voice_rx_fifo.is_empty() {
                        self.voice_rx_cur_on_air = false;
                    }
                    break;
                }
            }
        }
        let mut partner_sq = 0.0f32;
        for f in 0..spc {
            let raw = self.voice_rx_fifo.pop_front().unwrap_or(0.0);
            let s = if raw.is_finite() {
                raw.clamp(-1.5, 1.5)
            } else {
                0.0
            };
            self.partner_voice_mono_scratch[f] = s;
            self.partner_voice_stereo_scratch[f * 2] = s;
            self.partner_voice_stereo_scratch[f * 2 + 1] = s;
            partner_sq += s * s;
        }
        let partner_rms = (partner_sq / (spc.max(1) as f32)).sqrt();
        let partner_speaking = partner_rms > 1e-5;
        let partner_on_air = partner_speaking && self.voice_rx_cur_on_air;
        self.talkback_controls.set_partner_telemetry(
            partner_speaking,
            partner_on_air,
            linear_to_dbfs(partner_rms),
        );

        // 4. Master Mixer (local DJ 1 + remote DJ 2 -> pure 32-bit float music bus;
        // defer master_meter update until after On-Air ducking & voice injection so Master VU
        // and OBS livestream status reflect On-Air speech accurately in a single pass!)
        self.mixer.process_block_pre_broadcast(
            &[local_dj_stereo, &self.remote_pcm_scratch],
            None,
            &mut self.master_pcm_scratch,
        );

        // 4b. Broadcast Auto-Ducking (-6 dB) + click-free authorized ON AIR voice injection
        // Private Booth Intercom (`on_air=false`) is NEVER mixed into `master_pcm_scratch`!
        let local_to_broadcast = local_on_air_flag && local_speaking;
        let partner_to_broadcast =
            partner_on_air && self.talkback_controls.is_allow_partner_on_air();
        let duck_active = (local_to_broadcast || partner_to_broadcast)
            && self.talkback_controls.is_ducking_enabled();
        let gr_db = self
            .music_ducker
            .process_stereo_in_place(&mut self.master_pcm_scratch, duck_active);
        self.talkback_controls.set_ducking_gain_reduction_db(gr_db);

        // Snapshot ducked music BEFORE voice injection for `master_booth` (zero self-echo & zero double-voice!)
        self.master_booth_pcm_scratch
            .copy_from_slice(&self.master_pcm_scratch);

        // Smooth 5 ms on-air injection ramp + soft-knee safety limiter prevents clicks & hard-clipping
        let target_local_air = if local_to_broadcast { 1.0f32 } else { 0.0f32 };
        let target_partner_air = if partner_to_broadcast { 1.0f32 } else { 0.0f32 };
        if target_local_air > 0.0
            || self.local_on_air_gain > 1e-5
            || target_partner_air > 0.0
            || self.partner_on_air_gain > 1e-5
        {
            let smooth = 1.0 - (-1.0 / (0.005 * INTERNAL_SAMPLE_RATE as f32)).exp();
            for f in 0..spc {
                self.local_on_air_gain += smooth * (target_local_air - self.local_on_air_gain);
                self.partner_on_air_gain +=
                    smooth * (target_partner_air - self.partner_on_air_gain);
                let v = self.local_voice_mono_scratch[f] * self.local_on_air_gain
                    + self.partner_voice_mono_scratch[f] * self.partner_on_air_gain;
                let i = f * 2;
                self.master_pcm_scratch[i] =
                    soft_limit_broadcast_sample(self.master_pcm_scratch[i] + v);
                self.master_pcm_scratch[i + 1] =
                    soft_limit_broadcast_sample(self.master_pcm_scratch[i + 1] + v);
            }
        }
        self.mixer.finalize_master_meter(&self.master_pcm_scratch);

        // 5. Feed `B2B Master` virtual audio device (wait-free shared-memory ring)
        if let Some(ref mut vdev) = self.virtual_master {
            let _ = vdev.write_frames(&self.master_pcm_scratch);
        }

        // 6. Feed 3-track Multitrack Recorder (Tracks 1 & 2 = pure music stems; Track 3 = Broadcast Master)
        if let Some(ref mut rec) = self.recorder {
            if rec.has_error() {
                if !self.recorder_error_logged {
                    self.recorder_error_logged = true;
                    if let Some(err) = rec.last_error() {
                        self.log
                            .error("recording", format!("Recording worker I/O error: {}", err));
                    }
                }
            } else {
                rec.push_block(
                    local_dj_stereo,
                    &self.remote_pcm_scratch,
                    &self.master_pcm_scratch,
                );
            }
        }

        Ok(TickAudioOutput {
            remote_music: &self.remote_pcm_scratch,
            master_broadcast: &self.master_pcm_scratch,
            master_booth: &self.master_booth_pcm_scratch,
            partner_voice: &self.partner_voice_stereo_scratch,
        })
    }

    /// Transmit a DTLS-encrypted sync clock ping, idempotent handoff retransmit, and (if Master) timeline update.
    pub fn send_sync_pulse(&mut self) {
        if self.transport.state() != TransportState::Connected {
            return;
        }
        let now_us = self.started_at.elapsed().as_micros() as u64;
        if let Some(handoff) = self.sync_engine.take_pending_handoff_retransmit() {
            let _ = self.transport.send_control_message(&handoff.to_json_bytes());
        }
        if let Some(ping) = self.sync_engine.create_clock_ping(now_us) {
            let _ = self.transport.send_control_message(&ping.to_json_bytes());
        }
        if self.sync_engine.role() == SyncRole::Master {
            if let Some(tl) = self.sync_engine.create_timeline_update() {
                self.last_fast_sync_tx_us = now_us;
                let _ = self.transport.send_control_message(&tl.to_json_bytes());
            }
        }
    }

    /// Ingest a live timeline snapshot captured by the off-audio Ableton Link worker thread.
    ///
    /// When acting as Tempo Lead (`Master`), immediately publishes significant tempo ramps
    /// (rate-limited to ~5 Hz / 200 ms) so remote booths follow pitch-fader rides smoothly.
    pub fn ingest_local_link_timeline(&mut self, mut snapshot: SyncTimelineSnapshot) {
        let now_us = self.started_at.elapsed().as_micros() as u64;
        snapshot.source_timestamp_us = now_us;
        self.last_link_update_us = Some(now_us);
        self.sync_engine.update_local_timeline(snapshot);

        if self.sync_engine.role() == SyncRole::Master
            && self.transport.state() == TransportState::Connected
            && self.sync_engine.has_significant_master_tempo_change()
            && now_us.saturating_sub(self.last_fast_sync_tx_us) >= 200_000
        {
            if let Some(tl) = self.sync_engine.create_timeline_update() {
                self.last_fast_sync_tx_us = now_us;
                let _ = self.transport.send_control_message(&tl.to_json_bytes());
            }
        }
    }

    /// Evaluate the local Ableton Link BPM on the Follower side using the runtime's monotonic clock.
    pub fn evaluate_local_link_for_follower(&mut self, local_bpm: f64) -> LocalLinkDirective {
        let now_us = self.started_at.elapsed().as_micros() as u64;
        self.sync_engine
            .evaluate_local_link_observation(local_bpm, now_us)
    }

    /// Reset Follower local Link echo/override memory when local Link peers disconnect or first join (H1).
    pub fn reset_local_link_echo_state(&mut self) {
        self.sync_engine.reset_local_link_echo_state();
    }

    /// Record that the off-audio Link worker committed a remote BPM/phase update to local Ableton Link.
    pub fn mark_local_link_committed(&mut self, committed_bpm: f64, phase_nudged: bool) {
        let now_us = self.started_at.elapsed().as_micros() as u64;
        self.sync_engine
            .mark_link_committed(committed_bpm, phase_nudged, now_us);
    }

    /// Resume following partner after a manual local pitch-fader override pause.
    pub fn relock_sync_to_partner(&mut self) {
        self.sync_engine.relock_to_partner();
    }

    /// Execute a 1-click WAN Tempo Lead handoff (`take_lead = true` -> Master; `false` -> Follower).
    pub fn handoff_tempo_lead(&mut self, take_lead: bool) -> SyncRole {
        let msg = if take_lead {
            self.last_fast_sync_tx_us = 0;
            self.last_link_update_us = None;
            self.sync_engine.take_tempo_lead()
        } else {
            self.sync_engine.pass_tempo_lead()
        };
        if self.transport.state() == TransportState::Connected {
            let _ = self.transport.send_control_message(&msg.to_json_bytes());
        }
        let new_role = self.sync_engine.role();
        self.log.info(
            "sync",
            format!(
                "Tempo Lead handoff -> local role is now {}",
                new_role.as_str()
            ),
        );
        new_role
    }

    pub fn projected_sync_timeline(&self) -> SyncTimelineSnapshot {
        let now_us = self.started_at.elapsed().as_micros() as u64;
        self.sync_engine.projected_shared_timeline(now_us)
    }

    pub fn network_metrics(&self) -> NetworkMetrics {
        self.transport.metrics()
    }

    pub fn buffer_health(&self) -> AudioBufferHealth {
        self.jitter_buffer.health()
    }

    pub fn mixer_meters(&self) -> MixerMeterSnapshot {
        self.mixer.meter_snapshot()
    }

    pub fn local_meter_snapshot(&self) -> StereoMeterSnapshot {
        self.local_meter.snapshot()
    }

    pub fn remote_meter_snapshot(&self) -> StereoMeterSnapshot {
        self.remote_meter.snapshot()
    }

    pub fn virtual_audio_stats(&self) -> Option<VirtualAudioStats> {
        self.virtual_master.as_ref().map(|v| v.stats())
    }

    pub fn livestream_status(&self) -> LivestreamStatus {
        let master = self.mixer.meter_snapshot().master;
        let rec_active = self.recorder.as_ref().map(|r| r.is_active()).unwrap_or(false);
        evaluate_livestream_status(&master, self.virtual_audio_stats(), rec_active)
    }

    /// Zero-syscall livestream status using background-probed driver and OBS flags.
    pub fn livestream_status_with_probes(
        &self,
        b2b_master_installed: bool,
        obs_detected: bool,
    ) -> LivestreamStatus {
        let master = self.mixer.meter_snapshot().master;
        let rec_active = self.recorder.as_ref().map(|r| r.is_active()).unwrap_or(false);
        evaluate_livestream_status_with_probes(
            &master,
            self.virtual_audio_stats(),
            rec_active,
            b2b_master_installed,
            obs_detected,
        )
    }

    pub fn frame_size(&self) -> OpusFrameSize {
        self.encoder.frame_size()
    }
}
