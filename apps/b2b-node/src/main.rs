// SPDX-License-Identifier: GPL-3.0-or-later
//! B2B Connect Headless Node / Two-Computer CLI Proof-of-Concept Runner.
//!
//! Usage:
//!   b2b-node devices
//!   b2b-node host [--signaling wss://HOST/ws] --dj "DJ Stockholm" [--input default] [--output default] [--record-dir ./recordings]
//!   b2b-node join [--signaling wss://HOST/ws] --room ABCD-EFGH --dj "DJ Berlin" [--input default] [--output default]

use b2b_audio_capture::{enumerate_input_devices, CaptureConfig, CaptureStreamHandle};
use b2b_audio_codec::opus_version;
use b2b_audio_engine::spsc_ring_buffer;
use b2b_audio_playback::{enumerate_output_devices, open_playback_sink, PlaybackStreamHandle};
use b2b_audio_protocol::{AudioQualityProfile, INTERNAL_SAMPLE_RATE};
use b2b_dj_integrations::dj_compatibility_matrix;
use b2b_network_engine::TransportState;
use b2b_node::{default_signaling_url, B2BPeerRuntime};
use b2b_recording_engine::RecordingFormat;
use std::env;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        print_usage();
        return;
    }

    match args[1].as_str() {
        "devices" => {
            println!("B2B Connect Audio & Codec Inventory");
            println!(
                "Opus Codec: {}",
                opus_version().unwrap_or_else(|e| e.to_string())
            );
            println!("\nInput / Capture Devices:");
            for d in enumerate_input_devices() {
                println!(
                    "  - id='{}' [{}] {} ({:?}, {}ch @ {} Hz){}",
                    d.id,
                    d.host_api,
                    d.name,
                    d.kind,
                    d.channels,
                    d.default_sample_rate,
                    if d.is_b2b_master { " [B2B MASTER]" } else { "" }
                );
            }
            println!("\nOutput / Monitoring Devices:");
            for d in enumerate_output_devices() {
                println!(
                    "  - id='{}' [{}] {} ({}ch @ {} Hz)",
                    d.id, d.host_api, d.name, d.channels, d.default_sample_rate
                );
            }
            println!("\nDJ Software Sync Compatibility Matrix:");
            for c in dj_compatibility_matrix() {
                println!(
                    "  - {}: audio={} direct_bpm={} link_local={} midi_clock={} | {}",
                    c.display_name,
                    c.universal_audio_supported,
                    c.direct_bpm_api,
                    c.supports_ableton_link_local,
                    c.supports_midi_clock,
                    c.honest_notes
                );
            }
        }
        "host" => {
            let sig_url = flag_val(&args, "--signaling").unwrap_or_else(default_signaling_url);
            let dj_name = flag_val(&args, "--dj").unwrap_or_else(|| "DJ Host".into());
            let rec_dir = flag_val(&args, "--record-dir");
            let input_id = flag_val(&args, "--input");
            let output_id = flag_val(&args, "--output");
            let max_ticks: u64 = flag_val(&args, "--ticks")
                .and_then(|s| s.parse().ok())
                .unwrap_or(1000);
            let profile = flag_val(&args, "--profile")
                .and_then(|s| AudioQualityProfile::from_str_name(&s))
                .unwrap_or(AudioQualityProfile::Performance);

            let (mut rt, mut sig) =
                B2BPeerRuntime::host_and_connect(&sig_url, &dj_name, profile, None)
                    .expect("failed to host B2B session");
            println!("Room Code:  {}", rt.session.room_code);
            println!("Invite URL: {}", rt.session.invite_url);
            println!("Waiting for DJ 2 to join...");

            rt.negotiate_as_host(&mut sig)
                .expect("SDP negotiation failed");
            if let Some(dir) = rec_dir {
                rt.start_recording(PathBuf::from(dir), RecordingFormat::WavFloat32)
                    .expect("failed to start recording");
                println!("Multitrack 3-stream WAV recording ACTIVE.");
            }
            run_session_loop(&mut rt, input_id.as_deref(), output_id.as_deref(), max_ticks);
            if rt.recorder.is_some() {
                if let Ok(sum) = rt.stop_recording() {
                    println!("Saved 3-track recording to {}", sum.session_dir.display());
                }
            }
        }
        "join" => {
            let sig_url = flag_val(&args, "--signaling").unwrap_or_else(default_signaling_url);
            let room = flag_val(&args, "--room").expect("missing --room XXXX-XXXX");
            let dj_name = flag_val(&args, "--dj").unwrap_or_else(|| "DJ Guest".into());
            let input_id = flag_val(&args, "--input");
            let output_id = flag_val(&args, "--output");
            let max_ticks: u64 = flag_val(&args, "--ticks")
                .and_then(|s| s.parse().ok())
                .unwrap_or(1000);
            let profile = flag_val(&args, "--profile")
                .and_then(|s| AudioQualityProfile::from_str_name(&s))
                .unwrap_or(AudioQualityProfile::Performance);

            let (mut rt, mut sig) =
                B2BPeerRuntime::join_and_prepare(&sig_url, &room, &dj_name, profile)
                    .expect("failed to join B2B session");
            println!(
                "Joined Room {} — negotiating encrypted DTLS-SRTP session...",
                rt.session.room_code
            );
            rt.negotiate_as_guest(&mut sig)
                .expect("SDP negotiation failed");
            run_session_loop(&mut rt, input_id.as_deref(), output_id.as_deref(), max_ticks);
        }
        _ => print_usage(),
    }
}

fn run_session_loop(
    rt: &mut B2BPeerRuntime,
    input_id: Option<&str>,
    output_id: Option<&str>,
    max_ticks: u64,
) {
    let mut capture_pair = if let Some(dev_id) = input_id {
        let (tx, rx) = spsc_ring_buffer::<f32>(16_384);
        let cfg = CaptureConfig {
            device_id: dev_id.to_string(),
            prefer_loopback: dev_id.starts_with("loopback:"),
            ..CaptureConfig::default()
        };
        match CaptureStreamHandle::open_and_spawn(cfg, tx) {
            Ok(h) => {
                println!("Live OS audio capture opened on '{}'", dev_id);
                Some((h, rx))
            }
            Err(e) => {
                eprintln!(
                    "Warning: could not open audio capture '{}' ({}); streaming silence.",
                    dev_id, e
                );
                None
            }
        }
    } else {
        None
    };

    let mut playback_pair = if let Some(dev_id) = output_id {
        let (tx, rx) = spsc_ring_buffer::<f32>(16_384);
        match open_playback_sink(dev_id, INTERNAL_SAMPLE_RATE) {
            Ok(sink) => {
                let handle =
                    PlaybackStreamHandle::spawn(sink, rx, Arc::clone(&rt.monitor_controls));
                println!("Live OS audio monitor opened on '{}'", dev_id);
                Some((handle, tx))
            }
            Err(e) => {
                eprintln!(
                    "Warning: could not open audio playback '{}' ({}); local monitoring muted.",
                    dev_id, e
                );
                None
            }
        }
    } else {
        None
    };

    let mut local_buf = vec![0.0f32; rt.frame_size().interleaved_len()];
    let mut next_tick = Instant::now();

    for tick in 0..max_ticks {
        let expected_len = rt.frame_size().interleaved_len();
        if local_buf.len() != expected_len {
            local_buf.resize(expected_len, 0.0);
        }

        if let Some((_, ref mut cap_rx)) = capture_pair {
            let got = cap_rx.pop_slice(&mut local_buf);
            if got < local_buf.len() {
                local_buf[got..].fill(0.0);
            }
        } else {
            local_buf.fill(0.0);
        }

        if let Ok((remote_pcm, _master_pcm)) = rt.process_tick(&local_buf) {
            if let Some((_, ref mut pb_tx)) = playback_pair {
                let _ = pb_tx.push_slice(remote_pcm);
            }
        }

        if tick % 25 == 0 {
            rt.send_sync_pulse();
        }
        if tick % 50 == 0 {
            let m = rt.network_metrics();
            let ls = rt.livestream_status();
            println!(
                "[tick {:04}] state={:?} conn={} rtt={:?}ms tx={} rx={} master={}",
                tick,
                m.state,
                m.connection_type.as_str(),
                m.rtt_ms,
                m.packets_sent,
                m.packets_received,
                ls.state_label
            );
            if m.state == TransportState::Failed {
                break;
            }
        }

        let frame_dur = Duration::from_secs_f32(rt.frame_size().duration_ms() / 1000.0);
        next_tick += frame_dur;
        let now = Instant::now();
        if now < next_tick {
            thread::sleep(next_tick - now);
        } else if now.duration_since(next_tick) > Duration::from_millis(100) {
            next_tick = now;
        }
    }

    if let Some((mut h, _)) = capture_pair {
        h.stop();
    }
    if let Some((mut h, _)) = playback_pair {
        h.stop();
    }
}

fn flag_val(args: &[String], flag: &str) -> Option<String> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].clone())
}

fn print_usage() {
    println!("B2B Connect Headless Node (GPL-3.0-or-later)");
    println!("Commands:");
    println!("  b2b-node devices");
    println!("  b2b-node host [--signaling wss://HOST/ws] --dj NAME [--input ID] [--output ID] [--profile performance|high_quality|unstable_connection] [--record-dir DIR] [--ticks N]");
    println!("  b2b-node join [--signaling wss://HOST/ws] --room XXXX-XXXX --dj NAME [--input ID] [--output ID] [--ticks N]");
}
