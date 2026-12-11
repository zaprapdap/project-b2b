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

export type MonitorMode = "partner_only" | "master_mix" | "custom_mix";

export interface MonitorConfigPatch {
  mode?: MonitorMode;
  remoteGainDb?: number;
  localGainDb?: number;
  masterGainDb?: number;
  hearRemote?: boolean;
  hearLocal?: boolean;
  muted?: boolean;
}

export type TalkbackMode = "muted" | "push_to_talk" | "open_mic";
export type NoiseGatePreset = "quiet_room" | "booth" | "loud_club";

export interface TalkbackConfigPatch {
  mode?: TalkbackMode;
  pttActive?: boolean;
  onAir?: boolean;
  allowPartnerOnAir?: boolean;
  duckingEnabled?: boolean;
  gatePreset?: NoiseGatePreset;
  micGainDb?: number;
  partnerGainDb?: number;
  partnerMuted?: boolean;
}

export interface DesktopPreferencesDto {
  signaling_url: string | null;
  dj_name: string;
  preferred_dj_app: string;
  selected_input_id: string;
  selected_output_id: string;
  selected_broadcast_output_id: string;
  selected_mic_id: string;
  talkback_gate_preset: string;
  talkback_ducking_enabled: boolean;
  talkback_mic_gain_db: number;
  talkback_partner_gain_db: number;
  monitor_mode: string;
  monitor_remote_gain_db: number;
  monitor_local_gain_db: number;
  monitor_master_gain_db: number;
  monitor_hear_remote: boolean;
  monitor_hear_local: boolean;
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

  monitor_mode: string;
  remote_monitor_gain_db: number;
  local_monitor_gain_db: number;
  master_monitor_gain_db: number;
  monitor_hear_remote: boolean;
  monitor_hear_local: boolean;
  monitor_muted: boolean;
  monitor_feedback_blocked: boolean;
  monitor_loopback_conflict: boolean;

  mic_device_id: string;
  mic_device_name: string;
  mic_stream_open: boolean;
  mic_same_as_dj_input: boolean;
  talkback_mode: string;
  talkback_ptt_active: boolean;
  talkback_on_air: boolean;
  talkback_allow_partner_on_air: boolean;
  talkback_ducking_enabled: boolean;
  talkback_gate_preset: string;
  talkback_mic_gain_db: number;
  talkback_partner_gain_db: number;
  talkback_partner_muted: boolean;
  talkback_local_speaking: boolean;
  talkback_local_level_db: number;
  talkback_partner_speaking: boolean;
  talkback_partner_on_air: boolean;
  talkback_partner_level_db: number;
  talkback_ducking_gr_db: number;

  recording_active: boolean;
  recording_format: string;
  recording_frames: number;

  b2b_master_installed: boolean;
  broadcast_output_id: string;
  broadcast_output_name: string;
  broadcast_output_kind: string;
  broadcast_obs_source_hint: string;
  broadcast_output_active: boolean;
  broadcast_same_as_monitor: boolean;
  broadcast_feedback_blocked: boolean;
  broadcast_test_tone_active: boolean;
  virtual_cable_detected_name: string | null;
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
