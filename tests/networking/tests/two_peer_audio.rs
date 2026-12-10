// SPDX-License-Identifier: GPL-3.0-or-later
//! Phase 2 End-to-End Two-Peer Audio Proof-of-Concept & Network Impairment Test Suite.
//!
//! Verifies:
//! 1. Full Signaling Server -> Create/Join -> SDP Offer/Answer -> ICE -> DTLS 1.2 `use_srtp`
//!    -> Bidirectional 48 kHz Stereo Opus audio roundtrip with L/R channel integrity.
//! 2. Packet loss (10% drop) & jitter recovery via Adaptive Jitter Buffer + Opus FEC/PLC.
//! 3. Connection interruption (blackhole) & automatic ICE Restart recovery.
//! 4. TURN Relay fallback over a real local RFC 8656 UDP relay loop.

use b2b_audio_codec::{OpusMusicDecoder, OpusMusicEncoder};
use b2b_audio_engine::{AdaptiveJitterBuffer, JitterPop};
use b2b_audio_protocol::{AudioQualityProfile, OpusFrameSize, INTERNAL_SAMPLE_RATE};
use b2b_network_engine::stun_ice::{encode_xor_addr, StunMessage};
use b2b_network_engine::turn::{
    ATTR_DATA, ATTR_XOR_PEER_ADDRESS, ATTR_XOR_RELAYED_ADDRESS, TURN_ALLOCATE_REQUEST,
    TURN_ALLOCATE_RESPONSE, TURN_CREATE_PERMISSION_REQUEST, TURN_CREATE_PERMISSION_RESPONSE,
    TURN_DATA_INDICATION, TURN_SEND_INDICATION,
};
use b2b_network_engine::{
    ConnectionType, NetworkImpairment, PeerTransport, SessionDescription, TransportEvent,
    TransportState,
};
use b2b_session_manager::SignalingClient;
use b2b_session_protocol::SignalingMessage;
use b2b_signaling_server::{SignalingServerConfig, SignalingServerHandle};
use std::collections::HashMap;
use std::f32::consts::TAU;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

fn establish_signaled_peers(
    profile: AudioQualityProfile,
) -> (SignalingServerHandle, PeerTransport, PeerTransport) {
    let mut cfg = SignalingServerConfig::default();
    cfg.bind_addr = "127.0.0.1:0".parse().unwrap();
    let server = SignalingServerHandle::start(cfg).unwrap();
    let url = server.ws_url();

    let mut sig1 = SignalingClient::connect(&url).unwrap();
    let s1 = sig1.create_session("DJ Stockholm").unwrap();

    let mut sig2 = SignalingClient::connect(&url).unwrap();
    let s2 = sig2.join_session(&s1.room_code, "DJ Berlin").unwrap();
    let _peer_joined = sig1.recv().unwrap();

    let mut dj1 = PeerTransport::new("127.0.0.1:0".parse().unwrap(), true, profile).unwrap();
    let mut dj2 = PeerTransport::new("127.0.0.1:0".parse().unwrap(), false, profile).unwrap();

    // Exchange real SDP Offer / Answer over WebSocket signaling server
    let offer_sdp = dj1.create_local_sdp().to_sdp();
    sig1.send(&SignalingMessage::SdpOffer {
        session_id: s1.session_id.clone(),
        from_peer: s1.local_peer_id.clone(),
        to_peer: s2.local_peer_id.clone(),
        sdp: offer_sdp,
        ice_restart: false,
    })
    .unwrap();

    let recv_offer = match sig2.recv().unwrap() {
        SignalingMessage::SdpOffer { sdp, .. } => SessionDescription::parse(&sdp).unwrap(),
        other => panic!("expected SdpOffer, got {:?}", other),
    };
    dj2.set_remote_sdp(recv_offer).unwrap();

    let answer_sdp = dj2.create_local_sdp().to_sdp();
    sig2.send(&SignalingMessage::SdpAnswer {
        session_id: s2.session_id.clone(),
        from_peer: s2.local_peer_id.clone(),
        to_peer: s1.local_peer_id.clone(),
        sdp: answer_sdp,
    })
    .unwrap();

    let recv_answer = match sig1.recv().unwrap() {
        SignalingMessage::SdpAnswer { sdp, .. } => SessionDescription::parse(&sdp).unwrap(),
        other => panic!("expected SdpAnswer, got {:?}", other),
    };
    dj1.set_remote_sdp(recv_answer).unwrap();

    for _ in 0..120 {
        dj1.poll().unwrap();
        dj2.poll().unwrap();
        if dj1.state() == TransportState::Connected && dj2.state() == TransportState::Connected {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(dj1.state(), TransportState::Connected);
    assert_eq!(dj2.state(), TransportState::Connected);

    sig1.close();
    sig2.close();
    (server, dj1, dj2)
}

#[test]
fn end_to_end_two_way_encrypted_opus_stereo_audio_via_signaling() {
    let profile = AudioQualityProfile::Performance;
    let (mut server, mut dj1, mut dj2) = establish_signaled_peers(profile);

    let mut enc1 = OpusMusicEncoder::new(profile).unwrap();
    let mut enc2 = OpusMusicEncoder::new(profile).unwrap();
    let mut dec1 = OpusMusicDecoder::new(OpusFrameSize::Ms20).unwrap();
    let mut dec2 = OpusMusicDecoder::new(OpusFrameSize::Ms20).unwrap();
    let mut jb1 = AdaptiveJitterBuffer::new(profile.config());
    let mut jb2 = AdaptiveJitterBuffer::new(profile.config());

    let spc = OpusFrameSize::Ms20.samples_per_channel();
    let mut pcm1 = vec![0.0f32; spc * 2];
    let mut pcm2 = vec![0.0f32; spc * 2];
    let mut pkt1 = vec![0u8; 4000];
    let mut pkt2 = vec![0u8; 4000];
    let mut out1 = vec![0.0f32; spc * 2];
    let mut out2 = vec![0.0f32; spc * 2];

    let mut dj1_rx_energy_r = 0.0f64;
    let mut dj2_rx_energy_l = 0.0f64;
    let mut dj2_rx_energy_r = 0.0f64;

    // Stream 20 frames (400 ms) bidirectionally:
    // DJ 1 sends 440 Hz on LEFT only; DJ 2 sends 660 Hz on RIGHT only.
    for frame in 0..20 {
        for i in 0..spc {
            let t = ((frame * spc + i) as f32) / (INTERNAL_SAMPLE_RATE as f32);
            pcm1[2 * i] = 0.5 * (TAU * 440.0 * t).sin();
            pcm1[2 * i + 1] = 0.0;
            pcm2[2 * i] = 0.0;
            pcm2[2 * i + 1] = 0.5 * (TAU * 660.0 * t).sin();
        }
        let n1 = enc1.encode_f32(&pcm1, &mut pkt1).unwrap();
        let n2 = enc2.encode_f32(&pcm2, &mut pkt2).unwrap();
        dj1.send_opus_frame(&pkt1[..n1], spc as u32).unwrap();
        dj2.send_opus_frame(&pkt2[..n2], spc as u32).unwrap();

        thread::sleep(Duration::from_millis(5));
        dj1.poll().unwrap();
        dj2.poll().unwrap();

        while let Some(ev) = dj1.next_event() {
            if let TransportEvent::OpusMedia {
                seq,
                rtp_timestamp,
                payload,
                arrival_us,
                ..
            } = ev
            {
                jb1.push(seq, rtp_timestamp, payload, arrival_us);
            }
        }
        while let Some(ev) = dj2.next_event() {
            if let TransportEvent::OpusMedia {
                seq,
                rtp_timestamp,
                payload,
                arrival_us,
                ..
            } = ev
            {
                jb2.push(seq, rtp_timestamp, payload, arrival_us);
            }
        }

        if let JitterPop::Packet(p) = jb1.pop_next() {
            dec1.decode_f32(&p, &mut out1, false).unwrap();
            for i in 0..spc {
                dj1_rx_energy_r += (out1[2 * i + 1] as f64).powi(2);
            }
        }
        if let JitterPop::Packet(p) = jb2.pop_next() {
            dec2.decode_f32(&p, &mut out2, false).unwrap();
            for i in 0..spc {
                dj2_rx_energy_l += (out2[2 * i] as f64).powi(2);
                dj2_rx_energy_r += (out2[2 * i + 1] as f64).powi(2);
            }
        }
    }

    assert!(dj1_rx_energy_r > 50.0, "DJ 1 did not hear DJ 2 audio");
    assert!(dj2_rx_energy_l > 50.0, "DJ 2 did not hear DJ 1 audio");
    let sep_db = 10.0 * (dj2_rx_energy_l / dj2_rx_energy_r.max(1e-12)).log10();
    assert!(
        sep_db > 40.0,
        "end-to-end stereo channel integrity violated ({:.1} dB)",
        sep_db
    );
    assert!(dj1.metrics().packets_received >= 18);
    assert!(dj2.metrics().packets_received >= 18);

    server.stop();
}

#[test]
fn survives_packet_loss_with_fec_plc_and_recovers_via_ice_restart() {
    let profile = AudioQualityProfile::UnstableConnection;
    let (mut server, mut dj1, mut dj2) = establish_signaled_peers(profile);
    let mut enc1 = OpusMusicEncoder::new(profile).unwrap();
    let mut dec2 = OpusMusicDecoder::new(OpusFrameSize::Ms20).unwrap();
    let mut jb2 = AdaptiveJitterBuffer::new(profile.config());

    // Inject 10% packet loss + 10 ms propagation delay on DJ 1 -> DJ 2
    dj1.set_impairment(NetworkImpairment {
        drop_every_n: 10,
        blackhole: false,
        delay_ms: 10,
    });

    let spc = OpusFrameSize::Ms20.samples_per_channel();
    let mut pcm = vec![0.0f32; spc * 2];
    let mut pkt = vec![0u8; 4000];
    let mut out = vec![0.0f32; spc * 2];

    for frame in 0..30 {
        for i in 0..spc {
            let t = ((frame * spc + i) as f32) / (INTERNAL_SAMPLE_RATE as f32);
            pcm[2 * i] = 0.4 * (TAU * 300.0 * t).sin();
            pcm[2 * i + 1] = 0.4 * (TAU * 450.0 * t).sin();
        }
        let n = enc1.encode_f32(&pcm, &mut pkt).unwrap();
        dj1.send_opus_frame(&pkt[..n], spc as u32).unwrap();
        thread::sleep(Duration::from_millis(8));
        dj1.poll().unwrap();
        dj2.poll().unwrap();
        while let Some(ev) = dj2.next_event() {
            if let TransportEvent::OpusMedia {
                seq,
                rtp_timestamp,
                payload,
                arrival_us,
                ..
            } = ev
            {
                jb2.push(seq, rtp_timestamp, payload, arrival_us);
            }
        }
        match jb2.pop_next() {
            JitterPop::Packet(p) => {
                dec2.decode_f32(&p, &mut out, false).unwrap();
            }
            JitterPop::RecoverWithFec(p) => {
                dec2.decode_f32(&p, &mut out, true).unwrap();
            }
            JitterPop::ConcealLoss => {
                dec2.decode_plc(&mut out).unwrap();
            }
            JitterPop::Buffering => {}
        }
        assert!(out.iter().all(|s| s.is_finite()));
    }

    let health = jb2.health();
    assert!(
        health.fec_frames_recovered + health.plc_frames_generated >= 1,
        "expected FEC or PLC recovery under 10% packet loss"
    );

    // Simulate temporary network blackhole, then heal and perform ICE restart!
    dj1.set_impairment(NetworkImpairment {
        drop_every_n: 0,
        blackhole: true,
        delay_ms: 0,
    });
    let _ = dj1.send_opus_frame(&pkt[..10], spc as u32);
    dj1.set_impairment(NetworkImpairment::default());

    let restart_offer = dj1.restart_ice().unwrap();
    let restart_answer = dj2.restart_ice().unwrap();
    dj2.set_remote_sdp(restart_offer).unwrap();
    dj1.set_remote_sdp(restart_answer).unwrap();

    for _ in 0..80 {
        dj1.poll().unwrap();
        dj2.poll().unwrap();
        if dj1.state() == TransportState::Connected && dj2.state() == TransportState::Connected {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(dj1.state(), TransportState::Connected);
    assert_eq!(dj2.state(), TransportState::Connected);
    assert_eq!(dj1.metrics().ice_restarts, 1);

    // Verify encrypted audio immediately resumes after ICE restart!
    let before = dj2.metrics().packets_received;
    let n = enc1.encode_f32(&pcm, &mut pkt).unwrap();
    dj1.send_opus_frame(&pkt[..n], spc as u32).unwrap();
    for _ in 0..20 {
        dj1.poll().unwrap();
        dj2.poll().unwrap();
        if dj2.metrics().packets_received > before {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(dj2.metrics().packets_received > before);

    server.stop();
}

#[test]
fn turn_relay_fallback_carries_encrypted_dtls_srtp_media() {
    // Spawn a minimal RFC 8656 UDP TURN relay on localhost to verify real TURN allocation,
    // CreatePermission, Send Indication, and Data Indication relaying when direct path is blocked.
    let turn_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let turn_addr = turn_sock.local_addr().unwrap();
    turn_sock.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_c = Arc::clone(&stop);

    let relay_thread = thread::spawn(move || {
        let mut clients: HashMap<SocketAddr, SocketAddr> = HashMap::new(); // relayed_addr -> client_addr
        let mut buf = [0u8; 4096];
        while !stop_c.load(Ordering::Relaxed) {
            if let Ok((n, src)) = turn_sock.recv_from(&mut buf) {
                if let Some(msg) = StunMessage::parse(&buf[..n]) {
                    match msg.msg_type {
                        TURN_ALLOCATE_REQUEST => {
                            // Assign client's own address as relayed handle in this loopback relay
                            clients.insert(src, src);
                            let mut resp = StunMessage::with_tx_id(TURN_ALLOCATE_RESPONSE, msg.tx_id);
                            resp.add_attr(ATTR_XOR_RELAYED_ADDRESS, encode_xor_addr(src, &msg.tx_id));
                            let _ = turn_sock.send_to(&resp.encode(None, false), src);
                        }
                        TURN_CREATE_PERMISSION_REQUEST => {
                            let resp = StunMessage::with_tx_id(TURN_CREATE_PERMISSION_RESPONSE, msg.tx_id);
                            let _ = turn_sock.send_to(&resp.encode(None, false), src);
                        }
                        TURN_SEND_INDICATION => {
                            if let (Some(peer_raw), Some(data)) =
                                (msg.get_attr(ATTR_XOR_PEER_ADDRESS), msg.get_attr(ATTR_DATA))
                            {
                                if let Some(target_peer) =
                                    b2b_network_engine::stun_ice::decode_xor_addr(peer_raw, &msg.tx_id)
                                {
                                    let mut data_ind = StunMessage::new(TURN_DATA_INDICATION);
                                    let tx = data_ind.tx_id;
                                    data_ind.add_attr(ATTR_XOR_PEER_ADDRESS, encode_xor_addr(src, &tx));
                                    data_ind.add_attr(ATTR_DATA, data.to_vec());
                                    let _ = turn_sock.send_to(&data_ind.encode(None, false), target_peer);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            } else {
                thread::sleep(Duration::from_millis(2));
            }
        }
    });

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

    dj1.enable_turn_relay(turn_addr, "u1", "p1").unwrap();
    dj2.enable_turn_relay(turn_addr, "u2", "p2").unwrap();

    // Strip host candidates to simulate strict symmetric NAT where ONLY TURN relay works
    let mut sdp1 = dj1.create_local_sdp();
    sdp1.candidates.retain(|c| c.typ == b2b_network_engine::CandidateType::Relay);
    let mut sdp2 = dj2.create_local_sdp();
    sdp2.candidates.retain(|c| c.typ == b2b_network_engine::CandidateType::Relay);

    dj1.set_remote_sdp(sdp2).unwrap();
    dj2.set_remote_sdp(sdp1).unwrap();
    dj1.force_turn_fallback().unwrap();
    dj2.force_turn_fallback().unwrap();

    for _ in 0..120 {
        dj1.poll().unwrap();
        dj2.poll().unwrap();
        if dj1.state() == TransportState::Connected && dj2.state() == TransportState::Connected {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }

    assert_eq!(dj1.state(), TransportState::Connected);
    assert_eq!(dj2.state(), TransportState::Connected);
    assert_eq!(dj1.metrics().connection_type, ConnectionType::TurnRelay);
    assert_eq!(dj2.metrics().connection_type, ConnectionType::TurnRelay);

    dj1.send_opus_frame(b"turn-relayed-opus-payload", 960).unwrap();
    let mut got_relayed = false;
    for _ in 0..40 {
        dj1.poll().unwrap();
        dj2.poll().unwrap();
        while let Some(ev) = dj2.next_event() {
            if let TransportEvent::OpusMedia { payload, .. } = ev {
                if payload == b"turn-relayed-opus-payload" {
                    got_relayed = true;
                }
            }
        }
        if got_relayed {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(got_relayed, "TURN relay failed to carry encrypted SRTP frame");

    stop.store(true, Ordering::Relaxed);
    relay_thread.join().unwrap();
}
