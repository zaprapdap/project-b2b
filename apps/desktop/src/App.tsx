// SPDX-License-Identifier: GPL-3.0-or-later
import React, { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type {
  DesktopPreferencesDto,
  DeviceDto,
  DeviceInventoryDto,
  DiagnosticDto,
  DjAppPresetId,
  DjCompatDto,
  DriverInstallerStatusDto,
  EngineSnapshotDto,
  MonitorConfigPatch,
  NavTab,
  TalkbackConfigPatch,
} from "./types/engine";
import { AudioWizard } from "./components/AudioWizard";
import { MasterMixerPanel } from "./components/MasterMixerPanel";
import { SyncPanel } from "./components/SyncPanel";

const INITIAL_METER = {
  rms_left_db: -96,
  rms_right_db: -96,
  peak_left_db: -96,
  peak_right_db: -96,
  clip_left: false,
  clip_right: false,
  clip_count: 0,
  silent: true,
};

const INITIAL_SNAPSHOT: EngineSnapshotDto = {
  session_active: false,
  room_code: null,
  invite_url: null,
  is_host: true,
  dj1_name: "Local Booth",
  dj2_name: null,
  transport_state: "New",
  connection_type: "disconnected",
  rtt_ms: null,
  estimated_one_way_network_delay_ms: null,
  estimated_total_audio_latency_ms: null,
  jitter_ms: 0,
  packet_loss_pct: 0,
  bitrate_kbps: 160,
  warning_poor_network: false,
  quality_profile: "performance",
  dj1_gain_db: 0,
  dj1_muted: false,
  dj1_solo: false,
  dj1_meter: INITIAL_METER,
  dj2_gain_db: 0,
  dj2_muted: false,
  dj2_solo: false,
  dj2_meter: INITIAL_METER,
  master_gain_db: 0,
  master_muted: false,
  limiter_enabled: false,
  limiter_gr_db: 0,
  master_meter: INITIAL_METER,
  monitor_mode: "partner_only",
  remote_monitor_gain_db: 0,
  local_monitor_gain_db: 0,
  master_monitor_gain_db: 0,
  monitor_hear_remote: true,
  monitor_hear_local: false,
  monitor_muted: false,
  monitor_feedback_blocked: false,
  monitor_loopback_conflict: false,
  mic_device_id: "none",
  mic_device_name: "Off (No Booth Mic)",
  mic_stream_open: false,
  mic_same_as_dj_input: false,
  talkback_mode: "muted",
  talkback_ptt_active: false,
  talkback_on_air: false,
  talkback_allow_partner_on_air: false,
  talkback_ducking_enabled: true,
  talkback_gate_preset: "booth",
  talkback_mic_gain_db: 0,
  talkback_partner_gain_db: 0,
  talkback_partner_muted: false,
  talkback_local_speaking: false,
  talkback_local_level_db: -96,
  talkback_partner_speaking: false,
  talkback_partner_on_air: false,
  talkback_partner_level_db: -96,
  talkback_ducking_gr_db: 0,
  recording_active: false,
  recording_format: "wav_float32",
  recording_frames: 0,
  b2b_master_installed: false,
  broadcast_output_id: "none",
  broadcast_output_name: "Off (OBS App Capture / 3-Track Rec)",
  broadcast_output_kind: "none",
  broadcast_obs_source_hint: "B2B Connect (Application Audio Capture)",
  broadcast_output_active: false,
  broadcast_same_as_monitor: false,
  broadcast_feedback_blocked: false,
  broadcast_test_tone_active: false,
  virtual_cable_detected_name: null,
  livestream_device_ready: false,
  livestream_audio_active: false,
  obs_detected: false,
  livestream_label: "Broadcast Output: Off",
  sync_role: "off",
  sync_mode: "bpm_only",
  sync_tempo_following: true,
  sync_bpm: 0,
  sync_beat_phase: 0,
  sync_bar_position: null,
  sync_clock_quality: 0,
  sync_confidence: 0,
  sync_provenance: "unavailable",
  link_enabled: false,
  link_peers_connected: 0,
  link_local_bpm: 0,
  link_override_paused: false,
  link_local_override_bpm: null,
};

const VALID_APP_PRESETS: DjAppPresetId[] = [
  "djay_pro",
  "rekordbox",
  "serato",
  "traktor",
  "virtualdj",
  "mixxx",
  "other",
];

function normalizeAppPreset(val: string): DjAppPresetId {
  return VALID_APP_PRESETS.includes(val as DjAppPresetId)
    ? (val as DjAppPresetId)
    : "djay_pro";
}

function isEditableElement(el: Element | null): boolean {
  if (!el) return false;
  const tag = el.tagName.toLowerCase();
  return (
    tag === "input" ||
    tag === "textarea" ||
    tag === "select" ||
    (el as HTMLElement).isContentEditable
  );
}

export const App: React.FC = () => {
  const [tab, setTab] = useState<NavTab>("session");
  const [wizardJumpStep, setWizardJumpStep] = useState<number>(0);
  const [wizardJumpNonce, setWizardJumpNonce] = useState<number>(0);

  const [snapshot, setSnapshot] = useState<EngineSnapshotDto>(INITIAL_SNAPSHOT);
  const [devices, setDevices] = useState<DeviceInventoryDto>({ inputs: [], outputs: [] });
  const [diagnostics, setDiagnostics] = useState<DiagnosticDto[]>([]);
  const [compatibility, setCompatibility] = useState<DjCompatDto[]>([]);
  const [driverStatus, setDriverStatus] = useState<DriverInstallerStatusDto | null>(null);
  const [selectedInput, setSelectedInput] = useState("default");
  const [selectedOutput, setSelectedOutput] = useState("default");
  const [selectedBroadcastOutput, setSelectedBroadcastOutput] = useState("none");
  const [preferredDjApp, setPreferredDjApp] = useState<DjAppPresetId>("djay_pro");

  const [djName, setDjName] = useState("DJ Booth 1");
  const [joinCode, setJoinCode] = useState("");
  const [signalingUrl, setSignalingUrl] = useState("ws://127.0.0.1:8787/ws");
  const [recordingDir, setRecordingDir] = useState("");
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [noticeMsg, setNoticeMsg] = useState<string | null>(null);

  const snapshotRef = useRef<EngineSnapshotDto>(INITIAL_SNAPSHOT);
  snapshotRef.current = snapshot;
  const pttKeyHeldRef = useRef<boolean>(false);

  const runCmd = useCallback(async <T,>(cmd: string, args?: Record<string, unknown>): Promise<T | null> => {
    try {
      setErrorMsg(null);
      return await invoke<T>(cmd, args);
    } catch (err) {
      setErrorMsg(String(err));
      return null;
    }
  }, []);

  const jumpToWizardStep = useCallback((stepIdx: number) => {
    setWizardJumpStep(stepIdx);
    setWizardJumpNonce((n) => n + 1);
    setTab("audio");
  }, []);

  const refreshDevicesAndPlatform = useCallback(async () => {
    const st = await runCmd<DriverInstallerStatusDto>("get_driver_installer_status");
    if (st) setDriverStatus(st);
    const inv = await runCmd<DeviceInventoryDto>("list_audio_devices");
    if (inv) setDevices(inv);
  }, [runCmd]);

  useEffect(() => {
    void (async () => {
      const sigUrl = await runCmd<string>("get_signaling_url");
      if (sigUrl) setSignalingUrl(sigUrl);
      const prefs = await runCmd<DesktopPreferencesDto>("get_saved_preferences");
      if (prefs) {
        if (prefs.dj_name) setDjName(prefs.dj_name);
        if (prefs.preferred_dj_app) setPreferredDjApp(normalizeAppPreset(prefs.preferred_dj_app));
        if (prefs.selected_input_id) setSelectedInput(prefs.selected_input_id);
        if (prefs.selected_output_id) setSelectedOutput(prefs.selected_output_id);
        if (prefs.recording_dir) setRecordingDir(prefs.recording_dir);
      }
      const initialSnap = await runCmd<EngineSnapshotDto>("get_engine_snapshot");
      if (initialSnap) {
        setSnapshot(initialSnap);
        setSelectedBroadcastOutput(initialSnap.broadcast_output_id || "none");
      }
      await refreshDevicesAndPlatform();
      const diag = await runCmd<DiagnosticDto[]>("run_audio_diagnostics");
      if (diag) setDiagnostics(diag);
      const compat = await runCmd<DjCompatDto[]>("get_dj_compatibility");
      if (compat) setCompatibility(compat);
    })();

    const timer = window.setInterval(() => {
      invoke<EngineSnapshotDto>("get_engine_snapshot")
        .then(setSnapshot)
        .catch(() => {
          /* Backend snapshot retry on next tick */
        });
    }, 100);
    return () => window.clearInterval(timer);
  }, [runCmd, refreshDevicesAndPlatform]);

  // Focus-safe Push-to-Talk hotkey (`Backquote` / ` key): ignores text fields & modifiers,
  // and ALWAYS releases on window blur / tab hide so a hot mic can never get stuck!
  useEffect(() => {
    const releasePtt = () => {
      if (pttKeyHeldRef.current) {
        pttKeyHeldRef.current = false;
        invoke<EngineSnapshotDto>("set_talkback_config", { pttActive: false })
          .then(setSnapshot)
          .catch(() => {});
      }
    };

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.code !== "Backquote" || e.repeat || e.ctrlKey || e.metaKey || e.altKey) return;
      if (isEditableElement(document.activeElement)) return;
      const cur = snapshotRef.current;
      const hasMic = cur.mic_device_id !== "" && cur.mic_device_id.toLowerCase() !== "none";
      if (!hasMic || cur.mic_same_as_dj_input || !cur.mic_stream_open || cur.talkback_mode !== "push_to_talk") return;
      e.preventDefault();
      if (!pttKeyHeldRef.current) {
        pttKeyHeldRef.current = true;
        invoke<EngineSnapshotDto>("set_talkback_config", { pttActive: true })
          .then(setSnapshot)
          .catch(() => {});
      }
    };

    const onKeyUp = (e: KeyboardEvent) => {
      if (e.code === "Backquote") {
        releasePtt();
      }
    };

    const onVisibilityChange = () => {
      if (document.hidden) releasePtt();
    };

    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("keyup", onKeyUp);
    window.addEventListener("blur", releasePtt);
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("keyup", onKeyUp);
      window.removeEventListener("blur", releasePtt);
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, []);

  const platform = driverStatus?.platform ?? "";
  const isMac = platform === "macos";
  const cableBrand = isMac ? "BlackHole 2ch" : "VB-Cable";

  const handleSelectDjApp = (appId: DjAppPresetId) => {
    setPreferredDjApp(appId);
    void runCmd("set_preferred_dj_app", { appId });
  };

  const handleSelectDevices = async (inId: string, outId: string) => {
    setSelectedInput(inId);
    setSelectedOutput(outId);
    const snap = await runCmd<EngineSnapshotDto>("set_audio_devices", {
      inputId: inId,
      outputId: outId,
    });
    if (snap) setSnapshot(snap);
  };

  const handleSelectMicDevice = async (micId: string) => {
    const snap = await runCmd<EngineSnapshotDto>("set_mic_device", { micId });
    if (snap) setSnapshot(snap);
  };

  const handleSetTalkbackConfig = async (patch: TalkbackConfigPatch) => {
    const snap = await runCmd<EngineSnapshotDto>("set_talkback_config", { ...patch });
    if (snap) setSnapshot(snap);
  };

  const handlePanicMuteTalkback = async () => {
    pttKeyHeldRef.current = false;
    const snap = await runCmd<EngineSnapshotDto>("panic_mute_talkback");
    if (snap) {
      setSnapshot(snap);
      setNoticeMsg("Booth Mic muted and switched back to Private Booth Intercom.");
    }
  };

  const handleSelectBroadcastOutput = async (outputId: string) => {
    setSelectedBroadcastOutput(outputId);
    const snap = await runCmd<EngineSnapshotDto>("set_broadcast_output", { outputId });
    if (snap) {
      setSnapshot(snap);
      setSelectedBroadcastOutput(snap.broadcast_output_id || "none");
    }
  };

  const handleAutoDetectVirtualCable = async () => {
    await refreshDevicesAndPlatform();
    const detected = await runCmd<DeviceDto | null>("auto_detect_virtual_cable");
    if (detected) {
      setSelectedBroadcastOutput(detected.id);
      setNoticeMsg(
        `Detected & selected ${detected.name} for OBS & Stream Output! Open Step 6 to confirm OBS.`
      );
    } else {
      setNoticeMsg(
        `No virtual cable (${cableBrand}) detected yet. Install ${cableBrand} and click Refresh again.`
      );
    }
  };

  const handleOpenVirtualCableWebsite = async () => {
    const msg = await runCmd<string>("open_virtual_cable_website");
    if (msg) setNoticeMsg(msg);
  };

  const handleTriggerTestTone = async () => {
    const snap = await runCmd<EngineSnapshotDto>("trigger_broadcast_test_tone");
    if (snap) {
      setSnapshot(snap);
      setNoticeMsg("Playing 2-second studio-safe (-12 dBFS) Left -> Right check pulse into Master & OBS.");
    }
  };

  const handleSetMonitorConfig = async (patch: MonitorConfigPatch) => {
    const snap = await runCmd<EngineSnapshotDto>("set_monitor_config", { ...patch });
    if (snap) setSnapshot(snap);
  };

  const handleCreateSession = async () => {
    const res = await runCmd<EngineSnapshotDto>("create_b2b_session", { djName });
    if (res) setSnapshot(res);
  };

  const handleJoinSession = async () => {
    const res = await runCmd<EngineSnapshotDto>("join_b2b_session", {
      roomOrInvite: joinCode,
      djName,
    });
    if (res) setSnapshot(res);
  };

  const handleDisconnect = async () => {
    const res = await runCmd<EngineSnapshotDto>("disconnect_session");
    if (res) setSnapshot(res);
  };

  const handleCopyInvite = async () => {
    if (!snapshot.invite_url) return;
    try {
      await navigator.clipboard.writeText(snapshot.invite_url);
      setNoticeMsg(`Copied invitation link: ${snapshot.invite_url}`);
    } catch (err) {
      setErrorMsg(`Clipboard write failed: ${String(err)}`);
    }
  };

  const handleExportDiagnostics = async () => {
    const json = await runCmd<string>("export_diagnostics_json");
    if (json) {
      try {
        await navigator.clipboard.writeText(json);
        setNoticeMsg("Copied privacy-safe local diagnostics JSON to clipboard.");
      } catch (err) {
        setErrorMsg(`Clipboard write failed: ${String(err)}`);
      }
    }
  };

  const matchedMonitorDevice = devices.outputs.find(
    (d) => d.id === selectedOutput || (selectedOutput === "default" && d.is_default)
  );
  const monitorOutputLabel = matchedMonitorDevice
    ? matchedMonitorDevice.name
    : selectedOutput === "default"
      ? "System Default Output"
      : selectedOutput;

  const topbarMonitorLabel = snapshot.monitor_muted
    ? "Mon: MUTED"
    : snapshot.monitor_feedback_blocked
      ? "Mon: Guarded"
      : snapshot.monitor_mode === "master_mix"
        ? "Mon: Master Mix"
        : snapshot.monitor_mode === "custom_mix"
          ? "Mon: Custom"
          : "Mon: Partner";

  const shortBroadcastName =
    snapshot.broadcast_output_kind === "vb_cable"
      ? "VB-Cable"
      : snapshot.broadcast_output_kind === "voicemeeter"
        ? "VoiceMeeter"
        : snapshot.broadcast_output_kind === "blackhole"
          ? "BlackHole"
          : snapshot.broadcast_output_kind === "b2b_master"
            ? "B2B Master"
            : snapshot.broadcast_output_kind === "standard_output"
              ? snapshot.broadcast_output_name.slice(0, 18)
              : snapshot.b2b_master_installed
                ? "B2B Master"
                : "Off";

  const topbarBroadcastLabel =
    snapshot.broadcast_output_kind !== "none"
      ? `OBS Feed: ${shortBroadcastName}${snapshot.livestream_audio_active ? " • LIVE" : ""}`
      : snapshot.b2b_master_installed
        ? `B2B Master: ${snapshot.livestream_audio_active ? "LIVE" : "IDLE"}`
        : "OBS Feed: Off";

  const hasMicSelected =
    snapshot.mic_device_id !== "" && snapshot.mic_device_id.toLowerCase() !== "none";
  const micOffline =
    hasMicSelected && !snapshot.mic_same_as_dj_input && !snapshot.mic_stream_open;
  const micUsable = hasMicSelected && !snapshot.mic_same_as_dj_input && snapshot.mic_stream_open;
  const micArmedOnAir = micUsable && snapshot.talkback_mode !== "muted" && snapshot.talkback_on_air;
  const micArmedIntercom =
    micUsable && snapshot.talkback_mode !== "muted" && !snapshot.talkback_on_air;

  const topbarBpm =
    snapshot.sync_bpm > 0
      ? snapshot.sync_bpm
      : snapshot.link_enabled && snapshot.link_peers_connected > 0
        ? snapshot.link_local_bpm
        : 0;
  const topbarRoleTag =
    snapshot.sync_role === "master"
      ? "LEAD"
      : snapshot.sync_role === "follower"
        ? snapshot.link_override_paused
          ? "PAUSED"
          : "FOLLOW"
        : snapshot.session_active
          ? "OFF"
          : "SOLO";

  return (
    <div className="app-shell">
      {/* Persistent Top Bar */}
      <header className="topbar">
        <div className="brand">
          <span className="brand-dot" />
          <span>B2B CONNECT</span>
        </div>

        <div className="topbar-indicators">
          {snapshot.recording_active && (
            <span className="pill rec">● REC 3-TRACK</span>
          )}

          {/* Persistent 1-Click Mic / ON AIR Panic-Mute Tally */}
          {micArmedOnAir ? (
            <button
              type="button"
              className={`pill pill-btn on-air ${snapshot.talkback_local_speaking ? "speaking" : ""}`}
              onClick={() => void handlePanicMuteTalkback()}
              title="Mic is ON AIR — Click to immediately mute and return to Private Booth Intercom"
            >
              ● ON AIR (Click to Mute)
            </button>
          ) : micArmedIntercom ? (
            <button
              type="button"
              className="pill pill-btn intercom"
              onClick={() => setTab("mixer")}
              title="Booth Intercom active (Partner Only) — Click to open Talkback controls"
            >
              {snapshot.talkback_local_speaking ? "● INTERCOM LIVE" : "Mic: Intercom"}
            </button>
          ) : micOffline ? (
            <button
              type="button"
              className="pill pill-btn rec"
              onClick={() => setTab("mixer")}
              title="Selected Booth Mic is unavailable — check cable or Microphone permission"
            >
              Mic: Offline
            </button>
          ) : hasMicSelected ? (
            <button
              type="button"
              className="pill pill-btn"
              onClick={() => setTab("mixer")}
              title="Booth Mic is Muted — Click to open Talkback controls"
            >
              Mic: Muted
            </button>
          ) : null}

          {snapshot.talkback_partner_speaking && (
            <span
              className={`pill ${snapshot.talkback_partner_on_air ? "on-air speaking" : "intercom"}`}
            >
              {snapshot.talkback_partner_on_air ? "Partner ON AIR" : "Partner Talking"}
            </span>
          )}

          <button
            type="button"
            className={`pill pill-btn ${
              snapshot.broadcast_feedback_blocked
                ? "rec"
                : snapshot.livestream_audio_active
                  ? "ok"
                  : ""
            }`}
            onClick={() => jumpToWizardStep(4)}
            title="Configure OBS & Stream Output"
          >
            {topbarBroadcastLabel}
          </button>
          <button
            type="button"
            className={`pill pill-btn ${
              snapshot.monitor_feedback_blocked
                ? "rec"
                : snapshot.monitor_muted
                  ? "warn"
                  : snapshot.monitor_mode === "master_mix"
                    ? "ok"
                    : ""
            }`}
            onClick={() => setTab("mixer")}
            title="Switch Local Booth Monitoring (Partner Only / Master Mix / Custom)"
          >
            {topbarMonitorLabel}
          </button>
          <span className={`pill ${snapshot.transport_state === "Connected" ? "ok" : ""}`}>
            {snapshot.transport_state}
            {snapshot.rtt_ms !== null ? ` • RTT ${snapshot.rtt_ms.toFixed(0)} ms` : ""}
          </span>
          {(snapshot.link_enabled || topbarBpm > 0) && (
            <button
              type="button"
              className={`pill mono pill-btn ${
                snapshot.link_enabled && snapshot.link_peers_connected > 0
                  ? snapshot.link_override_paused
                    ? "warn"
                    : "ok"
                  : ""
              }`}
              onClick={() => setTab("sync")}
              title="Open Synchronization & Ableton Link controls"
            >
              {snapshot.link_enabled ? "LINK" : "SYNC"}
              {topbarBpm > 0 ? ` • ${topbarBpm.toFixed(1)} BPM` : " • Listening"}
              {snapshot.link_peers_connected > 0 ? ` • ${topbarRoleTag}` : ""}
            </button>
          )}
        </div>
      </header>

      {/* Five Primary Navigation Areas (Section 12) */}
      <nav className="sidebar" aria-label="Main sections">
        {(
          [
            ["session", "1. Session"],
            ["audio", "2. Audio & Wizard"],
            ["mixer", "3. Master Mixer"],
            ["sync", "4. Synchronization"],
            ["settings", "5. Settings"],
          ] as [NavTab, string][]
        ).map(([id, label]) => (
          <button
            key={id}
            type="button"
            className={`nav-btn ${tab === id ? "active" : ""}`}
            onClick={() => setTab(id)}
          >
            <span>{label}</span>
          </button>
        ))}
      </nav>

      {/* Active Workspace View */}
      <main className="main-pane">
        {errorMsg && <div className="error-banner">{errorMsg}</div>}
        {noticeMsg && <div className="pill ok">{noticeMsg}</div>}
        {snapshot.warning_poor_network && (
          <div className="warn-banner">
            Network degradation detected (loss {snapshot.packet_loss_pct.toFixed(1)}%, RTT{" "}
            {snapshot.rtt_ms?.toFixed(0) ?? "?"} ms). Adaptive bitrate &amp; jitter buffering are
            protecting audio continuity. Use wired Ethernet if possible.
          </div>
        )}

        {tab === "session" && (
          <div style={{ display: "flex", flexDirection: "column", gap: 16 }}>
            <div className="grid-2">
              <div className="card">
                <h2>Remote B2B Session</h2>
                {!snapshot.session_active ? (
                  <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
                    <div>
                      <label className="field-label" htmlFor="dj-name-input">
                        Your DJ Name (ephemeral, no account required)
                      </label>
                      <input
                        id="dj-name-input"
                        className="input"
                        value={djName}
                        onChange={(e) => setDjName(e.target.value)}
                      />
                    </div>
                    <button type="button" className="btn primary" onClick={handleCreateSession}>
                      Create Session (Master Host)
                    </button>

                    <hr style={{ borderColor: "var(--border)", borderStyle: "solid", borderWidth: "1px 0 0" }} />

                    <div>
                      <label className="field-label" htmlFor="room-code-input">
                        Join with Room Code or Invite Link
                      </label>
                      <div style={{ display: "flex", gap: 8 }}>
                        <input
                          id="room-code-input"
                          className="input mono"
                          placeholder="XXXX-XXXX or b2bconnect://join/..."
                          value={joinCode}
                          onChange={(e) => setJoinCode(e.target.value)}
                        />
                        <button type="button" className="btn" onClick={handleJoinSession}>
                          Join DJ
                        </button>
                      </div>
                    </div>
                  </div>
                ) : (
                  <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
                    <span className="field-label">Room Code</span>
                    <div className="room-code-display">{snapshot.room_code}</div>
                    <div style={{ display: "flex", gap: 8 }}>
                      <button type="button" className="btn primary" onClick={handleCopyInvite}>
                        Copy Invite Link
                      </button>
                      <button type="button" className="btn danger" onClick={handleDisconnect}>
                        Disconnect
                      </button>
                    </div>
                    <div style={{ fontSize: 13, color: "var(--text-secondary)" }}>
                      DJ 1 (Host): <strong>{snapshot.dj1_name}</strong> • DJ 2:{" "}
                      <strong>{snapshot.dj2_name ?? "Waiting for partner..."}</strong>
                    </div>
                  </div>
                )}
              </div>

              <div className="card">
                <h2>Real-Time Network Diagnostics</h2>
                <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: 10 }}>
                  <div>
                    <span className="field-label">Connection Path</span>
                    <strong className="mono">{snapshot.connection_type}</strong>
                  </div>
                  <div>
                    <span className="field-label">Opus Bitrate</span>
                    <strong className="mono">{snapshot.bitrate_kbps} kbps</strong>
                  </div>
                  <div>
                    <span className="field-label">Network RTT</span>
                    <strong className="mono">
                      {snapshot.rtt_ms !== null ? `${snapshot.rtt_ms.toFixed(1)} ms` : "—"}
                    </strong>
                  </div>
                  <div>
                    <span className="field-label">Est. One-Way Net Delay</span>
                    <strong className="mono">
                      {snapshot.estimated_one_way_network_delay_ms !== null
                        ? `~${snapshot.estimated_one_way_network_delay_ms.toFixed(1)} ms`
                        : "—"}
                    </strong>
                  </div>
                  <div>
                    <span className="field-label">Est. Total Audible Latency</span>
                    <strong className="mono">
                      {snapshot.estimated_total_audio_latency_ms !== null
                        ? `~${snapshot.estimated_total_audio_latency_ms.toFixed(0)} ms`
                        : "—"}
                    </strong>
                  </div>
                  <div>
                    <span className="field-label">Jitter / Packet Loss</span>
                    <strong className="mono">
                      {snapshot.jitter_ms.toFixed(1)} ms / {snapshot.packet_loss_pct.toFixed(1)}%
                    </strong>
                  </div>
                </div>
              </div>
            </div>

            {/* Direct Master Mixer + Booth Talkback access on Main Screen (Section 12.3) */}
            <MasterMixerPanel
              snapshot={snapshot}
              platform={platform}
              inputDevices={devices.inputs}
              selectedDjInputId={selectedInput}
              monitorOutputLabel={monitorOutputLabel}
              onSetChannel={(idx, patch) => {
                void runCmd("set_mixer_channel", { channelIndex: idx, ...patch });
              }}
              onSetMaster={(patch) => {
                void runCmd("set_mixer_master", patch);
              }}
              onSetMonitorConfig={(patch) => {
                void handleSetMonitorConfig(patch);
              }}
              onSelectMicDevice={(micId) => {
                void handleSelectMicDevice(micId);
              }}
              onSetTalkbackConfig={(patch) => {
                void handleSetTalkbackConfig(patch);
              }}
              onPanicMuteTalkback={() => {
                void handlePanicMuteTalkback();
              }}
              onClearClips={() => {
                void runCmd("clear_clip_indicators");
              }}
              onStartRecording={(format) => {
                void runCmd("start_multitrack_recording", {
                  outputDir: recordingDir || null,
                  format,
                });
              }}
              onStopRecording={async () => {
                const dir = await runCmd<string>("stop_multitrack_recording");
                if (dir) setNoticeMsg(`Saved 3-track recording in ${dir}`);
              }}
              onTriggerTestTone={() => {
                void handleTriggerTestTone();
              }}
              onChangeMonitorOutput={() => jumpToWizardStep(1)}
              onChangeBroadcastOutput={() => jumpToWizardStep(4)}
            />
          </div>
        )}

        {tab === "audio" && (
          <AudioWizard
            snapshot={snapshot}
            devices={devices}
            diagnostics={diagnostics}
            driverStatus={driverStatus}
            selectedInput={selectedInput}
            selectedOutput={selectedOutput}
            selectedBroadcastOutput={selectedBroadcastOutput}
            monitorOutputLabel={monitorOutputLabel}
            preferredDjApp={preferredDjApp}
            initialStep={wizardJumpStep}
            stepRequestNonce={wizardJumpNonce}
            onSelectDjApp={handleSelectDjApp}
            onSelectDevices={(inId, outId) => {
              void handleSelectDevices(inId, outId);
            }}
            onSelectMicDevice={(micId) => {
              void handleSelectMicDevice(micId);
            }}
            onSelectBroadcastOutput={(outId) => {
              void handleSelectBroadcastOutput(outId);
            }}
            onAutoDetectVirtualCable={() => {
              void handleAutoDetectVirtualCable();
            }}
            onOpenVirtualCableWebsite={() => {
              void handleOpenVirtualCableWebsite();
            }}
            onTriggerTestTone={() => {
              void handleTriggerTestTone();
            }}
            onSetMonitorConfig={(patch) => {
              void handleSetMonitorConfig(patch);
            }}
            onSetProfile={(profile) => {
              void runCmd("set_quality_profile", { profile });
            }}
            onRunDiagnostics={async () => {
              const diag = await runCmd<DiagnosticDto[]>("run_audio_diagnostics");
              if (diag) setDiagnostics(diag);
            }}
            onGoToSync={() => setTab("sync")}
          />
        )}

        {tab === "mixer" && (
          <MasterMixerPanel
            snapshot={snapshot}
            platform={platform}
            inputDevices={devices.inputs}
            selectedDjInputId={selectedInput}
            monitorOutputLabel={monitorOutputLabel}
            onSetChannel={(idx, patch) => {
              void runCmd("set_mixer_channel", { channelIndex: idx, ...patch });
            }}
            onSetMaster={(patch) => {
              void runCmd("set_mixer_master", patch);
            }}
            onSetMonitorConfig={(patch) => {
              void handleSetMonitorConfig(patch);
            }}
            onSelectMicDevice={(micId) => {
              void handleSelectMicDevice(micId);
            }}
            onSetTalkbackConfig={(patch) => {
              void handleSetTalkbackConfig(patch);
            }}
            onPanicMuteTalkback={() => {
              void handlePanicMuteTalkback();
            }}
            onClearClips={() => {
              void runCmd("clear_clip_indicators");
            }}
            onStartRecording={(format) => {
              void runCmd("start_multitrack_recording", {
                outputDir: recordingDir || null,
                format,
              });
            }}
            onStopRecording={async () => {
              const dir = await runCmd<string>("stop_multitrack_recording");
              if (dir) setNoticeMsg(`Saved 3-track recording in ${dir}`);
            }}
            onTriggerTestTone={() => {
              void handleTriggerTestTone();
            }}
            onChangeMonitorOutput={() => jumpToWizardStep(1)}
            onChangeBroadcastOutput={() => jumpToWizardStep(4)}
          />
        )}

        {tab === "sync" && (
          <SyncPanel
            snapshot={snapshot}
            compatibility={compatibility}
            platform={platform}
            preferredDjApp={preferredDjApp}
            onSelectDjApp={handleSelectDjApp}
            onToggleLink={async (enabled) => {
              const res = await runCmd<EngineSnapshotDto>("set_ableton_link_enabled", {
                enabled,
              });
              if (res) setSnapshot(res);
            }}
            onSetSync={(role, tempoFollowing, syncMode) => {
              void runCmd("set_sync_config", { role, tempoFollowing, syncMode });
            }}
            onHandoffTempoLead={async (action) => {
              const res = await runCmd<EngineSnapshotDto>("handoff_tempo_lead", { action });
              if (res) {
                setSnapshot(res);
                setNoticeMsg(
                  action === "take"
                    ? "You now have Tempo Lead — your partner will follow your BPM."
                    : "Passed Tempo Lead to your partner — now following partner BPM."
                );
              }
            }}
            onRelockToPartner={async () => {
              const res = await runCmd<EngineSnapshotDto>("relock_sync_to_partner");
              if (res) {
                setSnapshot(res);
                setNoticeMsg("Re-locked local Ableton Link tempo to your remote partner.");
              }
            }}
          />
        )}

        {tab === "settings" && (
          <div className="grid-2">
            <div className="card">
              <h2>Signaling &amp; Self-Hosting</h2>
              <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
                <div>
                  <label className="field-label" htmlFor="sig-url-input">
                    Signaling Server WebSocket URL (saved locally across restarts)
                  </label>
                  <input
                    id="sig-url-input"
                    className="input mono"
                    value={signalingUrl}
                    onChange={(e) => setSignalingUrl(e.target.value)}
                  />
                </div>
                <button
                  type="button"
                  className="btn primary"
                  onClick={async () => {
                    const saved = await runCmd<string>("set_signaling_url", { url: signalingUrl });
                    if (saved !== null) {
                      setSignalingUrl(saved);
                      setNoticeMsg(`Saved signaling server: ${saved}`);
                    }
                  }}
                >
                  Save Signaling URL
                </button>

                <div>
                  <label className="field-label" htmlFor="rec-dir-input">
                    Multitrack Recording Output Folder
                  </label>
                  <div style={{ display: "flex", gap: 8 }}>
                    <input
                      id="rec-dir-input"
                      className="input mono"
                      placeholder="Default: ~/Music/B2B Connect Recordings"
                      value={recordingDir}
                      onChange={(e) => setRecordingDir(e.target.value)}
                    />
                    <button
                      type="button"
                      className="btn"
                      onClick={async () => {
                        const saved = await runCmd<string>("set_recording_dir", {
                          dir: recordingDir,
                        });
                        if (saved !== null) {
                          setRecordingDir(saved);
                          setNoticeMsg(
                            saved
                              ? `Saved recording folder: ${saved}`
                              : "Reset recording folder to system default."
                          );
                        }
                      }}
                    >
                      Save
                    </button>
                  </div>
                </div>
              </div>
            </div>

            <div className="card">
              <h2>OBS &amp; Stream Output + Privacy</h2>
              <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
                <div
                  className={
                    snapshot.broadcast_output_active
                      ? "pill ok"
                      : snapshot.broadcast_feedback_blocked
                        ? "pill rec"
                        : "pill"
                  }
                >
                  OBS Output: {snapshot.broadcast_output_name}
                </div>
                <p style={{ fontSize: 12.5, color: "var(--text-secondary)", margin: 0 }}>
                  For OBS Studio, Streamlabs, or Audacity, install free{" "}
                  <strong>{cableBrand}</strong> and select it in Audio Setup Step 5 — or use
                  OBS&apos;s built-in <strong>Application Audio Capture</strong>.
                </p>
                <div style={{ display: "flex", flexWrap: "wrap", gap: 10 }}>
                  <button
                    type="button"
                    className="btn primary"
                    onClick={() => jumpToWizardStep(4)}
                  >
                    Configure OBS Output -&gt;
                  </button>
                  <button
                    type="button"
                    className="btn"
                    onClick={() => void handleOpenVirtualCableWebsite()}
                  >
                    Get Free {cableBrand} -&gt;
                  </button>
                  <button
                    type="button"
                    className="btn"
                    onClick={() => void handleAutoDetectVirtualCable()}
                  >
                    Refresh &amp; Auto-Detect
                  </button>
                </div>

                <p style={{ fontSize: 12, color: "var(--text-muted)", margin: 0 }}>
                  Privacy Guarantee: All media and talkback voice are DTLS-SRTP encrypted. Local
                  preferences stay strictly on your machine. B2B Connect never scans your music
                  library, never uploads local tracks, and never records without explicit manual
                  activation.
                </p>
                <button type="button" className="btn" onClick={handleExportDiagnostics}>
                  Copy Local Diagnostics JSON
                </button>
              </div>
            </div>
          </div>
        )}
      </main>
    </div>
  );
};
