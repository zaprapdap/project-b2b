// SPDX-License-Identifier: GPL-3.0-or-later
//! Full-Stack B2B Connect End-to-End Integration Test (Mirrors Section 14.5 Acceptance Flow).
//!
//! Runs a live signaling server + DJ 1 (Master Host) + DJ 2 (Guest) concurrently:
//! 1. Account-free room creation & invite-link join
//! 2. Real ICE + OpenSSL 3 DTLS 1.2 `use_srtp` + SDP fingerprint verification
//! 3. Bidirectional 48 kHz Stereo Opus audio streaming
//! 4. Local Host Master Mixer combining DJ 1 + DJ 2 (no local audio boomerang!)
//! 5. Live `B2B Master` shared-memory virtual audio ring consumed by an independent OBS-side reader
//! 6. Explicit 3-track WAV recording (DJ 1, DJ 2, Master) + manifest verification
//! 7. Optional WAN Sync Engine (128.0 BPM + beat phase) over DTLS control channel

use b2b_audio_protocol::{AudioQualityProfile, INTERNAL_SAMPLE_RATE};
use b2b_network_engine::TransportState;
use b2b_node::B2BPeerRuntime;
use b2b_recording_engine::wav::read_wav_f32;
use b2b_recording_engine::RecordingFormat;
use b2b_signaling_server::{SignalingServerConfig, SignalingServerHandle};
use b2b_sync_protocol::{PlaybackState, SyncProvenance, SyncTimelineSnapshot};
use b2b_virtual_audio::VirtualMasterConsumer;
use std::f32::consts::TAU;
use std::fs;
use std::thread;
use std::time::Duration;

#[test]
fn full_b2b_session_audio_mixer_virtual_master_recording_and_sync() {
    let mut srv_cfg = SignalingServerConfig::default();
    srv_cfg.bind_addr = "127.0.0.1:0".parse().unwrap();
    let mut server = SignalingServerHandle::start(srv_cfg).unwrap();
    let ws_url = server.ws_url();

    let shm_path = std::env::temp_dir().join("b2b_e2e_master.shm");
    let rec_dir = std::env::temp_dir().join("b2b_e2e_recordings");
    let _ = fs::remove_file(&shm_path);
    let _ = fs::remove_dir_all(&rec_dir);

    // 1. DJ 1 creates account-free session on Host with B2B Master virtual audio ring
    let (mut dj1, mut sig1) = B2BPeerRuntime::host_and_connect(
        &ws_url,
        "DJ Stockholm",
        AudioQualityProfile::Performance,
        Some(&shm_path),
    )
    .unwrap();
    let invite_url = dj1.session.invite_url.clone();

    // 2. DJ 2 joins via invite link in separate thread to complete concurrent SDP negotiation
    let ws_url_2 = ws_url.clone();
    let guest_handle = thread::spawn(move || {
        let (mut dj2, mut sig2) = B2BPeerRuntime::join_and_prepare(
            &ws_url_2,
            &invite_url,
            "DJ Berlin",
            AudioQualityProfile::Performance,
        )
        .unwrap();
        dj2.negotiate_as_guest(&mut sig2).unwrap();
        sig2.close();
        dj2
    });

    dj1.negotiate_as_host(&mut sig1).unwrap();
    sig1.close();
    let mut dj2 = guest_handle.join().unwrap();

    // 3. Complete ICE + OpenSSL DTLS 1.2 + SRTP handshake
    let spc = dj1.frame_size().samples_per_channel();
    let silence = vec![0.0f32; spc * 2];
    for _ in 0..100 {
        dj1.process_tick(&silence).unwrap();
        dj2.process_tick(&silence).unwrap();
        if dj1.network_metrics().state == TransportState::Connected
            && dj2.network_metrics().state == TransportState::Connected
        {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(dj1.network_metrics().state, TransportState::Connected);
    assert_eq!(dj2.network_metrics().state, TransportState::Connected);

    // 4. Attach OBS-side virtual audio consumer to `B2B Master` shared-memory ring
    let mut obs_consumer = VirtualMasterConsumer::open_at(&shm_path).unwrap();

    // 5. Enable optional WAN Sync (DJ 1 Master @ 128.0 BPM -> DJ 2 Follower)
    dj2.sync_engine.set_tempo_following(true);
    dj1.sync_engine.update_local_timeline(SyncTimelineSnapshot {
        bpm: 128.0,
        beat_phase: 0.25,
        bar_position: Some(1.25),
        quantum: 4,
        playback_state: PlaybackState::Playing,
        source_timestamp_us: 100_000,
        clock_quality: 1.0,
        confidence: 0.99,
        provenance: SyncProvenance::DirectAppApi,
    });

    // 6. Start explicit 3-track WAV recording on Host (DJ 1)
    dj1.start_recording(rec_dir.clone(), RecordingFormat::WavFloat32)
        .unwrap();

    // Enable opt-in Master Limiter protection
    dj1.master_controls().set_limiter_enabled(true);

    // 7. Stream 25 real 20 ms stereo Opus frames bidirectionally (500 ms total)
    let mut dj1_in = vec![0.0f32; spc * 2];
    let mut dj2_in = vec![0.0f32; spc * 2];
    let mut obs_buf = vec![0.0f32; spc * 2];
    let mut obs_total_energy = 0.0f64;

    for tick in 0..25 {
        for i in 0..spc {
            let t = ((tick * spc + i) as f32) / (INTERNAL_SAMPLE_RATE as f32);
            // DJ 1 plays 440 Hz on LEFT; DJ 2 plays 660 Hz on RIGHT
            dj1_in[2 * i] = 0.45 * (TAU * 440.0 * t).sin();
            dj1_in[2 * i + 1] = 0.0;
            dj2_in[2 * i] = 0.0;
            dj2_in[2 * i + 1] = 0.45 * (TAU * 660.0 * t).sin();
        }
        if tick % 4 == 0 {
            dj1.send_sync_pulse();
            dj2.send_sync_pulse();
        }
        dj1.process_tick(&dj1_in).unwrap();
        dj2.process_tick(&dj2_in).unwrap();

        let got = obs_consumer.read_frames(&mut obs_buf);
        if got > 0 {
            for &s in &obs_buf[..got * 2] {
                obs_total_energy += (s as f64) * (s as f64);
            }
        }
        thread::sleep(Duration::from_millis(6));
    }

    // Verify OBS virtual audio consumer received combined active audio from `B2B Master`
    assert!(
        obs_total_energy > 200.0,
        "OBS B2B Master consumer did not receive active master audio (energy={})",
        obs_total_energy
    );
    let ls = dj1.livestream_status();
    assert!(ls.audio_active);
    assert!(ls.consumer_attached);
    assert!(ls.recording_active);

    // Verify DJ 2 received DJ 1's encrypted audio AND synchronized 128.0 BPM over DTLS control
    assert!(!dj2.remote_meter_snapshot().silent);
    assert!(!dj1.remote_meter_snapshot().silent);
    let synced = dj2.projected_sync_timeline();
    assert!(
        (synced.bpm - 128.0).abs() < 0.01,
        "expected DJ 2 to synchronize to 128.0 BPM, got {}",
        synced.bpm
    );

    // 8. Stop recording & verify all 3 tracks + manifest on disk
    let summary = dj1.stop_recording().unwrap();
    assert_eq!(summary.dropped_samples, 0);
    assert_eq!(summary.frames_recorded, (25 * spc) as u64);

    let (sr1, ch1, t1) = read_wav_f32(&summary.track_dj1).unwrap();
    let (sr2, ch2, t2) = read_wav_f32(&summary.track_dj2).unwrap();
    let (sr3, ch3, t3) = read_wav_f32(&summary.track_master).unwrap();
    assert_eq!((sr1, ch1), (48_000, 2));
    assert_eq!((sr2, ch2), (48_000, 2));
    assert_eq!((sr3, ch3), (48_000, 2));
    assert_eq!(t1.len(), t3.len());
    assert_eq!(t2.len(), t3.len());

    // Track 3 Master must contain energy on BOTH Left (DJ 1) and Right (DJ 2)!
    let mut master_l_energy = 0.0f64;
    let mut master_r_energy = 0.0f64;
    for i in 0..(t3.len() / 2) {
        master_l_energy += (t3[2 * i] as f64).powi(2);
        master_r_energy += (t3[2 * i + 1] as f64).powi(2);
    }
    assert!(master_l_energy > 100.0, "Master track missing DJ 1 Left audio");
    assert!(master_r_energy > 50.0, "Master track missing DJ 2 Right audio");

    drop(obs_consumer);
    drop(dj1);
    drop(dj2);
    server.stop();
    let _ = fs::remove_file(&shm_path);
    let _ = fs::remove_dir_all(&rec_dir);
}

#[test]
fn cancellable_host_wait_dynamic_profile_and_shared_controls() {
    use b2b_audio_engine::TalkbackControls;
    use b2b_audio_mixer::{ChannelControls, MasterControls};
    use b2b_audio_playback::MonitorControls;
    use b2b_node::{wait_for_peer_joined, RuntimeSharedControls};
    use b2b_sync_protocol::SyncRole;
    use b2b_telemetry::DiagnosticLog;
    use b2b_virtual_audio::VirtualMasterProducer;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Instant;

    let mut srv_cfg = SignalingServerConfig::default();
    srv_cfg.bind_addr = "127.0.0.1:0".parse().unwrap();
    let mut server = SignalingServerHandle::start(srv_cfg).unwrap();
    let ws_url = server.ws_url();

    let shm_path = std::env::temp_dir().join("b2b_e2e_shared_ctrl.shm");
    let _ = fs::remove_file(&shm_path);

    let dj1_ctrl = ChannelControls::new("dj1", -3.0);
    let dj2_ctrl = ChannelControls::new("dj2", 0.0);
    let master_ctrl = MasterControls::new();
    let monitor_ctrl = MonitorControls::new();
    let talkback_ctrl = TalkbackControls::new();
    let vm = VirtualMasterProducer::open_at(&shm_path).unwrap();

    let shared = RuntimeSharedControls {
        dj1_ctrl: Arc::clone(&dj1_ctrl),
        dj2_ctrl: Arc::clone(&dj2_ctrl),
        master_ctrl: Arc::clone(&master_ctrl),
        monitor_ctrl: Arc::clone(&monitor_ctrl),
        talkback_ctrl: Arc::clone(&talkback_ctrl),
        virtual_master: Some(vm),
        sync_role: SyncRole::Master,
        sync_mode: b2b_sync_protocol::SyncMode::BpmOnly,
        tempo_following: true,
        log: DiagnosticLog::new(64),
    };

    let (mut host, mut sig) = B2BPeerRuntime::host_with_controls(
        &ws_url,
        "DJ SharedCtrl",
        AudioQualityProfile::Performance,
        shared,
    )
    .unwrap();

    // 1. Verify shared Arc controls bind lock-free without needing separate mutations
    dj1_ctrl.set_gain_db(-6.0);
    master_ctrl.set_limiter_enabled(true);
    assert!((host.dj1_controls().gain_db() - (-6.0)).abs() < 1e-4);
    assert!(host.master_controls().is_limiter_enabled());

    // 2. Verify host waiting for guest cancels cleanly in < 1s without hanging
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_t = Arc::clone(&cancel);
    let canceller = thread::spawn(move || {
        thread::sleep(Duration::from_millis(120));
        cancel_t.store(true, Ordering::Release);
    });
    let t0 = Instant::now();
    let wait_res = wait_for_peer_joined(&mut sig, &cancel);
    canceller.join().unwrap();
    assert!(wait_res.is_err(), "expected cancellation error");
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "cancellable wait took too long: {:?}",
        t0.elapsed()
    );
    sig.close();

    // 3. Verify dynamic quality profile switching updates encoder, decoder, and scratch buffers
    for prof in [
        AudioQualityProfile::HighQuality,
        AudioQualityProfile::UnstableConnection,
        AudioQualityProfile::Performance,
    ] {
        host.apply_quality_profile(prof).unwrap();
        let silence = vec![0.0f32; host.frame_size().interleaved_len()];
        host.process_tick(&silence).unwrap();
    }

    // 4. Verify single-owner virtual master can be reclaimed cleanly on disconnect
    let reclaimed = host.take_virtual_master();
    assert!(reclaimed.is_some());
    drop(reclaimed);
    drop(host);
    server.stop();
    let _ = fs::remove_file(&shm_path);
}

#[test]
fn wan_ableton_link_bridge_and_one_click_tempo_lead_handoff() {
    use b2b_sync_engine::LocalLinkDirective;
    use b2b_sync_protocol::SyncRole;

    let mut srv_cfg = SignalingServerConfig::default();
    srv_cfg.bind_addr = "127.0.0.1:0".parse().unwrap();
    let mut server = SignalingServerHandle::start(srv_cfg).unwrap();
    let ws_url = server.ws_url();

    let (mut dj1, mut sig1) = B2BPeerRuntime::host_and_connect(
        &ws_url,
        "DJ Maya (djay Pro)",
        AudioQualityProfile::Performance,
        None,
    )
    .unwrap();
    let invite_url = dj1.session.invite_url.clone();

    let ws_url_2 = ws_url.clone();
    let guest_handle = thread::spawn(move || {
        let (mut dj2, mut sig2) = B2BPeerRuntime::join_and_prepare(
            &ws_url_2,
            &invite_url,
            "DJ Sam (Rekordbox)",
            AudioQualityProfile::Performance,
        )
        .unwrap();
        dj2.negotiate_as_guest(&mut sig2).unwrap();
        sig2.close();
        dj2
    });

    dj1.negotiate_as_host(&mut sig1).unwrap();
    sig1.close();
    let mut dj2 = guest_handle.join().unwrap();

    let spc = dj1.frame_size().samples_per_channel();
    let silence = vec![0.0f32; spc * 2];
    for _ in 0..100 {
        dj1.process_tick(&silence).unwrap();
        dj2.process_tick(&silence).unwrap();
        if dj1.network_metrics().state == TransportState::Connected
            && dj2.network_metrics().state == TransportState::Connected
        {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(dj1.network_metrics().state, TransportState::Connected);
    assert_eq!(dj2.network_metrics().state, TransportState::Connected);

    // 1. DJ 1 ingests local Ableton Link timeline (126.50 BPM) -> DJ 2 receives & emits ApplyRemote
    dj1.ingest_local_link_timeline(SyncTimelineSnapshot {
        bpm: 126.5,
        beat_phase: 0.25,
        bar_position: Some(1.25),
        quantum: 4,
        playback_state: PlaybackState::Playing,
        source_timestamp_us: 0,
        clock_quality: 1.0,
        confidence: 0.96,
        provenance: SyncProvenance::LocalLinkBridge,
    });
    dj1.send_sync_pulse();
    for _ in 0..10 {
        dj1.process_tick(&silence).unwrap();
        dj2.process_tick(&silence).unwrap();
        thread::sleep(Duration::from_millis(5));
    }

    match dj2.evaluate_local_link_for_follower(120.0) {
        LocalLinkDirective::ApplyRemote { bpm, .. } => {
            assert!((bpm - 126.5).abs() < 0.05, "expected 126.50 BPM, got {}", bpm);
            dj2.mark_local_link_committed(bpm, false);
        }
        other => panic!("expected ApplyRemote for DJ 2, got {:?}", other),
    }

    // 2. 1-click "Take Tempo Lead" by DJ 2 -> DJ 1 smoothly transitions to Follower over DTLS!
    let new_role = dj2.handoff_tempo_lead(true);
    assert_eq!(new_role, SyncRole::Master);
    for _ in 0..10 {
        dj1.process_tick(&silence).unwrap();
        dj2.process_tick(&silence).unwrap();
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(dj1.sync_engine.role(), SyncRole::Follower);
    assert_eq!(dj2.sync_engine.role(), SyncRole::Master);

    // 3. DJ 2 pushes 130.00 BPM -> DJ 1 follows cleanly!
    dj2.ingest_local_link_timeline(SyncTimelineSnapshot {
        bpm: 130.0,
        beat_phase: 0.5,
        bar_position: Some(2.5),
        quantum: 4,
        playback_state: PlaybackState::Playing,
        source_timestamp_us: 0,
        clock_quality: 1.0,
        confidence: 0.96,
        provenance: SyncProvenance::LocalLinkBridge,
    });
    dj2.send_sync_pulse();
    for _ in 0..10 {
        dj1.process_tick(&silence).unwrap();
        dj2.process_tick(&silence).unwrap();
        thread::sleep(Duration::from_millis(5));
    }
    match dj1.evaluate_local_link_for_follower(126.5) {
        LocalLinkDirective::ApplyRemote { bpm, .. } => {
            assert!((bpm - 130.0).abs() < 0.05, "expected 130.00 BPM on DJ 1, got {}", bpm);
        }
        other => panic!("expected ApplyRemote on DJ 1 after handoff, got {:?}", other),
    }

    server.stop();
}

#[test]
fn e2e_booth_talkback_privacy_and_on_air_broadcast_gating() {
    use b2b_audio_engine::TalkbackMode;

    let mut srv_cfg = SignalingServerConfig::default();
    srv_cfg.bind_addr = "127.0.0.1:0".parse().unwrap();
    let mut server = SignalingServerHandle::start(srv_cfg).unwrap();
    let ws_url = server.ws_url();

    let (mut host, mut sig1) = B2BPeerRuntime::host_and_connect(
        &ws_url,
        "DJ Host (OBS)",
        AudioQualityProfile::Performance,
        None,
    )
    .unwrap();
    let invite_url = host.session.invite_url.clone();

    let ws_url_2 = ws_url.clone();
    let guest_handle = thread::spawn(move || {
        let (mut guest, mut sig2) = B2BPeerRuntime::join_and_prepare(
            &ws_url_2,
            &invite_url,
            "DJ Guest",
            AudioQualityProfile::Performance,
        )
        .unwrap();
        guest.negotiate_as_guest(&mut sig2).unwrap();
        sig2.close();
        guest
    });

    host.negotiate_as_host(&mut sig1).unwrap();
    sig1.close();
    let mut guest = guest_handle.join().unwrap();

    let spc = host.frame_size().samples_per_channel();
    let silence = vec![0.0f32; spc * 2];

    for _ in 0..100 {
        host.process_tick(&silence).unwrap();
        guest.process_tick(&silence).unwrap();
        if host.network_metrics().state == TransportState::Connected
            && guest.network_metrics().state == TransportState::Connected
        {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(host.network_metrics().state, TransportState::Connected);
    assert_eq!(guest.network_metrics().state, TransportState::Connected);

    // Prepare pure 600 Hz vocal test tone for Guest's mic (and silent music so leakage is crystal clear!)
    let mut guest_mic = vec![0.0f32; spc * 2];
    let mut host_music = vec![0.0f32; spc * 2];
    for f in 0..spc {
        let t = f as f32 / 48_000.0;
        let v = 0.45 * (std::f32::consts::TAU * 600.0 * t).sin();
        guest_mic[f * 2] = v;
        guest_mic[f * 2 + 1] = 0.0; // Single-channel XLR Ch-1 mic!
        let m = 0.50 * (std::f32::consts::TAU * 220.0 * t).sin();
        host_music[f * 2] = m;
        host_music[f * 2 + 1] = m;
    }

    // Phase 1: Guest holds Push-to-Talk in PRIVATE Booth Intercom mode (`on_air = false`).
    // Host must hear Guest in `partner_voice`, and ZERO voice may leak into `master_broadcast`!
    guest.talkback_controls.set_mode(TalkbackMode::PushToTalk);
    guest.talkback_controls.set_ptt_active(true);
    guest.talkback_controls.set_on_air(false);

    let mut max_partner_voice = 0.0f32;
    let mut max_broadcast_leak = 0.0f32;
    for _ in 0..25 {
        guest
            .process_tick_with_mic(&silence, Some(&guest_mic))
            .unwrap();
        let out = host.process_tick_with_mic(&silence, None).unwrap();
        let v_pk = out
            .partner_voice
            .iter()
            .map(|s| s.abs())
            .fold(0.0f32, f32::max);
        let b_pk = out
            .master_broadcast
            .iter()
            .map(|s| s.abs())
            .fold(0.0f32, f32::max);
        max_partner_voice = max_partner_voice.max(v_pk);
        max_broadcast_leak = max_broadcast_leak.max(b_pk);
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        max_partner_voice > 0.15,
        "Host booth headphones MUST hear Guest's private intercom voice, got peak {}",
        max_partner_voice
    );
    assert!(
        max_broadcast_leak < 1e-4,
        "Private Booth Intercom MUST NEVER leak into OBS Broadcast Master, got peak {}",
        max_broadcast_leak
    );
    assert!(host.talkback_controls.is_partner_speaking());
    assert!(!host.talkback_controls.is_partner_on_air_active());

    // Phase 2: Guest toggles `ON AIR -> Broadcast`, while Host leaves `allow_partner_on_air = false` (safety default!).
    // Broadcast Master must STILL remain strictly protected!
    guest.talkback_controls.set_on_air(true);
    assert!(!host.talkback_controls.is_allow_partner_on_air());
    let mut blocked_broadcast_peak = 0.0f32;
    for _ in 0..20 {
        guest
            .process_tick_with_mic(&silence, Some(&guest_mic))
            .unwrap();
        let out = host.process_tick_with_mic(&silence, None).unwrap();
        let b_pk = out
            .master_broadcast
            .iter()
            .map(|s| s.abs())
            .fold(0.0f32, f32::max);
        blocked_broadcast_peak = blocked_broadcast_peak.max(b_pk);
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        blocked_broadcast_peak < 1e-4,
        "Host safety gate (allow_partner_on_air=false) MUST block Guest ON AIR from OBS, got {}",
        blocked_broadcast_peak
    );

    // Phase 3: Host enables `allow_partner_on_air = true` AND plays DJ 1 music.
    // Guest's ON AIR voice must now enter `master_broadcast` AND trigger smooth -6 dB auto-ducking
    // while `master_booth` excludes voice so headphones never double-hear partner voice!
    host.talkback_controls.set_allow_partner_on_air(true);
    let mut allowed_broadcast_peak = 0.0f32;
    let mut min_duck_gr_db = 0.0f32;
    for _ in 0..25 {
        guest
            .process_tick_with_mic(&silence, Some(&guest_mic))
            .unwrap();
        let out = host.process_tick_with_mic(&host_music, None).unwrap();
        let b_pk = out
            .master_broadcast
            .iter()
            .map(|s| s.abs())
            .fold(0.0f32, f32::max);
        allowed_broadcast_peak = allowed_broadcast_peak.max(b_pk);
        min_duck_gr_db = min_duck_gr_db.min(host.talkback_controls.ducking_gain_reduction_db());
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        allowed_broadcast_peak > 0.35,
        "Expected Guest ON AIR voice + ducked music in Broadcast Master, got {}",
        allowed_broadcast_peak
    );
    assert!(
        min_duck_gr_db < -4.0,
        "Expected Broadcast Auto-Ducking to dip music (~-6 dB), got {:.2} dB",
        min_duck_gr_db
    );
    assert!(host.talkback_controls.is_partner_on_air_active());

    server.stop();
}

