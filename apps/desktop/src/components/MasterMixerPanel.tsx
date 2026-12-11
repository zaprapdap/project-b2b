// SPDX-License-Identifier: GPL-3.0-or-later
import React, { useEffect, useState } from "react";
import type {
  DeviceDto,
  EngineSnapshotDto,
  MonitorConfigPatch,
  TalkbackConfigPatch,
} from "../types/engine";
import { BoothMonitorCard } from "./BoothMonitorCard";
import { BoothTalkbackCard } from "./BoothTalkbackCard";
import { StereoMeterBar } from "./StereoMeterBar";

interface Props {
  snapshot: EngineSnapshotDto;
  platform: string;
  inputDevices: DeviceDto[];
  selectedDjInputId: string;
  monitorOutputLabel: string;
  onSetChannel: (
    idx: number,
    patch: { gainDb?: number; muted?: boolean; solo?: boolean }
  ) => void;
  onSetMaster: (patch: {
    gainDb?: number;
    muted?: boolean;
    limiterEnabled?: boolean;
  }) => void;
  onSetMonitorConfig: (patch: MonitorConfigPatch) => void;
  onSelectMicDevice: (micId: string) => void;
  onSetTalkbackConfig: (patch: TalkbackConfigPatch) => void;
  onPanicMuteTalkback: () => void;
  onClearClips: () => void;
  onStartRecording: (format: string) => void;
  onStopRecording: () => void;
  onTriggerTestTone: () => void;
  onChangeMonitorOutput: () => void;
  onChangeBroadcastOutput: () => void;
}

export const MasterMixerPanel: React.FC<Props> = ({
  snapshot,
  platform,
  inputDevices,
  selectedDjInputId,
  monitorOutputLabel,
  onSetChannel,
  onSetMaster,
  onSetMonitorConfig,
  onSelectMicDevice,
  onSetTalkbackConfig,
  onPanicMuteTalkback,
  onClearClips,
  onStartRecording,
  onStopRecording,
  onTriggerTestTone,
  onChangeMonitorOutput,
  onChangeBroadcastOutput,
}) => {
  const [recFormat, setRecFormat] = useState<string>(snapshot.recording_format || "wav_float32");

  useEffect(() => {
    if (snapshot.recording_format) {
      setRecFormat(snapshot.recording_format);
    }
  }, [snapshot.recording_format]);

  const recSeconds = (snapshot.recording_frames / 48000).toFixed(1);
  const isMac = platform === "macos";
  const cableHint = isMac ? "BlackHole 2ch" : "VB-Cable ('CABLE Input')";
  const usingPlaybackBroadcast = snapshot.broadcast_output_kind !== "none";

  const activeDestinationLabel = usingPlaybackBroadcast
    ? snapshot.broadcast_output_name
    : snapshot.b2b_master_installed
      ? "B2B Master"
      : "Off (OBS App Capture / 3-Track Recording)";

  const obsSourceLabel = usingPlaybackBroadcast
    ? snapshot.broadcast_obs_source_hint
    : snapshot.b2b_master_installed
      ? "B2B Master"
      : "B2B Connect (Application Audio Capture)";

  const broadcastPillClass = snapshot.broadcast_feedback_blocked
    ? "pill rec"
    : snapshot.livestream_audio_active
      ? "pill ok"
      : "pill";

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 16 }}>
      <div className="grid-3">
        {/* Channel 1: DJ 1 Local */}
        <div className="mixer-strip">
          <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
            <strong>DJ 1 — {snapshot.dj1_name}</strong>
            <span className="mono" style={{ fontSize: 12, color: "var(--accent)" }}>
              {snapshot.dj1_gain_db.toFixed(1)} dB
            </span>
          </div>
          <StereoMeterBar meter={snapshot.dj1_meter} />
          <input
            aria-label="DJ 1 Gain"
            className="fader"
            type="range"
            min={-60}
            max={12}
            step={0.5}
            value={Math.max(-60, snapshot.dj1_gain_db)}
            onChange={(e) => onSetChannel(0, { gainDb: parseFloat(e.target.value) })}
          />
          <div style={{ display: "flex", gap: 8 }}>
            <button
              type="button"
              className={`btn ${snapshot.dj1_muted ? "danger" : ""}`}
              style={{ flex: 1 }}
              onClick={() => onSetChannel(0, { muted: !snapshot.dj1_muted })}
            >
              {snapshot.dj1_muted ? "MUTED" : "MUTE"}
            </button>
            <button
              type="button"
              className={`btn ${snapshot.dj1_solo ? "toggle-on" : ""}`}
              style={{ flex: 1 }}
              onClick={() => onSetChannel(0, { solo: !snapshot.dj1_solo })}
            >
              SOLO
            </button>
          </div>
        </div>

        {/* Channel 2: DJ 2 Remote */}
        <div className="mixer-strip">
          <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
            <strong>DJ 2 — {snapshot.dj2_name ?? "Waiting for Guest"}</strong>
            <span className="mono" style={{ fontSize: 12, color: "var(--accent)" }}>
              {snapshot.dj2_gain_db.toFixed(1)} dB
            </span>
          </div>
          <StereoMeterBar meter={snapshot.dj2_meter} />
          <input
            aria-label="DJ 2 Gain"
            className="fader"
            type="range"
            min={-60}
            max={12}
            step={0.5}
            value={Math.max(-60, snapshot.dj2_gain_db)}
            onChange={(e) => onSetChannel(1, { gainDb: parseFloat(e.target.value) })}
          />
          <div style={{ display: "flex", gap: 8 }}>
            <button
              type="button"
              className={`btn ${snapshot.dj2_muted ? "danger" : ""}`}
              style={{ flex: 1 }}
              onClick={() => onSetChannel(1, { muted: !snapshot.dj2_muted })}
            >
              {snapshot.dj2_muted ? "MUTED" : "MUTE"}
            </button>
            <button
              type="button"
              className={`btn ${snapshot.dj2_solo ? "toggle-on" : ""}`}
              style={{ flex: 1 }}
              onClick={() => onSetChannel(1, { solo: !snapshot.dj2_solo })}
            >
              SOLO
            </button>
          </div>
        </div>

        {/* Master Bus -> OBS / Stream Output */}
        <div className="mixer-strip master">
          <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
            <strong>B2B MASTER BUS</strong>
            <span className="mono" style={{ fontSize: 12, color: "var(--accent)" }}>
              {snapshot.master_gain_db.toFixed(1)} dB
            </span>
          </div>
          <StereoMeterBar meter={snapshot.master_meter} />
          <input
            aria-label="Master Gain"
            className="fader"
            type="range"
            min={-60}
            max={12}
            step={0.5}
            value={Math.max(-60, snapshot.master_gain_db)}
            onChange={(e) => onSetMaster({ gainDb: parseFloat(e.target.value) })}
          />
          <div style={{ display: "flex", gap: 8 }}>
            <button
              type="button"
              className={`btn ${snapshot.master_muted ? "danger" : ""}`}
              style={{ flex: 1 }}
              onClick={() => onSetMaster({ muted: !snapshot.master_muted })}
            >
              {snapshot.master_muted ? "MASTER MUTED" : "MUTE"}
            </button>
            <button
              type="button"
              className={`btn ${snapshot.limiter_enabled ? "primary" : ""}`}
              style={{ flex: 1 }}
              onClick={() => onSetMaster({ limiterEnabled: !snapshot.limiter_enabled })}
            >
              LIMITER {snapshot.limiter_enabled ? "ON" : "OFF"}
            </button>
          </div>
          <div
            style={{
              display: "flex",
              justifyContent: "space-between",
              alignItems: "center",
              fontSize: 12,
              color: "var(--text-secondary)",
            }}
          >
            <span className="mono">
              Limiter GR: {snapshot.limiter_gr_db.toFixed(1)} dB
            </span>
            <button type="button" className="btn" onClick={onClearClips}>
              Clear Clips
            </button>
          </div>
        </div>
      </div>

      {/* Dedicated 3-Mode Local Booth Monitor Card (live-synced with Audio Wizard Step 2) */}
      <BoothMonitorCard
        snapshot={snapshot}
        monitorOutputLabel={monitorOutputLabel}
        onSetMonitorConfig={onSetMonitorConfig}
        onChangeOutput={onChangeMonitorOutput}
      />

      {/* Dedicated DJ Booth Talkback & Toggleable On-Air Mic Card */}
      <BoothTalkbackCard
        snapshot={snapshot}
        inputDevices={inputDevices}
        selectedDjInputId={selectedDjInputId}
        onSelectMicDevice={onSelectMicDevice}
        onSetTalkbackConfig={onSetTalkbackConfig}
        onPanicMute={onPanicMuteTalkback}
      />

      {/* OBS & Stream Output + Explicit 3-Track Recording Controls */}
      <div className="grid-2">
        <div className="card">
          <h2>OBS &amp; Stream Output</h2>
          <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
            <div className={broadcastPillClass}>{snapshot.livestream_label}</div>
            <div style={{ fontSize: 12.5, color: "var(--text-secondary)" }}>
              Destination: <strong className="mono">{activeDestinationLabel}</strong> (48 kHz Stereo)
            </div>
            <div style={{ fontSize: 12, color: "var(--text-muted)" }}>
              OBS Studio: {snapshot.obs_detected ? "Detected" : "Not running"} • OBS Source:{" "}
              <strong className="mono">{obsSourceLabel}</strong>
            </div>

            {snapshot.broadcast_feedback_blocked && (
              <div className="error-banner" style={{ fontSize: 12 }}>
                Broadcast output paused to block a loopback feedback loop (same device as DJ capture
                input). Pick {cableHint} or a separate output in Step 5.
              </div>
            )}

            {!snapshot.broadcast_feedback_blocked && snapshot.broadcast_same_as_monitor && (
              <div className="warn-banner" style={{ fontSize: 12 }}>
                Broadcast Output and Local Booth Monitor are set to the same playback device. Pick{" "}
                {cableHint} or a separate output to avoid double headphone volume.
              </div>
            )}

            <div style={{ display: "flex", gap: 8, flexWrap: "wrap", marginTop: 2 }}>
              <button type="button" className="btn" onClick={onChangeBroadcastOutput}>
                Change OBS Output...
              </button>
              <button
                type="button"
                className="btn primary"
                disabled={snapshot.session_active || snapshot.broadcast_test_tone_active}
                title={
                  snapshot.session_active
                    ? "Disabled while live session is active"
                    : "Plays a soft -12 dBFS Left -> Right check pulse into OBS & Master Meter"
                }
                onClick={onTriggerTestTone}
              >
                {snapshot.broadcast_test_tone_active
                  ? "Playing L -> R Pulse..."
                  : "Test OBS Feed (2s L/R)"}
              </button>
            </div>
          </div>
        </div>

        <div className="card">
          <h2>Multitrack Recording (3 Independent Tracks)</h2>
          <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
            <div style={{ fontSize: 12.5, color: "var(--text-secondary)" }}>
              Records Track 1 (DJ 1), Track 2 (DJ 2), and Track 3 (Combined Master) on a common
              48 kHz timeline with crash-safe header flushing. Recording never starts automatically.
            </div>
            <div style={{ display: "flex", gap: 10, alignItems: "center", flexWrap: "wrap" }}>
              <select
                className="select"
                value={recFormat}
                disabled={snapshot.recording_active}
                onChange={(e) => setRecFormat(e.target.value)}
                style={{ maxWidth: 210 }}
              >
                <option value="wav_float32">WAV 32-bit Float (Recommended)</option>
                <option value="wav_pcm24">WAV 24-bit PCM</option>
                <option value="flac_24bit">FLAC 24-bit Lossless</option>
              </select>
              {!snapshot.recording_active ? (
                <button
                  type="button"
                  className="btn danger"
                  onClick={() => onStartRecording(recFormat)}
                >
                  Start 3-Track Recording
                </button>
              ) : (
                <button type="button" className="btn primary" onClick={onStopRecording}>
                  Stop Recording ({recSeconds}s)
                </button>
              )}
            </div>
          </div>
        </div>
      </div>
    </div>
  );
};
