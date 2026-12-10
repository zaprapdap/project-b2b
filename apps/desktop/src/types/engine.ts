// SPDX-License-Identifier: GPL-3.0-or-later
export interface MeterDto {
  rms_left_db: number;
  rms_right_db: number;
  peak_left_db: number;
  peak_right_db: number;
  clip_left: boolean;
  clip_right: boolean;
  clip_count: number;
  silent: boolean;
}

export interface DeviceDto {
  id: string;
  name: string;
  host_api: string;
  kind: string;
  channels: number;
  sample_rate: number;
  is_default: boolean;
  is_b2b_master: boolean;
}

export interface DeviceInventoryDto {
  inputs: DeviceDto[];
  outputs: DeviceDto[];
}

export interface DiagnosticDto {
  kind: string;
  summary: string;
  dj_remediation: string;
}

export interface DjCompatDto {
  display_name: string;
  universal_audio_supported: boolean;
  direct_bpm_api: boolean;
  direct_beat_phase_api: boolean;
  supports_ableton_link_local: boolean;
  supports_midi_clock: boolean;
  honest_notes: string;
}

export interface DriverInstallerStatusDto {
  platform: string;
  installed: boolean;
  installer_available: boolean;
  installer_path: string | null;
  can_install: boolean;
  can_uninstall: boolean;
  message: string;
}

export interface DesktopPreferencesDto {
  signaling_url: string | null;
  dj_name: string;
  preferred_dj_app: string;
  selected_input_id: string;
  selected_output_id: string;
  quality_profile: string;
  recording_dir: string | null;
  recording_format: string;
  ableton_link_enabled: boolean;
  sync_role: string;
  sync_mode: string;
  sync_tempo_following: boolean;
}

export interface EngineSnapshotDto {
  session_active: boolean;
  room_code: string | null;
  invite_url: string | null;
  is_host: boolean;
  dj1_name: string;
  dj2_name: string | null;
  transport_state: string;
  connection_type: string;
  rtt_ms: number | null;
  estimated_one_way_network_delay_ms: number | null;
  estimated_total_audio_latency_ms: number | null;
  jitter_ms: number;
  packet_loss_pct: number;
  bitrate_kbps: number;
  warning_poor_network: boolean;
  quality_profile: string;

  dj1_gain_db: number;
  dj1_muted: boolean;
  dj1_solo: boolean;
  dj1_meter: MeterDto;

  dj2_gain_db: number;
  dj2_muted: boolean;
  dj2_solo: boolean;
  dj2_meter: MeterDto;

  master_gain_db: number;
  master_muted: boolean;
  limiter_enabled: boolean;
  limiter_gr_db: number;
  master_meter: MeterDto;

  remote_monitor_gain_db: number;
  recording_active: boolean;
  recording_format: string;
  recording_frames: number;

  b2b_master_installed: boolean;
  livestream_device_ready: boolean;
  livestream_audio_active: boolean;
  obs_detected: boolean;
  livestream_label: string;

  sync_role: string;
  sync_mode: string;
  sync_tempo_following: boolean;
  sync_bpm: number;
  sync_beat_phase: number;
  sync_bar_position: number | null;
  sync_clock_quality: number;
  sync_confidence: number;
  sync_provenance: string;

  link_enabled: boolean;
  link_peers_connected: number;
  link_local_bpm: number;
  link_override_paused: boolean;
  link_local_override_bpm: number | null;
}

export type DjAppPresetId =
  | "djay_pro"
  | "rekordbox"
  | "serato"
  | "traktor"
  | "virtualdj"
  | "mixxx"
  | "other";

export type NavTab = "session" | "audio" | "mixer" | "sync" | "settings";
