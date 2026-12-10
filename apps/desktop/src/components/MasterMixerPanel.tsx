// SPDX-License-Identifier: GPL-3.0-or-later
import React, { useEffect, useState } from "react";
import type { EngineSnapshotDto } from "../types/engine";
import { StereoMeterBar } from "./StereoMeterBar";

interface Props {
  snapshot: EngineSnapshotDto;
  onSetChannel: (
    idx: number,
    patch: { gainDb?: number; muted?: boolean; solo?: boolean }
  ) => void;
  onSetMaster: (patch: {
    gainDb?: number;
    muted?: boolean;
    limiterEnabled?: boolean;
  }) => void;
  onClearClips: () => void;
  onStartRecording: (format: string) => void;
  onStopRecording: () => void;
}

export const MasterMixerPanel: React.FC<Props> = ({
  snapshot,
  onSetChannel,
  onSetMaster,
  onClearClips,
  onStartRecording,
  onStopRecording,
}) => {
  const [recFormat, setRecFormat] = useState<string>(snapshot.recording_format || "wav_float32");

  useEffect(() => {
    if (snapshot.recording_format) {
      setRecFormat(snapshot.recording_format);
    }
  }, [snapshot.recording_format]);

  const recSeconds = (snapshot.recording_frames / 48000).toFixed(1);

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

        {/* Master Bus -> B2B Master Virtual Audio Device */}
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

      {/* Livestream B2B Master Status + Explicit 3-Track Recording Controls */}
      <div className="grid-2">
        <div className="card">
          <h2>B2B Master Livestream Output</h2>
          <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
            <div className={snapshot.livestream_audio_active ? "pill ok" : "pill warn"}>
              {snapshot.livestream_label}
            </div>
            <div style={{ fontSize: 12.5, color: "var(--text-secondary)" }}>
              Output Device: <strong className="mono">B2B Master</strong> (48 kHz 32-bit Float Stereo)
            </div>
            <div style={{ fontSize: 12, color: "var(--text-muted)" }}>
              OBS Process Detected: {snapshot.obs_detected ? "Yes" : "No"} • Virtual Driver
              Installed: {snapshot.b2b_master_installed ? "Yes" : "Not detected"}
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
            <div style={{ display: "flex", gap: 10, alignItems: "center" }}>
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
