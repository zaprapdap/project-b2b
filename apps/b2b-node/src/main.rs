// SPDX-License-Identifier: GPL-3.0-or-later
//! B2B Connect Headless Node / Two-Computer CLI Proof-of-Concept Runner.
//!
//! Usage:
//!   b2b-node devices
//!   b2b-node host --signaling ws://127.0.0.1:8787/ws --dj "DJ Stockholm" [--record-dir ./recordings]
//!   b2b-node join --signaling ws://127.0.0.1:8787/ws --room ABCD-EFGH --dj "DJ Berlin"

use b2b_audio_capture::enumerate_input_devices;
use b2b_audio_codec::opus_version;
use b2b_audio_playback::enumerate_output_devices;
use b2b_audio_protocol::AudioQualityProfile;
use b2b_dj_integrations::dj_compatibility_matrix;
use b2b_network_engine::TransportState;
use b2b_node::B2BPeerRuntime;
use b2b_recording_engine::RecordingFormat;
use std::env;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        print_usage();
        return;
    }

    match args[1].as_str() {
        "devices" => {
            println!("B2B Connect Audio & Codec Inventory");
            println!("Opus Codec: {}", opus_version().unwrap_or_else(|e| e.to_string()));
            println!("\nInput / Capture Devices:");
            for d in enumerate_input_devices() {
                println!(
                    "  - [{}] {} ({:?}, {}ch @ {} Hz){}",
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
                    "  - [{}] {} ({}ch @ {} Hz)",
                    d.host_api, d.name, d.channels, d.default_sample_rate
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
            let sig_url = flag_val(&args, "--signaling").unwrap_or_else(|| "ws://127.0.0.1:8787/ws".into());
            let dj_name = flag_val(&args, "--dj").unwrap_or_else(|| "DJ Host".into());
            let rec_dir = flag_val(&args, "--record-dir");
            let profile = flag_val(&args, "--profile")
                .and_then(|s| AudioQualityProfile::from_str_name(&s))
                .unwrap_or(AudioQualityProfile::Performance);

            let (mut rt, mut sig) =
                B2BPeerRuntime::host_and_connect(&sig_url, &dj_name, profile, None)
                    .expect("failed to host B2B session");
            println!("Room Code:  {}", rt.session.room_code);
            println!("Invite URL: {}", rt.session.invite_url);
            println!("Waiting for DJ 2 to join...");

            rt.negotiate_as_host(&mut sig).expect("SDP negotiation failed");
            if let Some(dir) = rec_dir {
                rt.start_recording(PathBuf::from(dir), RecordingFormat::WavFloat32)
                    .expect("failed to start recording");
                println!("Multitrack 3-stream WAV recording ACTIVE.");
            }
            run_session_loop(&mut rt, 1000);
            if rt.recorder.is_some() {
                if let Ok(sum) = rt.stop_recording() {
                    println!("Saved 3-track recording to {}", sum.session_dir.display());
                }
            }
        }
        "join" => {
            let sig_url = flag_val(&args, "--signaling").unwrap_or_else(|| "ws://127.0.0.1:8787/ws".into());
            let room = flag_val(&args, "--room").expect("missing --room XXXX-XXXX");
            let dj_name = flag_val(&args, "--dj").unwrap_or_else(|| "DJ Guest".into());
            let profile = flag_val(&args, "--profile")
                .and_then(|s| AudioQualityProfile::from_str_name(&s))
                .unwrap_or(AudioQualityProfile::Performance);

            let (mut rt, mut sig) =
                B2BPeerRuntime::join_and_prepare(&sig_url, &room, &dj_name, profile)
                    .expect("failed to join B2B session");
            println!("Joined Room {} — negotiating encrypted DTLS-SRTP session...", rt.session.room_code);
            rt.negotiate_as_guest(&mut sig).expect("SDP negotiation failed");
            run_session_loop(&mut rt, 1000);
        }
        _ => print_usage(),
    }
}

fn run_session_loop(rt: &mut B2BPeerRuntime, max_ticks: u64) {
    let silence = vec![0.0f32; rt.frame_size().interleaved_len()];
    for tick in 0..max_ticks {
        let _ = rt.process_tick(&silence);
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
        thread::sleep(Duration::from_millis(20));
    }
}

fn flag_val(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

fn print_usage() {
    println!("B2B Connect Headless Node (GPL-3.0-or-later)");
    println!("Commands:");
    println!("  b2b-node devices");
    println!("  b2b-node host --signaling ws://HOST:8787/ws --dj NAME [--profile performance|high_quality|unstable_connection] [--record-dir DIR]");
    println!("  b2b-node join --signaling ws://HOST:8787/ws --room XXXX-XXXX --dj NAME");
}
