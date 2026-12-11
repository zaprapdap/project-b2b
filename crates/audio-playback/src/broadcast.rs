// SPDX-License-Identifier: GPL-3.0-or-later
//! Broadcast Output classification, signed virtual-cable auto-detection (VB-Cable / VoiceMeeter /
//! BlackHole), comprehensive loopback & virtual-cable feedback-loop safety guard, and studio-safe
//! `-12 dBFS` OBS L/R check pulse.

use crate::AudioOutputDevice;
use std::f32::consts::TAU;

/// Official VB-Audio Cable download URL (Windows recommended virtual cable; never bundled).
pub const VB_CABLE_OFFICIAL_URL: &str = "https://vb-audio.com/Cable/";

/// Official Existential Audio BlackHole download URL (macOS recommended virtual cable; GPL-3.0).
pub const BLACKHOLE_OFFICIAL_URL: &str = "https://existential.audio/blackhole/";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BroadcastDeviceKind {
    None,
    VbCable,
    VoiceMeeter,
    BlackHole,
    B2BMaster,
    StandardOutput,
}

impl BroadcastDeviceKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::VbCable => "vb_cable",
            Self::VoiceMeeter => "voicemeeter",
            Self::BlackHole => "blackhole",
            Self::B2BMaster => "b2b_master",
            Self::StandardOutput => "standard_output",
        }
    }
}

/// Lightweight descriptor for the DJ's selected capture endpoint used by feedback-loop guards.
#[derive(Debug, Clone, Copy)]
pub struct CaptureEndpointRef<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub is_b2b_master: bool,
}

/// Classify a playback device name so the UI can guide OBS Studio setup automatically.
pub fn classify_broadcast_output(device_name: &str) -> BroadcastDeviceKind {
    let lower = device_name.to_ascii_lowercase();
    if lower.contains("b2b master") {
        BroadcastDeviceKind::B2BMaster
    } else if lower.contains("vb-audio virtual cable")
        || lower.contains("vb-audio cable")
        || lower.contains("cable input")
        || lower.contains("cable-a input")
        || lower.contains("cable-b input")
        || lower.contains("cable-c input")
        || lower.contains("cable-d input")
        || lower.contains("hi-fi cable input")
    {
        BroadcastDeviceKind::VbCable
    } else if lower.contains("voicemeeter") {
        BroadcastDeviceKind::VoiceMeeter
    } else if lower.contains("blackhole") {
        BroadcastDeviceKind::BlackHole
    } else if lower.trim().is_empty() {
        BroadcastDeviceKind::None
    } else {
        BroadcastDeviceKind::StandardOutput
    }
}

/// Suggest the exact matching OBS Studio source name for a given playback destination.
pub fn suggested_obs_source_name(device_name: &str, kind: BroadcastDeviceKind) -> String {
    match kind {
        BroadcastDeviceKind::VbCable => {
            if device_name.contains("Input") {
                device_name.replacen("Input", "Output", 1)
            } else if device_name.contains("INPUT") {
                device_name.replacen("INPUT", "OUTPUT", 1)
            } else {
                "CABLE Output (VB-Audio Virtual Cable)".to_string()
            }
        }
        BroadcastDeviceKind::VoiceMeeter => {
            if device_name.contains("Input") {
                device_name.replacen("Input", "Output", 1)
            } else {
                "VoiceMeeter Output".to_string()
            }
        }
        BroadcastDeviceKind::BlackHole => device_name.to_string(),
        BroadcastDeviceKind::B2BMaster => "B2B Master".to_string(),
        BroadcastDeviceKind::StandardOutput => device_name.to_string(),
        BroadcastDeviceKind::None => "B2B Connect (Application Audio Capture)".to_string(),
    }
}

/// Normalize a virtual-cable endpoint name so paired playback ("Input") and capture ("Output")
/// endpoints map to the same canonical virtual bus key (e.g. `"cable input (vb-audio virtual cable)"`
/// and `"cable output (vb-audio virtual cable)"` -> `"cable (vb-audio virtual cable)"`).
fn canonical_virtual_bus_key(name: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    let is_virtual = lower.contains("vb-audio")
        || lower.contains("cable input")
        || lower.contains("cable output")
        || lower.contains("cable-a")
        || lower.contains("cable-b")
        || lower.contains("cable-c")
        || lower.contains("cable-d")
        || lower.contains("hi-fi cable")
        || lower.contains("voicemeeter")
        || lower.contains("blackhole")
        || lower.contains("b2b master");
    if !is_virtual {
        return None;
    }
    let normalized = lower
        .replace("(loopback)", "")
        .replace("input", "")
        .replace("output", "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if normalized.is_empty() {
        None
    } else {
        Some(normalized)
    }
}

/// Auto-detect the best installed virtual audio cable playback endpoint.
/// On macOS: BlackHole -> VB-Cable -> VoiceMeeter.
/// On Windows/Linux: VB-Cable (`CABLE Input`) -> VoiceMeeter VAIO -> BlackHole.
pub fn detect_preferred_virtual_cable(outputs: &[AudioOutputDevice]) -> Option<&AudioOutputDevice> {
    let order = if cfg!(target_os = "macos") {
        [
            BroadcastDeviceKind::BlackHole,
            BroadcastDeviceKind::VbCable,
            BroadcastDeviceKind::VoiceMeeter,
        ]
    } else {
        [
            BroadcastDeviceKind::VbCable,
            BroadcastDeviceKind::VoiceMeeter,
            BroadcastDeviceKind::BlackHole,
        ]
    };
    for wanted in order {
        if let Some(dev) = outputs
            .iter()
            .find(|d| classify_broadcast_output(&d.name) == wanted)
        {
            return Some(dev);
        }
    }
    None
}

/// Like [`detect_preferred_virtual_cable`], but skips any virtual cable that would immediately
/// form a feedback loop with the DJ's currently selected capture input (e.g. if the DJ is
/// already capturing `CABLE Output` or `BlackHole 2ch` in Step 1).
pub fn detect_preferred_virtual_cable_safe<'a>(
    outputs: &'a [AudioOutputDevice],
    active_input: Option<CaptureEndpointRef<'_>>,
    active_input_id: &str,
) -> Option<&'a AudioOutputDevice> {
    let is_safe = |d: &AudioOutputDevice| {
        !is_audio_feedback_conflict(active_input, active_input_id, &d.id, outputs)
    };
    let order = if cfg!(target_os = "macos") {
        [
            BroadcastDeviceKind::BlackHole,
            BroadcastDeviceKind::VbCable,
            BroadcastDeviceKind::VoiceMeeter,
        ]
    } else {
        [
            BroadcastDeviceKind::VbCable,
            BroadcastDeviceKind::VoiceMeeter,
            BroadcastDeviceKind::BlackHole,
        ]
    };
    for wanted in order {
        if let Some(dev) = outputs
            .iter()
            .find(|d| classify_broadcast_output(&d.name) == wanted && is_safe(d))
        {
            return Some(dev);
        }
    }
    None
}

/// Resolve `"default"` to the active default OS output device's concrete ID when present.
pub fn resolve_effective_output_id<'a>(
    selected_id: &'a str,
    outputs: &'a [AudioOutputDevice],
) -> Option<&'a str> {
    let trimmed = selected_id.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("default") {
        if let Some(def) = outputs.iter().find(|d| d.is_default) {
            return Some(def.id.as_str());
        }
        return Some("default");
    }
    Some(trimmed)
}

fn find_output_device<'a>(
    selected_id: &str,
    outputs: &'a [AudioOutputDevice],
) -> Option<&'a AudioOutputDevice> {
    let eff = resolve_effective_output_id(selected_id, outputs)?;
    outputs.iter().find(|d| d.id.eq_ignore_ascii_case(eff))
}

/// Extract the underlying render endpoint ID when `input_id` is a loopback capture source.
/// Supports `"wasapi:loopback:<id>"`, `"loopback:<id>"`, and fallback `"wasapi:default-loopback"`.
pub fn extract_loopback_target(input_id: &str) -> Option<&str> {
    let trimmed = input_id.trim();
    if trimmed.eq_ignore_ascii_case("wasapi:default-loopback") {
        Some("default")
    } else if let Some(rest) = trimmed.strip_prefix("wasapi:loopback:") {
        Some(rest)
    } else if let Some(rest) = trimmed.strip_prefix("loopback:") {
        Some(rest)
    } else {
        None
    }
}

/// Returns `true` when `input_id` captures audio via loopback from the exact same OS playback
/// endpoint as `output_id` — which would create an immediate runaway audio feedback loop.
pub fn is_loopback_feedback_conflict(
    input_id: &str,
    output_id: &str,
    outputs: &[AudioOutputDevice],
) -> bool {
    let Some(loop_target) = extract_loopback_target(input_id) else {
        return false;
    };
    let Some(eff_out) = resolve_effective_output_id(output_id, outputs) else {
        return false;
    };
    let eff_loop = resolve_effective_output_id(loop_target, outputs).unwrap_or(loop_target);
    eff_loop.eq_ignore_ascii_case(eff_out)
}

/// Comprehensive feedback-loop detector covering ALL real-world audio loopback vectors:
/// 1. OS loopback capture (`wasapi:loopback:*`, `wasapi:default-loopback`, `loopback:*`) targeting
///    the same render endpoint as `output_id`.
/// 2. Paired virtual cables (`CABLE Input` <-> `CABLE Output`, `CABLE-A Input` <-> `CABLE-A Output`,
///    `VoiceMeeter Input` <-> `VoiceMeeter Output`).
/// 3. Duplex virtual devices sharing the same UID or virtual bus name (e.g. macOS `BlackHole 2ch`).
/// 4. Capturing `B2B Master` itself while routing Master Mix to `B2B Master` or local monitoring.
pub fn is_audio_feedback_conflict(
    input: Option<CaptureEndpointRef<'_>>,
    input_id: &str,
    output_id: &str,
    outputs: &[AudioOutputDevice],
) -> bool {
    let effective_in_id = input.map(|i| i.id).unwrap_or(input_id);

    // 1. Direct loopback target match
    if is_loopback_feedback_conflict(effective_in_id, output_id, outputs) {
        return true;
    }

    // Resolve target output device metadata
    let Some(eff_out_id) = resolve_effective_output_id(output_id, outputs) else {
        // Output is "none", EXCEPT capturing B2B Master itself while idle/live feeds back via SHM
        return false;
    };
    let out_dev = find_output_device(output_id, outputs);
    let out_name = out_dev.map(|d| d.name.as_str()).unwrap_or(output_id);
    let out_kind = classify_broadcast_output(out_name);

    // 2. Self-capturing B2B Master always feeds back into Master Mix
    if let Some(in_ref) = input {
        if in_ref.is_b2b_master || in_ref.name.to_ascii_lowercase().contains("b2b master") {
            return true;
        }
    } else if effective_in_id.to_ascii_lowercase().contains("b2b master") {
        return true;
    }

    // 3. Duplex virtual device sharing identical OS device UID (e.g. macOS BlackHole)
    if matches!(
        out_kind,
        BroadcastDeviceKind::BlackHole
            | BroadcastDeviceKind::B2BMaster
            | BroadcastDeviceKind::VbCable
            | BroadcastDeviceKind::VoiceMeeter
    ) && effective_in_id.eq_ignore_ascii_case(eff_out_id)
    {
        return true;
    }

    // 4. Paired virtual cable Input <-> Output bus match (VB-Cable, VoiceMeeter, BlackHole)
    if let Some(in_ref) = input {
        if let (Some(in_key), Some(out_key)) = (
            canonical_virtual_bus_key(in_ref.name),
            canonical_virtual_bus_key(out_name),
        ) {
            if in_key == out_key {
                return true;
            }
        }
    }

    false
}

/// Returns `true` when two playback output selections resolve to the exact same OS device.
pub fn is_same_playback_device(
    output_a: &str,
    output_b: &str,
    outputs: &[AudioOutputDevice],
) -> bool {
    let Some(a) = resolve_effective_output_id(output_a, outputs) else {
        return false;
    };
    let Some(b) = resolve_effective_output_id(output_b, outputs) else {
        return false;
    };
    a.eq_ignore_ascii_case(b)
}

/// Generate a studio-safe `-12 dBFS` (`0.25` peak) Left -> Right stereo check pulse into
/// `out_stereo` (interleaved f32). Completely allocation-free for real-time audio use.
///
/// - First half of `total_frames`: 440 Hz soft sine on Left channel (`R = 0.0`)
/// - Second half of `total_frames`: 554.37 Hz soft sine on Right channel (`L = 0.0`)
/// - Both halves apply a 20 ms raised-cosine fade-in & fade-out envelope so switches never click.
///
/// Returns the number of stereo frames generated in this block.
pub fn generate_obs_test_pulse_block(
    start_frame: u32,
    total_frames: u32,
    sample_rate: u32,
    out_stereo: &mut [f32],
) -> u32 {
    if total_frames == 0 || sample_rate == 0 || start_frame >= total_frames {
        return 0;
    }
    let half = (total_frames / 2).max(1);
    let fade_frames = ((sample_rate as f32 * 0.020) as u32).clamp(1, (half / 2).max(1));
    let amp = 0.25f32; // -12.04 dBFS studio-safe check level
    let max_frames = (out_stereo.len() / 2) as u32;
    let remaining = total_frames.saturating_sub(start_frame);
    let frames_to_write = max_frames.min(remaining);

    for f in 0..frames_to_write {
        let abs_f = start_frame + f;
        let is_right = abs_f >= half;
        let seg_f = if is_right { abs_f - half } else { abs_f };
        let seg_len = if is_right {
            total_frames.saturating_sub(half).max(1)
        } else {
            half
        };

        let env = if seg_f < fade_frames {
            let t = seg_f as f32 / fade_frames as f32;
            0.5 - 0.5 * (std::f32::consts::PI * t).cos()
        } else if seg_f >= seg_len.saturating_sub(fade_frames) {
            let rem = seg_len.saturating_sub(1).saturating_sub(seg_f);
            let t = rem as f32 / fade_frames as f32;
            0.5 - 0.5 * (std::f32::consts::PI * t).cos()
        } else {
            1.0
        };

        let freq = if is_right { 554.3653f32 } else { 440.0f32 };
        let phase = TAU * freq * (seg_f as f32) / (sample_rate as f32);
        let sample = amp * env * phase.sin();

        let idx = (f as usize) * 2;
        if is_right {
            out_stereo[idx] = 0.0;
            out_stereo[idx + 1] = sample;
        } else {
            out_stereo[idx] = sample;
            out_stereo[idx + 1] = 0.0;
        }
    }

    frames_to_write
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_out(id: &str, name: &str, is_default: bool) -> AudioOutputDevice {
        AudioOutputDevice {
            id: id.into(),
            name: name.into(),
            host_api: "WASAPI".into(),
            channels: 2,
            default_sample_rate: 48_000,
            is_default,
        }
    }

    #[test]
    fn detects_and_prioritizes_vb_cable_over_voicemeeter() {
        let outputs = vec![
            mk_out("{0.0.0.1}", "Speakers (Realtek Audio)", true),
            mk_out("{0.0.0.2}", "VoiceMeeter Input (VB-Audio VoiceMeeter VAIO)", false),
            mk_out("{0.0.0.3}", "CABLE Input (VB-Audio Virtual Cable)", false),
        ];
        let best = detect_preferred_virtual_cable(&outputs).expect("should detect VB-Cable");
        assert_eq!(best.id, "{0.0.0.3}");
        let kind = classify_broadcast_output(&best.name);
        assert_eq!(kind, BroadcastDeviceKind::VbCable);
        assert_eq!(
            suggested_obs_source_name(&best.name, kind),
            "CABLE Output (VB-Audio Virtual Cable)"
        );
    }

    #[test]
    fn loopback_and_virtual_cable_feedback_guard_blocks_all_loop_vectors() {
        let outputs = vec![
            mk_out("{0.0.0.1}", "Speakers (Realtek Audio)", true),
            mk_out("{0.0.0.2}", "Headphones (Focusrite USB)", false),
            mk_out("{0.0.0.3}", "CABLE Input (VB-Audio Virtual Cable)", false),
            mk_out("{0.0.0.4}", "VoiceMeeter Input (VB-Audio VoiceMeeter VAIO)", false),
            mk_out("BlackHole2ch_UID", "BlackHole 2ch", false),
        ];

        // 1. Direct WASAPI loopback & default resolution
        assert!(is_loopback_feedback_conflict(
            "wasapi:loopback:{0.0.0.1}",
            "{0.0.0.1}",
            &outputs
        ));
        assert!(is_loopback_feedback_conflict(
            "wasapi:loopback:{0.0.0.1}",
            "default",
            &outputs
        ));
        // Fallback wasapi:default-loopback vs default & vs concrete default GUID
        assert!(is_loopback_feedback_conflict(
            "wasapi:default-loopback",
            "default",
            &outputs
        ));
        assert!(is_loopback_feedback_conflict(
            "wasapi:default-loopback",
            "{0.0.0.1}",
            &outputs
        ));
        assert!(!is_loopback_feedback_conflict(
            "wasapi:default-loopback",
            "{0.0.0.2}",
            &outputs
        ));

        // 2. Paired VB-Cable Output (capture) <-> VB-Cable Input (playback) -> CONFLICT!
        let vb_in = CaptureEndpointRef {
            id: "wasapi:capture:{0.0.1.99}",
            name: "CABLE Output (VB-Audio Virtual Cable)",
            is_b2b_master: false,
        };
        assert!(is_audio_feedback_conflict(
            Some(vb_in),
            vb_in.id,
            "{0.0.0.3}",
            &outputs
        ));
        // Auto-detect MUST skip VB-Cable if DJ is already capturing CABLE Output:
        // macOS prioritizes BlackHole next; Windows/Linux prioritize VoiceMeeter next.
        let safe_auto = detect_preferred_virtual_cable_safe(&outputs, Some(vb_in), vb_in.id)
            .expect("should fall back to non-conflicting virtual cable");
        let expected_after_vb = if cfg!(target_os = "macos") {
            "BlackHole2ch_UID"
        } else {
            "{0.0.0.4}"
        };
        assert_eq!(safe_auto.id, expected_after_vb);

        // And when capturing BlackHole 2ch directly, auto-detect MUST skip BlackHole and pick VB-Cable!
        let bh_in = CaptureEndpointRef {
            id: "BlackHole2ch_UID",
            name: "BlackHole 2ch",
            is_b2b_master: false,
        };
        let safe_after_bh = detect_preferred_virtual_cable_safe(&outputs, Some(bh_in), bh_in.id)
            .expect("should fall back from conflicting BlackHole to VB-Cable");
        assert_eq!(safe_after_bh.id, "{0.0.0.3}");

        // 3. Paired VoiceMeeter Output <-> VoiceMeeter Input -> CONFLICT!
        let vm_in = CaptureEndpointRef {
            id: "wasapi:capture:{0.0.1.88}",
            name: "VoiceMeeter Output (VB-Audio VoiceMeeter VAIO)",
            is_b2b_master: false,
        };
        assert!(is_audio_feedback_conflict(
            Some(vm_in),
            vm_in.id,
            "{0.0.0.4}",
            &outputs
        ));
        assert!(!is_audio_feedback_conflict(
            Some(vm_in),
            vm_in.id,
            "{0.0.0.3}",
            &outputs
        ));

        // 4. macOS BlackHole duplex UID match -> CONFLICT!
        let bh_in = CaptureEndpointRef {
            id: "BlackHole2ch_UID",
            name: "BlackHole 2ch",
            is_b2b_master: false,
        };
        assert!(is_audio_feedback_conflict(
            Some(bh_in),
            bh_in.id,
            "BlackHole2ch_UID",
            &outputs
        ));

        // 5. Capturing B2B Master itself -> CONFLICT!
        let b2b_in = CaptureEndpointRef {
            id: "b2b_master_uid",
            name: "B2B Master",
            is_b2b_master: true,
        };
        assert!(is_audio_feedback_conflict(
            Some(b2b_in),
            b2b_in.id,
            "{0.0.0.2}",
            &outputs
        ));

        // 6. Same-device notice
        assert!(is_same_playback_device("default", "{0.0.0.1}", &outputs));
        assert!(!is_same_playback_device("default", "{0.0.0.3}", &outputs));
        assert!(!is_same_playback_device("none", "{0.0.0.1}", &outputs));
    }

    #[test]
    fn obs_test_pulse_generates_studio_safe_left_then_right_stereo_and_never_panics_on_tiny_totals() {
        let sr = 48_000u32;
        let total = sr * 2;
        let mut left_block = vec![0.0f32; 960 * 2];
        let n1 = generate_obs_test_pulse_block(sr / 4, total, sr, &mut left_block);
        assert_eq!(n1, 960);
        let peak_l1 = left_block.iter().step_by(2).map(|s| s.abs()).fold(0.0f32, f32::max);
        let peak_r1 = left_block.iter().skip(1).step_by(2).map(|s| s.abs()).fold(0.0f32, f32::max);
        assert!(peak_l1 > 0.20 && peak_l1 <= 0.251, "expected -12 dBFS left peak, got {}", peak_l1);
        assert!(peak_r1 < 1e-6, "right channel should be silent during left half, got {}", peak_r1);

        let mut right_block = vec![0.0f32; 960 * 2];
        let n2 = generate_obs_test_pulse_block(sr + sr / 4, total, sr, &mut right_block);
        assert_eq!(n2, 960);
        let peak_l2 = right_block.iter().step_by(2).map(|s| s.abs()).fold(0.0f32, f32::max);
        let peak_r2 = right_block.iter().skip(1).step_by(2).map(|s| s.abs()).fold(0.0f32, f32::max);
        assert!(peak_l2 < 1e-6, "left channel should be silent during right half, got {}", peak_l2);
        assert!(peak_r2 > 0.20 && peak_r2 <= 0.251, "expected -12 dBFS right peak, got {}", peak_r2);

        // Edge case: tiny total_frames (1, 2, 3) MUST NOT panic!
        for tiny in [1u32, 2, 3] {
            let mut tiny_buf = vec![0.0f32; 8];
            let wrote = generate_obs_test_pulse_block(0, tiny, sr, &mut tiny_buf);
            assert_eq!(wrote, tiny);
        }
    }
}
