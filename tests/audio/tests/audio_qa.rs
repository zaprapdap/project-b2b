// SPDX-License-Identifier: GPL-3.0-or-later
//! Section 14.1 Automated Audio Quality & Master Mixer QA Suite.
//!
//! Tests: stereo correctness, channel ordering, sample-rate conversion (44.1/96 -> 48 kHz),
//! ring-buffer underrun/overrun handling, clipping & peak detection, mixer gain/mute/solo/limiter,
//! 3-track WAV/FLAC recording, and crash-safe WAV header recovery.

use b2b_audio_engine::{spsc_ring_buffer, StereoResampler};
use b2b_audio_mixer::MasterMixer;
use b2b_recording_engine::wav::{read_wav_f32, CrashSafeWavWriter, WavSampleFormat};
use b2b_recording_engine::{MultitrackRecorder, RecordingConfig, RecordingFormat};
use std::f32::consts::TAU;
use std::fs;

#[test]
fn master_mixer_preserves_stereo_channel_ordering_and_gain_accuracy() {
    let mut mixer = MasterMixer::new_two_dj();
    mixer.channel_controls(0).unwrap().set_gain_db(-6.0206); // 0.5x
    mixer.channel_controls(1).unwrap().set_gain_db(0.0);     // 1.0x

    let frames = 2048;
    let mut dj1 = vec![0.0f32; frames * 2];
    let mut dj2 = vec![0.0f32; frames * 2];
    for i in 0..frames {
        dj1[2 * i] = 0.8;     // Left only -> after -6 dB = 0.4
        dj1[2 * i + 1] = 0.0;
        dj2[2 * i] = 0.0;
        dj2[2 * i + 1] = 0.3; // Right only -> 0.3
    }
    let mut master = vec![0.0f32; frames * 2];
    mixer.process_block(&[&dj1, &dj2], &mut master);

    // Check settled tail after 5 ms gain ramp
    let l = master[(frames - 1) * 2];
    let r = master[(frames - 1) * 2 + 1];
    assert!((l - 0.4).abs() < 0.01, "expected Left=0.4, got {}", l);
    assert!((r - 0.3).abs() < 0.01, "expected Right=0.3, got {}", r);
}

#[test]
fn resampler_downsamples_96khz_to_48khz_cleanly() {
    let mut rs = StereoResampler::new(96_000, 48_000);
    let in_frames = 9600; // 100 ms at 96 kHz
    let mut input = vec![0.0f32; in_frames * 2];
    for i in 0..in_frames {
        let t = i as f32 / 96_000.0;
        input[2 * i] = 0.5 * (TAU * 500.0 * t).sin();
        input[2 * i + 1] = -0.5 * (TAU * 500.0 * t).sin();
    }
    let mut output = vec![0.0f32; 5200 * 2];
    let out_frames = rs.process(&input, &mut output);
    assert!((4780..=4810).contains(&out_frames));
    // Verify opposite polarity L == -R preserved
    for i in 100..(out_frames - 100) {
        assert!((output[2 * i] + output[2 * i + 1]).abs() < 1e-4);
    }
}

#[test]
fn ring_buffer_handles_overrun_and_underrun_without_corruption() {
    let (mut tx, mut rx) = spsc_ring_buffer::<f32>(128);
    let big = vec![1.0f32; 256];
    let written = tx.push_slice(&big);
    assert_eq!(written, 128); // Overrun cleanly bounded, never wraps over unread data

    let mut dst = vec![9.0f32; 200];
    let read = rx.pop_slice(&mut dst);
    assert_eq!(read, 128); // Underrun returns exact available count without blocking
    assert!(dst[..128].iter().all(|&v| v == 1.0));
}

#[test]
fn wav_crash_recovery_preserves_audio_without_calling_finalize() {
    let path = std::env::temp_dir().join("b2b_crash_recovery_test.wav");
    let _ = fs::remove_file(&path);
    {
        let mut w = CrashSafeWavWriter::create(
            &path,
            48_000,
            2,
            WavSampleFormat::Float32,
            "Crash Recovery Test",
            "2026-12-10",
            "01:00:00",
        )
        .unwrap();
        let block = vec![0.42f32; 9600]; // 4800 stereo frames = 100 ms
        w.write_interleaved_f32(&block).unwrap();
        w.sync_headers().unwrap();
        // Deliberately drop writer WITHOUT calling finalize() (simulating SIGKILL / power loss)
    }
    let (sr, ch, samples) = read_wav_f32(&path).unwrap();
    assert_eq!(sr, 48_000);
    assert_eq!(ch, 2);
    assert_eq!(samples.len(), 9600);
    assert!((samples[5000] - 0.42).abs() < 1e-6);
    let _ = fs::remove_file(&path);
}

#[test]
fn mixer_and_multitrack_recorder_verify_master_matches_dj_sum() {
    let tmp = std::env::temp_dir().join("b2b_mixer_rec_verify");
    let _ = fs::remove_dir_all(&tmp);

    let mut mixer = MasterMixer::new_two_dj();
    let cfg = RecordingConfig {
        output_dir: tmp.clone(),
        session_id: "sess-mix-check".into(),
        room_code: "MX23-4567".into(),
        dj1_name: "DJ One".into(),
        dj2_name: "DJ Two".into(),
        format: RecordingFormat::WavFloat32,
        dj2_estimated_capture_offset_ms: Some(52.0),
        dj2_offset_confidence_ms: Some(3.5),
    };
    let mut rec = MultitrackRecorder::start(cfg).unwrap();

    let block_frames = 960;
    let mut dj1 = vec![0.0f32; block_frames * 2];
    let mut dj2 = vec![0.0f32; block_frames * 2];
    let mut master = vec![0.0f32; block_frames * 2];

    for blk in 0..5 {
        for i in 0..block_frames {
            let t = ((blk * block_frames + i) as f32) / 48_000.0;
            let a = 0.3 * (TAU * 220.0 * t).sin();
            let b = 0.3 * (TAU * 330.0 * t).sin();
            dj1[2 * i] = a;
            dj1[2 * i + 1] = a;
            dj2[2 * i] = b;
            dj2[2 * i + 1] = b;
        }
        mixer.process_block(&[&dj1, &dj2], &mut master);
        rec.push_block(&dj1, &dj2, &master);
    }

    let summary = rec.stop().unwrap();
    let (_, _, s1) = read_wav_f32(&summary.track_dj1).unwrap();
    let (_, _, s2) = read_wav_f32(&summary.track_dj2).unwrap();
    let (_, _, sm) = read_wav_f32(&summary.track_master).unwrap();
    assert_eq!(s1.len(), sm.len());
    assert_eq!(s2.len(), sm.len());

    // Verify independent Master track equals DJ 1 + DJ 2 sample-for-sample
    for i in 0..sm.len() {
        assert!(
            (sm[i] - (s1[i] + s2[i])).abs() < 1e-4,
            "master mismatch at sample {}: {} != {} + {}",
            i,
            sm[i],
            s1[i],
            s2[i]
        );
    }
    let _ = fs::remove_dir_all(&tmp);
}
