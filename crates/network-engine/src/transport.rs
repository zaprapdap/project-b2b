// SPDX-License-Identifier: GPL-3.0-or-later
//! Real WebRTC-compatible encrypted peer media & control transport over UDP/TURN.
//!
//! Performs RFC 7983 demultiplexing on a single UDP socket:
//! - `0..=3`: STUN / ICE connectivity checks & TURN Data Indications
//! - `20..=63`: DTLS 1.2 handshake & encrypted control/sync sideband datagrams
//! - `128..=191`: RFC 3711 SRTP (Opus audio) & SRTCP (Sender/Receiver telemetry reports)

use crate::crypto::{random_bytes, random_hex, DtlsRole, DtlsSession, DtlsStepStatus};
use crate::rtp_rtcp::{
    compute_rtcp_rtt_ms, current_ntp_timestamp, is_rtcp_packet, ntp_compact_32, RtcpReportBlock,
    RtcpSenderReport, RtpPacket,
};
use crate::sdp::{DtlsSetup, SessionDescription};
use crate::srtp::SrtpContext;
use crate::stun_ice::{
    build_ice_binding_request, build_ice_binding_response, CandidateType, IceCandidate,
    StunMessage, STUN_BINDING_REQUEST, STUN_BINDING_RESPONSE,
};
use crate::turn::TurnAllocation;
use b2b_audio_protocol::AudioQualityProfile;
use std::collections::VecDeque;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionType {
    Disconnected,
    DirectHost,
    DirectServerReflexive,
    TurnRelay,
}

impl ConnectionType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disconnected => "disconnected",
            Self::DirectHost => "direct_host",
            Self::DirectServerReflexive => "direct_srflx",
            Self::TurnRelay => "turn_relay",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportState {
    New,
    CheckingIce,
    DtlsHandshaking,
    Connected,
    Reconnecting,
    Failed,
}

/// Real-time network health metrics surfaced to UI and adaptive bitrate logic (Section 9.2).
///
/// Explicitly separates network RTT and estimated one-way propagation delay (`RTT / 2`)
/// from total audible end-to-end audio latency.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NetworkMetrics {
    pub state: TransportState,
    pub connection_type: ConnectionType,
    pub rtt_ms: Option<f32>,
    /// Symmetric network propagation estimate (`RTT / 2`). Clearly distinct from total audible latency.
    pub estimated_one_way_network_delay_ms: Option<f32>,
    pub jitter_ms: f32,
    pub packet_loss_pct: f32,
    pub current_bitrate_bps: u32,
    pub packets_sent: u64,
    pub packets_received: u64,
    pub packets_lost_cumulative: u64,
    pub bytes_sent: u64,
    pub bytes_received: u64,
    pub ice_restarts: u32,
    pub warning_poor_network: bool,
}

impl Default for NetworkMetrics {
    fn default() -> Self {
        Self {
            state: TransportState::New,
            connection_type: ConnectionType::Disconnected,
            rtt_ms: None,
            estimated_one_way_network_delay_ms: None,
            jitter_ms: 0.0,
            packet_loss_pct: 0.0,
            current_bitrate_bps: 160_000,
            packets_sent: 0,
            packets_received: 0,
            packets_lost_cumulative: 0,
            bytes_sent: 0,
            bytes_received: 0,
            ice_restarts: 0,
            warning_poor_network: false,
        }
    }
}

/// Deterministic link impairment profile used ONLY in automated network stress tests.
#[derive(Debug, Clone, Copy, Default)]
pub struct NetworkImpairment {
    pub drop_every_n: u64,
    pub blackhole: bool,
    pub delay_ms: u64,
}

#[derive(Debug, Clone)]
pub enum TransportEvent {
    StateChanged(TransportState),
    OpusMedia {
        seq: u16,
        rtp_timestamp: u32,
        ssrc: u32,
        payload: Vec<u8>,
        arrival_us: u64,
    },
    ControlMessage(Vec<u8>),
    BitrateRecommendation(u32),
}

#[derive(Debug, Clone)]
pub struct TransportError(pub String);

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "network transport error: {}", self.0)
    }
}

impl std::error::Error for TransportError {}

/// Adaptive bitrate controller driven by real RTCP Receiver Report loss and RTT.
/// Prioritizes uninterrupted audio over unnecessarily high bitrate (Section 5.2).
#[derive(Debug, Clone)]
pub struct AdaptiveBitrateController {
    min_bps: u32,
    max_bps: u32,
    current_bps: u32,
    stable_intervals: u32,
}

impl AdaptiveBitrateController {
    pub fn new(profile: AudioQualityProfile) -> Self {
        let cfg = profile.config();
        Self {
            min_bps: cfg.min_bitrate_bps,
            max_bps: cfg.max_bitrate_bps,
            current_bps: cfg.target_bitrate_bps,
            stable_intervals: 0,
        }
    }

    pub fn current_bps(&self) -> u32 {
        self.current_bps
    }

    pub fn update(&mut self, loss_pct: f32, rtt_ms: Option<f32>) -> Option<u32> {
        let prev = self.current_bps;
        if loss_pct >= 5.0 || rtt_ms.unwrap_or(0.0) > 250.0 {
            self.stable_intervals = 0;
            // Rapid step-down (~20%) to protect uninterrupted playback
            let stepped = ((self.current_bps as f32) * 0.80) as u32;
            self.current_bps = stepped.clamp(self.min_bps, self.max_bps);
        } else if loss_pct >= 2.0 {
            self.stable_intervals = 0;
            let stepped = ((self.current_bps as f32) * 0.90) as u32;
            self.current_bps = stepped.clamp(self.min_bps, self.max_bps);
        } else if loss_pct < 0.5 && rtt_ms.unwrap_or(0.0) < 120.0 {
            self.stable_intervals += 1;
            if self.stable_intervals >= 3 {
                self.stable_intervals = 0;
                // Gentle step-up (+12 kbps)
                self.current_bps = (self.current_bps + 12_000).clamp(self.min_bps, self.max_bps);
            }
        }
        if self.current_bps != prev {
            Some(self.current_bps)
        } else {
            None
        }
    }
}

/// Real encrypted UDP/TURN WebRTC peer connection supporting ICE, DTLS 1.2 + `use_srtp`,
/// SRTP Opus media, SRTCP telemetry, DTLS control/sync datagrams, and ICE restart.
pub struct PeerTransport {
    socket: UdpSocket,
    local_addr: SocketAddr,
    local_ufrag: String,
    local_pwd: String,
    local_ssrc: u32,
    tie_breaker: u64,
    is_offerer: bool,
    profile: AudioQualityProfile,

    dtls: DtlsSession,
    srtp_tx: Option<SrtpContext>,
    srtp_rx: Option<SrtpContext>,

    remote_sdp: Option<SessionDescription>,
    remote_candidates: Vec<IceCandidate>,
    selected_remote_addr: Option<SocketAddr>,
    via_turn: bool,
    turn_allocation: Option<TurnAllocation>,

    state: TransportState,
    ice_nominated: bool,
    dtls_verified: bool,

    tx_seq: u16,
    tx_rtp_ts: u32,
    tx_octets: u32,
    rx_highest_seq: Option<u32>,
    rx_base_seq: Option<u16>,
    rx_packets: u64,
    rx_last_interval_packets: u64,
    rx_last_interval_expected: u32,
    rx_last_arrival_us: Option<u64>,
    rx_last_rtp_ts: Option<u32>,
    rx_jitter_ticks: f64,
    last_remote_sr_lsr: u32,
    last_remote_sr_received_at: Option<Instant>,
    last_rtcp_sent_at: Instant,
    last_ice_check_at: Instant,
    last_rx_packet_at: Instant,
    started_at: Instant,

    bitrate_ctrl: AdaptiveBitrateController,
    metrics: NetworkMetrics,
    events: VecDeque<TransportEvent>,
    impairment: NetworkImpairment,
    tx_raw_counter: u64,
    delayed_tx: VecDeque<(Instant, SocketAddr, Vec<u8>)>,
}

impl PeerTransport {
    pub fn new(
        bind_addr: SocketAddr,
        is_offerer: bool,
        profile: AudioQualityProfile,
    ) -> Result<Self, TransportError> {
        let socket = UdpSocket::bind(bind_addr)
            .map_err(|e| TransportError(format!("UDP bind failed: {}", e)))?;
        socket
            .set_nonblocking(true)
            .map_err(|e| TransportError(format!("set_nonblocking failed: {}", e)))?;
        let local_addr = socket
            .local_addr()
            .map_err(|e| TransportError(format!("local_addr failed: {}", e)))?;

        let dtls_role = if is_offerer {
            DtlsRole::Client
        } else {
            DtlsRole::Server
        };
        let dtls = DtlsSession::new(dtls_role).map_err(|e| TransportError(e.to_string()))?;

        let local_ufrag = random_hex(4).map_err(|e| TransportError(e.to_string()))?;
        let local_pwd = random_hex(12).map_err(|e| TransportError(e.to_string()))?;
        let mut ssrc_b = [0u8; 4];
        random_bytes(&mut ssrc_b).map_err(|e| TransportError(e.to_string()))?;
        let local_ssrc = u32::from_be_bytes(ssrc_b);
        let mut tb_b = [0u8; 8];
        random_bytes(&mut tb_b).map_err(|e| TransportError(e.to_string()))?;
        let tie_breaker = u64::from_be_bytes(tb_b);

        let now = Instant::now();
        let cfg = profile.config();
        Ok(Self {
            socket,
            local_addr,
            local_ufrag,
            local_pwd,
            local_ssrc,
            tie_breaker,
            is_offerer,
            profile,
            dtls,
            srtp_tx: None,
            srtp_rx: None,
            remote_sdp: None,
            remote_candidates: Vec::new(),
            selected_remote_addr: None,
            via_turn: false,
            turn_allocation: None,
            state: TransportState::New,
            ice_nominated: false,
            dtls_verified: false,
            tx_seq: 1,
            tx_rtp_ts: 0,
            tx_octets: 0,
            rx_highest_seq: None,
            rx_base_seq: None,
            rx_packets: 0,
            rx_last_interval_packets: 0,
            rx_last_interval_expected: 0,
            rx_last_arrival_us: None,
            rx_last_rtp_ts: None,
            rx_jitter_ticks: 0.0,
            last_remote_sr_lsr: 0,
            last_remote_sr_received_at: None,
            last_rtcp_sent_at: now,
            last_ice_check_at: now - Duration::from_secs(1),
            last_rx_packet_at: now,
            started_at: now,
            bitrate_ctrl: AdaptiveBitrateController::new(profile),
            metrics: NetworkMetrics {
                current_bitrate_bps: cfg.target_bitrate_bps,
                ..NetworkMetrics::default()
            },
            events: VecDeque::new(),
            impairment: NetworkImpairment::default(),
            tx_raw_counter: 0,
            delayed_tx: VecDeque::new(),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn state(&self) -> TransportState {
        self.state
    }

    pub fn metrics(&self) -> NetworkMetrics {
        self.metrics
    }

    pub fn set_impairment(&mut self, imp: NetworkImpairment) {
        self.impairment = imp;
    }

    /// Allocate a TURN relay candidate on `turn_server` for symmetric-NAT fallback.
    pub fn enable_turn_relay(
        &mut self,
        turn_server: SocketAddr,
        username: &str,
        password: &str,
    ) -> Result<SocketAddr, TransportError> {
        self.socket
            .set_nonblocking(false)
            .map_err(|e| TransportError(e.to_string()))?;
        let alloc = TurnAllocation::allocate(&self.socket, turn_server, username, password)
            .map_err(TransportError);
        let _ = self.socket.set_nonblocking(true);
        let alloc = alloc?;
        let relayed = alloc.relayed_addr;
        self.turn_allocation = Some(alloc);
        Ok(relayed)
    }

    /// Generate local SDP Offer or Answer carrying ICE credentials, SHA-256 DTLS fingerprint,
    /// Opus stereo fmtp, and gathered host / TURN relay candidates.
    pub fn create_local_sdp(&self) -> SessionDescription {
        let mut candidates = Vec::new();
        let advertise_addr = if self.local_addr.ip().is_unspecified() {
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), self.local_addr.port())
        } else {
            self.local_addr
        };
        candidates.push(IceCandidate::new(CandidateType::Host, advertise_addr, None));
        if let Some(ref turn) = self.turn_allocation {
            candidates.push(IceCandidate::new(
                CandidateType::Relay,
                turn.relayed_addr,
                Some(advertise_addr),
            ));
        }
        SessionDescription {
            ice_ufrag: self.local_ufrag.clone(),
            ice_pwd: self.local_pwd.clone(),
            fingerprint_sha256: self.dtls.local_fingerprint().to_string(),
            setup: if self.is_offerer {
                DtlsSetup::Active
            } else {
                DtlsSetup::Passive
            },
            max_average_bitrate: self.profile.config().max_bitrate_bps,
            ssrc: self.local_ssrc,
            candidates,
        }
    }

    /// Apply remote peer's SDP Offer or Answer and start ICE connectivity checks.
    pub fn set_remote_sdp(&mut self, sdp: SessionDescription) -> Result<(), TransportError> {
        self.remote_candidates = sdp.candidates.clone();
        // Sort candidates by descending priority (Host -> Srflx -> Relay)
        self.remote_candidates
            .sort_by(|a, b| b.priority.cmp(&a.priority));

        if let Some(ref turn) = self.turn_allocation {
            for c in &self.remote_candidates {
                let _ = turn.create_permission(&self.socket, c.addr);
            }
        }

        self.remote_sdp = Some(sdp);
        self.transition_state(TransportState::CheckingIce);
        self.send_ice_checks();
        Ok(())
    }

    /// Add a trickled remote ICE candidate dynamically.
    pub fn add_remote_candidate(&mut self, candidate: IceCandidate) {
        if let Some(ref turn) = self.turn_allocation {
            let _ = turn.create_permission(&self.socket, candidate.addr);
        }
        if !self.remote_candidates.iter().any(|c| c.addr == candidate.addr) {
            self.remote_candidates.push(candidate);
            self.remote_candidates
                .sort_by(|a, b| b.priority.cmp(&a.priority));
        }
    }

    /// Trigger an RFC 8445 ICE restart (fresh ICE credentials, re-establishes candidate pair
    /// after network handoff or interruption without recreating the session).
    pub fn restart_ice(&mut self) -> Result<SessionDescription, TransportError> {
        self.local_ufrag = random_hex(4).map_err(|e| TransportError(e.to_string()))?;
        self.local_pwd = random_hex(12).map_err(|e| TransportError(e.to_string()))?;
        self.ice_nominated = false;
        self.selected_remote_addr = None;
        self.via_turn = false;
        self.metrics.ice_restarts += 1;
        self.transition_state(TransportState::Reconnecting);
        Ok(self.create_local_sdp())
    }

    /// Force failover onto the allocated TURN relay path if direct UDP connectivity stalls.
    pub fn force_turn_fallback(&mut self) -> Result<(), TransportError> {
        if self.turn_allocation.is_none() {
            return Err(TransportError("no TURN allocation available for fallback".into()));
        }
        if let Some(relay_cand) = self
            .remote_candidates
            .iter()
            .find(|c| c.typ == CandidateType::Relay)
            .or_else(|| self.remote_candidates.first())
            .cloned()
        {
            self.selected_remote_addr = Some(relay_cand.addr);
            self.via_turn = true;
            self.metrics.connection_type = ConnectionType::TurnRelay;
            if let Some(ref turn) = self.turn_allocation {
                let _ = turn.create_permission(&self.socket, relay_cand.addr);
            }
            self.send_ice_checks();
            Ok(())
        } else {
            Err(TransportError("no remote candidates available for TURN fallback".into()))
        }
    }

    /// Encrypt and transmit one Opus audio frame as SRTP over the established peer connection.
    pub fn send_opus_frame(&mut self, opus_payload: &[u8], samples_per_channel: u32) -> Result<(), TransportError> {
        if self.state != TransportState::Connected {
            return Err(TransportError("transport not connected".into()));
        }
        let remote = self
            .selected_remote_addr
            .ok_or_else(|| TransportError("no nominated remote address".into()))?;
        let srtp = self
            .srtp_tx
            .as_mut()
            .ok_or_else(|| TransportError("SRTP context not initialized".into()))?;

        let rtp = RtpPacket::new_opus(self.tx_seq, self.tx_rtp_ts, self.local_ssrc, opus_payload.to_vec());
        self.tx_seq = self.tx_seq.wrapping_add(1);
        self.tx_rtp_ts = self.tx_rtp_ts.wrapping_add(samples_per_channel);
        self.tx_octets = self.tx_octets.wrapping_add(opus_payload.len() as u32);

        let protected = srtp
            .protect_rtp(&rtp.encode())
            .map_err(|e| TransportError(e.to_string()))?;

        self.send_wire(remote, &protected)?;
        self.metrics.packets_sent += 1;
        self.metrics.bytes_sent += protected.len() as u64;
        Ok(())
    }

    /// Encrypt and transmit a sideband control or synchronization datagram over DTLS.
    pub fn send_control_message(&mut self, payload: &[u8]) -> Result<(), TransportError> {
        if self.state != TransportState::Connected {
            return Err(TransportError("transport not connected".into()));
        }
        let remote = self
            .selected_remote_addr
            .ok_or_else(|| TransportError("no nominated remote address".into()))?;
        let dgram = self
            .dtls
            .encrypt_control_datagram(payload)
            .map_err(|e| TransportError(e.to_string()))?;
        self.send_wire(remote, &dgram)?;
        Ok(())
    }

    /// Poll socket, advance ICE/DTLS/RTCP timers, decrypt incoming SRTP/DTLS packets,
    /// and queue [`TransportEvent`]s. Call periodically (~1–5 ms) on the network thread.
    pub fn poll(&mut self) -> Result<(), TransportError> {
        let now = Instant::now();

        // Flush any delayed packets (test impairment harness)
        while let Some((due, _, _)) = self.delayed_tx.front() {
            if *due <= now {
                let (_, addr, pkt) = self.delayed_tx.pop_front().unwrap();
                let _ = self.socket.send_to(&pkt, addr);
            } else {
                break;
            }
        }

        // Drive ICE checks until nominated
        if matches!(
            self.state,
            TransportState::CheckingIce | TransportState::Reconnecting
        ) && now.duration_since(self.last_ice_check_at) >= Duration::from_millis(50)
        {
            self.send_ice_checks();
        }

        // Drive DTLS handshake retransmit / initial flight once ICE is nominated
        if self.state == TransportState::DtlsHandshaking && self.is_offerer {
            if now.duration_since(self.last_ice_check_at) >= Duration::from_millis(100) {
                self.advance_dtls(None)?;
                self.last_ice_check_at = now;
            }
        }

        // Send periodic RTCP SR/RR every 250 ms while connected
        if self.state == TransportState::Connected
            && now.duration_since(self.last_rtcp_sent_at) >= Duration::from_millis(250)
        {
            self.send_rtcp_report()?;
            self.last_rtcp_sent_at = now;
        }

        // Drain incoming UDP datagrams
        let mut buf = [0u8; 4096];
        loop {
            match self.socket.recv_from(&mut buf) {
                Ok((n, src)) if n > 0 => {
                    self.handle_raw_datagram(&buf[..n], src)?;
                }
                Ok(_) => break,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(TransportError(format!("UDP recv error: {}", e))),
            }
        }

        Ok(())
    }

    pub fn next_event(&mut self) -> Option<TransportEvent> {
        self.events.pop_front()
    }

    fn transition_state(&mut self, new_state: TransportState) {
        if self.state != new_state {
            self.state = new_state;
            self.metrics.state = new_state;
            self.events.push_back(TransportEvent::StateChanged(new_state));
        }
    }

    fn send_wire(&mut self, remote: SocketAddr, payload: &[u8]) -> Result<(), TransportError> {
        self.tx_raw_counter += 1;
        if self.impairment.blackhole {
            return Ok(());
        }
        if self.impairment.drop_every_n > 0
            && (self.tx_raw_counter % self.impairment.drop_every_n) == 0
        {
            return Ok(());
        }

        let (dest, wire) = if self.via_turn {
            if let Some(ref turn) = self.turn_allocation {
                (
                    turn.server_addr,
                    TurnAllocation::wrap_send_indication(remote, payload),
                )
            } else {
                (remote, payload.to_vec())
            }
        } else {
            (remote, payload.to_vec())
        };

        if self.impairment.delay_ms > 0 {
            self.delayed_tx
                .push_back((Instant::now() + Duration::from_millis(self.impairment.delay_ms), dest, wire));
            return Ok(());
        }

        self.socket
            .send_to(&wire, dest)
            .map_err(|e| TransportError(format!("UDP send_to failed: {}", e)))?;
        Ok(())
    }

    fn send_ice_checks(&mut self) {
        let Some(ref remote_sdp) = self.remote_sdp else {
            return;
        };
        let remote_ufrag = remote_sdp.ice_ufrag.clone();
        let remote_pwd = remote_sdp.ice_pwd.clone();
        let targets: Vec<(SocketAddr, CandidateType)> = self
            .remote_candidates
            .iter()
            .map(|c| (c.addr, c.typ))
            .collect();

        for (addr, typ) in targets {
            let (pkt, _) = build_ice_binding_request(
                &remote_ufrag,
                &self.local_ufrag,
                &remote_pwd,
                typ.type_preference() << 24,
                self.is_offerer,
                self.tie_breaker,
                true,
            );
            let use_turn = self.via_turn || (typ == CandidateType::Relay && self.turn_allocation.is_some());
            if use_turn {
                let prev = self.via_turn;
                self.via_turn = true;
                let _ = self.send_wire(addr, &pkt);
                self.via_turn = prev;
            } else {
                let _ = self.send_wire(addr, &pkt);
            }
        }
        self.last_ice_check_at = Instant::now();
    }

    fn handle_raw_datagram(&mut self, raw: &[u8], src: SocketAddr) -> Result<(), TransportError> {
        // Unwrap TURN Data Indication if coming from our TURN server
        if let Some((inner_peer, inner_data)) = TurnAllocation::unwrap_data_indication(raw) {
            return self.handle_demuxed_packet(&inner_data, inner_peer, true);
        }
        self.handle_demuxed_packet(raw, src, false)
    }

    /// RFC 7983 demultiplexing based on first byte of UDP payload.
    fn handle_demuxed_packet(
        &mut self,
        pkt: &[u8],
        src: SocketAddr,
        from_turn: bool,
    ) -> Result<(), TransportError> {
        if pkt.is_empty() {
            return Ok(());
        }
        self.last_rx_packet_at = Instant::now();
        let first = pkt[0];

        match first {
            // STUN / ICE (RFC 7983: 0..=3)
            0..=3 => self.handle_stun_packet(pkt, src, from_turn),
            // DTLS (RFC 7983: 20..=63)
            20..=63 => {
                if !self.dtls.is_complete() {
                    if self.selected_remote_addr.is_none() {
                        self.selected_remote_addr = Some(src);
                        self.via_turn = from_turn;
                    }
                    self.advance_dtls(Some(pkt))
                } else {
                    let (maybe_plain, reply) = self
                        .dtls
                        .decrypt_control_datagram(pkt)
                        .map_err(|e| TransportError(e.to_string()))?;
                    if !reply.is_empty() {
                        if let Some(remote) = self.selected_remote_addr {
                            let _ = self.send_wire(remote, &reply);
                        }
                    }
                    if let Some(plain) = maybe_plain {
                        self.events.push_back(TransportEvent::ControlMessage(plain));
                    }
                    Ok(())
                }
            }
            // SRTP / SRTCP (RFC 7983: 128..=191)
            128..=191 => self.handle_srtp_or_srtcp(pkt),
            _ => Ok(()),
        }
    }

    fn handle_stun_packet(
        &mut self,
        pkt: &[u8],
        src: SocketAddr,
        from_turn: bool,
    ) -> Result<(), TransportError> {
        let Some(msg) = StunMessage::parse(pkt) else {
            return Ok(());
        };
        match msg.msg_type {
            STUN_BINDING_REQUEST => {
                if !StunMessage::verify_integrity(pkt, self.local_pwd.as_bytes()) {
                    return Ok(());
                }
                let resp = build_ice_binding_response(msg.tx_id, src, &self.local_pwd);
                if from_turn {
                    self.via_turn = true;
                }
                let _ = self.send_wire(src, &resp);
                self.nominate_peer(src, from_turn)?;
            }
            STUN_BINDING_RESPONSE => {
                let remote_pwd = match self.remote_sdp {
                    Some(ref sdp) => sdp.ice_pwd.as_bytes().to_vec(),
                    None => return Ok(()),
                };
                if !StunMessage::verify_integrity(pkt, &remote_pwd) {
                    return Ok(());
                }
                self.nominate_peer(src, from_turn)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn nominate_peer(&mut self, src: SocketAddr, from_turn: bool) -> Result<(), TransportError> {
        if self.ice_nominated && self.selected_remote_addr == Some(src) {
            return Ok(());
        }
        self.selected_remote_addr = Some(src);
        self.via_turn = from_turn;
        self.ice_nominated = true;
        self.metrics.connection_type = if from_turn {
            ConnectionType::TurnRelay
        } else if self
            .remote_candidates
            .iter()
            .any(|c| c.addr == src && c.typ == CandidateType::Srflx)
        {
            ConnectionType::DirectServerReflexive
        } else {
            ConnectionType::DirectHost
        };

        if self.dtls_verified && self.srtp_tx.is_some() {
            // ICE restart completed while existing DTLS-SRTP keys stay valid!
            self.transition_state(TransportState::Connected);
            return Ok(());
        }

        self.transition_state(TransportState::DtlsHandshaking);
        if self.is_offerer {
            self.advance_dtls(None)?;
        }
        Ok(())
    }

    fn advance_dtls(&mut self, incoming: Option<&[u8]>) -> Result<(), TransportError> {
        let status = self
            .dtls
            .step(incoming)
            .map_err(|e| TransportError(e.to_string()))?;

        let (done, out_bytes) = match status {
            DtlsStepStatus::InProgress(b) => (false, b),
            DtlsStepStatus::Complete(b) => (true, b),
        };

        if !out_bytes.is_empty() {
            if let Some(remote) = self.selected_remote_addr {
                let _ = self.send_wire(remote, &out_bytes);
            }
        }

        if done && !self.dtls_verified {
            let expected_fp = self
                .remote_sdp
                .as_ref()
                .map(|s| s.fingerprint_sha256.as_str())
                .ok_or_else(|| TransportError("missing remote SDP for DTLS verification".into()))?;
            self.dtls
                .verify_peer_fingerprint(expected_fp)
                .map_err(|e| {
                    self.transition_state(TransportState::Failed);
                    TransportError(e.to_string())
                })?;

            let keys = self
                .dtls
                .export_srtp_keys()
                .map_err(|e| TransportError(e.to_string()))?;
            self.srtp_tx = Some(
                SrtpContext::new(&keys.local_master_key, &keys.local_master_salt)
                    .map_err(|e| TransportError(e.to_string()))?,
            );
            self.srtp_rx = Some(
                SrtpContext::new(&keys.remote_master_key, &keys.remote_master_salt)
                    .map_err(|e| TransportError(e.to_string()))?,
            );
            self.dtls_verified = true;
            self.transition_state(TransportState::Connected);
        }
        Ok(())
    }

    fn handle_srtp_or_srtcp(&mut self, pkt: &[u8]) -> Result<(), TransportError> {
        let Some(ref mut srtp_rx) = self.srtp_rx else {
            return Ok(());
        };
        if is_rtcp_packet(pkt) {
            if let Ok(plain_rtcp) = srtp_rx.unprotect_rtcp(pkt) {
                if let Some(sr) = RtcpSenderReport::parse(&plain_rtcp) {
                    self.last_remote_sr_lsr = ntp_compact_32(sr.ntp_sec, sr.ntp_frac);
                    self.last_remote_sr_received_at = Some(Instant::now());
                    if let Some(rb) = sr.report_block {
                        let (ns, nf) = current_ntp_timestamp();
                        if let Some(rtt) =
                            compute_rtcp_rtt_ms(ntp_compact_32(ns, nf), rb.lsr, rb.dlsr)
                        {
                            self.metrics.rtt_ms = Some(rtt);
                            self.metrics.estimated_one_way_network_delay_ms = Some(rtt * 0.5);
                        }
                        let loss_pct = (rb.fraction_lost as f32 / 256.0) * 100.0;
                        self.metrics.packet_loss_pct = loss_pct;
                        self.metrics.jitter_ms = (rb.jitter_ticks as f32) / 48.0;
                        self.metrics.warning_poor_network =
                            loss_pct >= 3.0 || self.metrics.rtt_ms.unwrap_or(0.0) > 200.0;

                        if let Some(new_bps) =
                            self.bitrate_ctrl.update(loss_pct, self.metrics.rtt_ms)
                        {
                            self.metrics.current_bitrate_bps = new_bps;
                            self.events
                                .push_back(TransportEvent::BitrateRecommendation(new_bps));
                        }
                    }
                }
            }
            return Ok(());
        }

        let Ok(plain_rtp) = srtp_rx.unprotect_rtp(pkt) else {
            return Ok(());
        };
        let Some(rtp) = RtpPacket::parse(&plain_rtp) else {
            return Ok(());
        };

        let arrival_us = self.started_at.elapsed().as_micros() as u64;
        self.rx_packets += 1;
        self.metrics.packets_received += 1;
        self.metrics.bytes_received += pkt.len() as u64;

        // Track sequence span and RFC 3550 jitter
        if self.rx_base_seq.is_none() {
            self.rx_base_seq = Some(rtp.seq);
            self.rx_highest_seq = Some(rtp.seq as u32);
        } else if let Some(prev_hi) = self.rx_highest_seq {
            let delta = rtp.seq.wrapping_sub(prev_hi as u16) as i16;
            if delta > 0 {
                self.rx_highest_seq = Some(prev_hi + delta as u32);
            }
        }
        if let (Some(prev_arr), Some(prev_ts)) = (self.rx_last_arrival_us, self.rx_last_rtp_ts) {
            let arr_ticks = (arrival_us.saturating_sub(prev_arr) as f64) * 0.048;
            let ts_ticks = (rtp.timestamp.wrapping_sub(prev_ts) as i32) as f64;
            let d = (arr_ticks - ts_ticks).abs();
            self.rx_jitter_ticks += (d - self.rx_jitter_ticks) / 16.0;
            self.metrics.jitter_ms = (self.rx_jitter_ticks / 48.0) as f32;
        }
        self.rx_last_arrival_us = Some(arrival_us);
        self.rx_last_rtp_ts = Some(rtp.timestamp);

        if let (Some(base), Some(hi)) = (self.rx_base_seq, self.rx_highest_seq) {
            let expected = hi.saturating_sub(base as u32) + 1;
            self.metrics.packets_lost_cumulative =
                (expected as u64).saturating_sub(self.rx_packets);
        }

        self.events.push_back(TransportEvent::OpusMedia {
            seq: rtp.seq,
            rtp_timestamp: rtp.timestamp,
            ssrc: rtp.ssrc,
            payload: rtp.payload,
            arrival_us,
        });
        Ok(())
    }

    fn send_rtcp_report(&mut self) -> Result<(), TransportError> {
        let Some(remote) = self.selected_remote_addr else {
            return Ok(());
        };
        let Some(ref mut srtp_tx) = self.srtp_tx else {
            return Ok(());
        };
        let (ntp_sec, ntp_frac) = current_ntp_timestamp();

        let report_block = if let (Some(base), Some(hi)) = (self.rx_base_seq, self.rx_highest_seq) {
            let expected_total = hi.saturating_sub(base as u32) + 1;
            let expected_interval = expected_total.saturating_sub(self.rx_last_interval_expected);
            let recv_interval = self.rx_packets.saturating_sub(self.rx_last_interval_packets);
            let lost_interval = (expected_interval as u64).saturating_sub(recv_interval);
            let fraction_lost = if expected_interval == 0 {
                0
            } else {
                ((lost_interval * 256) / expected_interval as u64).min(255) as u8
            };
            self.rx_last_interval_expected = expected_total;
            self.rx_last_interval_packets = self.rx_packets;

            let dlsr = self
                .last_remote_sr_received_at
                .map(|t| (t.elapsed().as_secs_f64() * 65536.0) as u32)
                .unwrap_or(0);

            Some(RtcpReportBlock {
                source_ssrc: self.remote_sdp.as_ref().map(|s| s.ssrc).unwrap_or(0),
                fraction_lost,
                cumulative_lost: self.metrics.packets_lost_cumulative.min(0x00FF_FFFF) as u32,
                highest_ext_seq: hi,
                jitter_ticks: self.rx_jitter_ticks as u32,
                lsr: self.last_remote_sr_lsr,
                dlsr,
            })
        } else {
            None
        };

        let sr = RtcpSenderReport {
            sender_ssrc: self.local_ssrc,
            ntp_sec,
            ntp_frac,
            rtp_timestamp: self.tx_rtp_ts,
            sender_packet_count: self.metrics.packets_sent as u32,
            sender_octet_count: self.tx_octets,
            report_block,
        };
        let srtcp = srtp_tx
            .protect_rtcp(&sr.encode())
            .map_err(|e| TransportError(e.to_string()))?;
        let _ = self.send_wire(remote, &srtcp);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn two_peers_complete_ice_dtls_srtp_and_exchange_encrypted_audio_and_control() {
        let mut dj1 = PeerTransport::new(
            "127.0.0.1:0".parse().unwrap(),
            true,
            AudioQualityProfile::Performance,
        )
        .unwrap();
        let mut dj2 = PeerTransport::new(
            "127.0.0.1:0".parse().unwrap(),
            false,
            AudioQualityProfile::Performance,
        )
        .unwrap();

        let sdp1 = dj1.create_local_sdp();
        let sdp2 = dj2.create_local_sdp();
        dj1.set_remote_sdp(sdp2).unwrap();
        dj2.set_remote_sdp(sdp1).unwrap();

        for _ in 0..100 {
            dj1.poll().unwrap();
            dj2.poll().unwrap();
            if dj1.state() == TransportState::Connected && dj2.state() == TransportState::Connected
            {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }

        assert_eq!(dj1.state(), TransportState::Connected);
        assert_eq!(dj2.state(), TransportState::Connected);
        assert_eq!(dj1.metrics().connection_type, ConnectionType::DirectHost);

        // Bidirectional SRTP Opus payload + DTLS control channel exchange
        dj1.send_opus_frame(b"dj1-opus-frame-01", 960).unwrap();
        dj2.send_opus_frame(b"dj2-opus-frame-01", 960).unwrap();
        dj1.send_control_message(b"sync:bpm=126.5").unwrap();

        let mut dj2_got_media = false;
        let mut dj1_got_media = false;
        let mut dj2_got_ctrl = false;

        for _ in 0..30 {
            dj1.poll().unwrap();
            dj2.poll().unwrap();
            while let Some(ev) = dj2.next_event() {
                match ev {
                    TransportEvent::OpusMedia { payload, .. } if payload == b"dj1-opus-frame-01" => {
                        dj2_got_media = true;
                    }
                    TransportEvent::ControlMessage(m) if m == b"sync:bpm=126.5" => {
                        dj2_got_ctrl = true;
                    }
                    _ => {}
                }
            }
            while let Some(ev) = dj1.next_event() {
                if let TransportEvent::OpusMedia { payload, .. } = ev {
                    if payload == b"dj2-opus-frame-01" {
                        dj1_got_media = true;
                    }
                }
            }
            if dj1_got_media && dj2_got_media && dj2_got_ctrl {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }

        assert!(dj1_got_media, "DJ 1 did not receive DJ 2 encrypted SRTP frame");
        assert!(dj2_got_media, "DJ 2 did not receive DJ 1 encrypted SRTP frame");
        assert!(dj2_got_ctrl, "DJ 2 did not receive DTLS encrypted control frame");
    }

    #[test]
    fn rejects_mismatched_dtls_fingerprint_mitm_attack() {
        let mut dj1 = PeerTransport::new(
            "127.0.0.1:0".parse().unwrap(),
            true,
            AudioQualityProfile::Performance,
        )
        .unwrap();
        let mut dj2 = PeerTransport::new(
            "127.0.0.1:0".parse().unwrap(),
            false,
            AudioQualityProfile::Performance,
        )
        .unwrap();

        let sdp1 = dj1.create_local_sdp();
        let mut forged_sdp2 = dj2.create_local_sdp();
        forged_sdp2.fingerprint_sha256 = "00:00:00:00:00:00:00:00".into();

        dj1.set_remote_sdp(forged_sdp2).unwrap();
        dj2.set_remote_sdp(sdp1).unwrap();

        let mut failed = false;
        for _ in 0..80 {
            if dj1.poll().is_err() || dj1.state() == TransportState::Failed {
                failed = true;
                break;
            }
            let _ = dj2.poll();
            thread::sleep(Duration::from_millis(5));
        }
        assert!(failed, "forged SDP fingerprint MUST fail DTLS verification");
    }
}
