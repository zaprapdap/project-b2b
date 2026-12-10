// SPDX-License-Identifier: GPL-3.0-or-later
//! Unified B2B Connect Engine Orchestrator shared by `b2b-node` CLI and `apps/desktop` (Tauri 2).
//!
//! Keeps all real-time audio processing, mixing, Opus coding, DTLS-SRTP transport,
//! virtual audio feeding, recording, and optional sync strictly decoupled from the UI thread.

use b2b_audio_codec::{OpusMusicDecoder, OpusMusicEncoder};
use b2b_audio_engine::{AdaptiveJitterBuffer, JitterPop, StereoMeter};
use b2b_audio_mixer::{ChannelControls, MasterControls, MasterMixer, MixerMeterSnapshot};
use b2b_audio_playback::MonitorControls;
use b2b_audio_protocol::{
    AudioBufferHealth, AudioQualityProfile, OpusFrameSize, StereoMeterSnapshot,
};
use b2b_network_engine::{
    NetworkMetrics, PeerTransport, SessionDescription, TransportEvent, TransportState,
};
use b2b_recording_engine::{
    MultitrackRecorder, RecordingConfig, RecordingFormat, RecordingSummary,
};
use b2b_session_manager::{ActiveSession, SignalingClient};
use b2b_session_protocol::SignalingMessage;
use b2b_sync_engine::SyncEngine;
use b2b_sync_protocol::{SyncMessage, SyncRole, SyncTimelineSnapshot};
use b2b_telemetry::DiagnosticLog;
use b2b_virtual_audio::{
    evaluate_livestream_status, LivestreamStatus, VirtualAudioStats, VirtualMasterProducer,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

/// Live B2B Peer Runtime coordinating Opus audio, DTLS-SRTP transport, Master Mixer,
/// B2B Master virtual audio output, explicit multitrack recording, and optional sync.
pub struct B2BPeerRuntime {
    pub session: ActiveSession,
    pub transport: PeerTransport,
    pub encoder: OpusMusicEncoder,
    pub decoder: OpusMusicDecoder,
    pub jitter_buffer: AdaptiveJitterBuffer,
    pub mixer: MasterMixer,
    pub monitor_controls: Arc<MonitorControls>,
    pub local_meter: StereoMeter,
    pub remote_meter: StereoMeter,
    pub virtual_master: Option<VirtualMasterProducer>,
    pub recorder: Option<MultitrackRecorder>,
    pub sync_engine: SyncEngine,
    pub log: DiagnosticLog,
    started_at: Instant,
    opus_tx_scratch: Vec<u8>,
    remote_pcm_scratch: Vec<f32>,
    master_pcm_scratch: Vec<f32>,
}

impl B2BPeerRuntime {
    /// Host a new account-free B2B session via `signaling_url`, wait for guest join,
    /// exchange SDP Offer/Answer, and establish encrypted ICE + DTLS-SRTP media transport.
    pub fn host_and_connect(
        signaling_url: &str,
        dj_name: &str,
        profile: AudioQualityProfile,
        virtual_shm_path: Option<&Path>,
    ) -> Result<(Self, SignalingClient), String> {
        let log = DiagnosticLog::new(256);
        let mut sig = SignalingClient::connect(signaling_url).map_err(|e| e.to_string())?;
        let session = sig.create_session(dj_name).map_err(|e| e.to_string())?;
        log.info(
            "session",
            format!("Created room {} (invite: {})", session.room_code, session.invite_url),
        );

        let transport = PeerTransport::new("127.0.0.1:0".parse().unwrap(), true, profile)
            .map_err(|e| e.to_string())?;

        let virtual_master = match virtual_shm_path {
            Some(p) => Some(VirtualMasterProducer::open_at(p).map_err(|e| e.to_string())?),
            None => VirtualMasterProducer::open_default().ok(),
        };

        let rt = Self::from_parts(session, transport, profile, virtual_master, SyncRole::Master, log)?;
        Ok((rt, sig))
    }

    /// Join an existing B2B session by room code or invitation link.
    pub fn join_and_prepare(
        signaling_url: &str,
        room_or_invite: &str,
        dj_name: &str,
        profile: AudioQualityProfile,
    ) -> Result<(Self, SignalingClient), String> {
        let log = DiagnosticLog::new(256);
        let mut sig = SignalingClient::connect(signaling_url).map_err(|e| e.to_string())?;
        let session = sig
            .join_session(room_or_invite, dj_name)
            .map_err(|e| e.to_string())?;
        log.info("session", format!("Joined room {}", session.room_code));

        let transport = PeerTransport::new("127.0.0.1:0".parse().unwrap(), false, profile)
            .map_err(|e| e.to_string())?;

        let rt = Self::from_parts(session, transport, profile, None, SyncRole::Follower, log)?;
        Ok((rt, sig))
    }

    fn from_parts(
        session: ActiveSession,
        transport: PeerTransport,
        profile: AudioQualityProfile,
        virtual_master: Option<VirtualMasterProducer>,
        sync_role: SyncRole,
        log: DiagnosticLog,
    ) -> Result<Self, String> {
        let encoder = OpusMusicEncoder::new(profile).map_err(|e| e.to_string())?;
        let decoder = OpusMusicDecoder::new(profile.config().frame_size).map_err(|e| e.to_string())?;
        let jitter_buffer = AdaptiveJitterBuffer::new(profile.config());
        let mixer = MasterMixer::new_two_dj();
        let monitor_controls = MonitorControls::new();
        let frame_interleaved = profile.config().frame_size.interleaved_len();

        Ok(Self {
            session,
            transport,
            encoder,
            decoder,
            jitter_buffer,
            mixer,
            monitor_controls,
            local_meter: StereoMeter::new(),
            remote_meter: StereoMeter::new(),
            virtual_master,
            recorder: None,
            sync_engine: SyncEngine::new(sync_role),
            log,
            started_at: Instant::now(),
            opus_tx_scratch: vec![0u8; 4000],
            remote_pcm_scratch: vec![0.0f32; frame_interleaved],
            master_pcm_scratch: vec![0.0f32; frame_interleaved],
        })
    }

    /// Complete SDP Offer/Answer signaling exchange for the Host side.
    pub fn negotiate_as_host(&mut self, sig: &mut SignalingClient) -> Result<String, String> {
        // Wait for PeerJoined
        let remote_peer_id = loop {
            match sig.recv().map_err(|e| e.to_string())? {
                SignalingMessage::PeerJoined { participant } => {
                    self.session.participants.push(participant.clone());
                    self.log
                        .info("session", format!("Peer joined: {}", participant.dj_name));
                    break participant.peer_id;
                }
                SignalingMessage::Ping { ts_ms } => {
                    let _ = sig.send(&SignalingMessage::Pong { ts_ms });
                }
                _ => {}
            }
        };

        let offer = self.transport.create_local_sdp().to_sdp();
        sig.send(&SignalingMessage::SdpOffer {
            session_id: self.session.session_id.clone(),
            from_peer: self.session.local_peer_id.clone(),
            to_peer: remote_peer_id.clone(),
            sdp: offer,
            ice_restart: false,
        })
        .map_err(|e| e.to_string())?;

        let answer = loop {
            match sig.recv().map_err(|e| e.to_string())? {
                SignalingMessage::SdpAnswer { sdp, .. } => {
                    break SessionDescription::parse(&sdp)?;
                }
                SignalingMessage::Ping { ts_ms } => {
                    let _ = sig.send(&SignalingMessage::Pong { ts_ms });
                }
                _ => {}
            }
        };
        self.transport
            .set_remote_sdp(answer)
            .map_err(|e| e.to_string())?;
        Ok(remote_peer_id)
    }

    /// Complete SDP Offer/Answer signaling exchange for the Guest side.
    pub fn negotiate_as_guest(&mut self, sig: &mut SignalingClient) -> Result<String, String> {
        let (from_peer, offer) = loop {
            match sig.recv().map_err(|e| e.to_string())? {
                SignalingMessage::SdpOffer {
                    from_peer, sdp, ..
                } => {
                    break (from_peer, SessionDescription::parse(&sdp)?);
                }
                SignalingMessage::Ping { ts_ms } => {
                    let _ = sig.send(&SignalingMessage::Pong { ts_ms });
                }
                _ => {}
            }
        };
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

    /// Explicitly start 3-track session recording (Track 1: DJ 1, Track 2: DJ 2, Track 3: Master).
    pub fn start_recording(
        &mut self,
        output_dir: PathBuf,
        format: RecordingFormat,
    ) -> Result<(), String> {
        if self.recorder.is_some() {
            return Err("recording already active".into());
        }
        let dj1_name = self
            .session
            .participants
            .iter()
            .find(|p| p.is_host)
            .map(|p| p.dj_name.clone())
            .unwrap_or_else(|| "DJ 1".into());
        let dj2_name = self
            .session
            .participants
            .iter()
            .find(|p| !p.is_host)
            .map(|p| p.dj_name.clone())
            .unwrap_or_else(|| "DJ 2".into());
        let net = self.transport.metrics();
        let jb = self.jitter_buffer.health();
        let est_offset = net
            .estimated_one_way_network_delay_ms
            .map(|ow| ow as f64 + jb.current_depth_ms as f64 + 26.5);

        let cfg = RecordingConfig {
            output_dir,
            session_id: self.session.session_id.clone(),
            room_code: self.session.room_code.clone(),
            dj1_name,
            dj2_name,
            format,
            dj2_estimated_capture_offset_ms: est_offset,
            dj2_offset_confidence_ms: Some(net.jitter_ms as f64 + 5.0),
        };
        let rec = MultitrackRecorder::start(cfg).map_err(|e| e.to_string())?;
        self.log
            .info("recording", format!("Started 3-track {:?} recording", format));
        self.recorder = Some(rec);
        Ok(())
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

    /// Execute one deterministic 20 ms real-time audio/network/mix/record/sync tick.
    ///
    /// - Encodes `local_dj_stereo` (48 kHz interleaved f32, 960 stereo frames = 1920 floats)
    ///   with real `libopus` and sends over encrypted SRTP to remote peer.
    /// - Polls incoming SRTP Opus packets + DTLS encrypted Sync messages.
    /// - Decodes remote DJ audio via Adaptive Jitter Buffer + Opus FEC/PLC.
    /// - On Master Host: mixes local DJ 1 directly + remote DJ 2 (zero boomerang!) into
    ///   32-bit float Master Bus, feeds `B2B Master` shared-memory ring, and records all 3 tracks!
    /// - Returns `(remote_monitor_stereo, master_output_stereo)`.
    pub fn process_tick(&mut self, local_dj_stereo: &[f32]) -> Result<(&[f32], &[f32]), String> {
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

        // 1. Encode & send local DJ audio over encrypted SRTP if connected
        if self.transport.state() == TransportState::Connected {
            let nbytes = self
                .encoder
                .encode_f32(local_dj_stereo, &mut self.opus_tx_scratch)
                .map_err(|e| e.to_string())?;
            let _ = self
                .transport
                .send_opus_frame(&self.opus_tx_scratch[..nbytes], spc as u32);
        }

        // 2. Poll network socket & handle incoming encrypted media/control/bitrate events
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

        // 3. Pop & decode remote DJ stereo frame (Normal / In-Band FEC / Opus PLC / Buffering)
        match self.jitter_buffer.pop_next() {
            JitterPop::Packet(p) => {
                let _ = self
                    .decoder
                    .decode_f32(&p, &mut self.remote_pcm_scratch, false);
            }
            JitterPop::RecoverWithFec(p) => {
                let _ = self
                    .decoder
                    .decode_f32(&p, &mut self.remote_pcm_scratch, true);
            }
            JitterPop::ConcealLoss => {
                let _ = self.decoder.decode_plc(&mut self.remote_pcm_scratch);
            }
            JitterPop::Buffering => {
                self.remote_pcm_scratch.fill(0.0);
            }
        }
        self.remote_meter.process_stereo(&self.remote_pcm_scratch);

        // 4. Master Mixer (local DJ 1 + remote DJ 2 -> 32-bit float Master Bus)
        self.mixer.process_block(
            &[local_dj_stereo, &self.remote_pcm_scratch],
            &mut self.master_pcm_scratch,
        );

        // 5. Feed `B2B Master` virtual audio device (wait-free shared-memory ring)
        if let Some(ref mut vdev) = self.virtual_master {
            let _ = vdev.write_frames(&self.master_pcm_scratch);
        }

        // 6. Feed 3-track Multitrack Recorder if user explicitly enabled recording
        if let Some(ref mut rec) = self.recorder {
            rec.push_block(
                local_dj_stereo,
                &self.remote_pcm_scratch,
                &self.master_pcm_scratch,
            );
        }

        Ok((&self.remote_pcm_scratch, &self.master_pcm_scratch))
    }

    /// Transmit a DTLS-encrypted sync clock ping and (if Master) musical timeline update.
    pub fn send_sync_pulse(&mut self) {
        if self.transport.state() != TransportState::Connected {
            return;
        }
        let now_us = self.started_at.elapsed().as_micros() as u64;
        if let Some(ping) = self.sync_engine.create_clock_ping(now_us) {
            let _ = self.transport.send_control_message(&ping.to_json_bytes());
        }
        if self.sync_engine.role() == SyncRole::Master {
            if let Some(tl) = self.sync_engine.create_timeline_update() {
                let _ = self.transport.send_control_message(&tl.to_json_bytes());
            }
        }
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
        evaluate_livestream_status(&master, self.virtual_audio_stats(), self.recorder.is_some())
    }

    pub fn frame_size(&self) -> OpusFrameSize {
        self.encoder.frame_size()
    }
}
