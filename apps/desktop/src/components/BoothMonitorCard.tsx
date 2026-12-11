// SPDX-License-Identifier: GPL-3.0-or-later
import React from "react";
import type { EngineSnapshotDto, MonitorConfigPatch, MonitorMode } from "../types/engine";

interface Props {
  snapshot: EngineSnapshotDto;
  monitorOutputLabel: string;
  onSetMonitorConfig: (patch: MonitorConfigPatch) => void;
  onChangeOutput?: () => void;
  compact?: boolean;
}

export const BoothMonitorCard: React.FC<Props> = ({
  snapshot,
  monitorOutputLabel,
  onSetMonitorConfig,
  onChangeOutput,
  compact = false,
}) => {
  const mode: MonitorMode =
    snapshot.monitor_mode === "master_mix" || snapshot.monitor_mode === "custom_mix"
      ? snapshot.monitor_mode
      : "partner_only";

  return (
    <div className="card" style={compact ? { padding: 14, background: "var(--bg-elevated)" } : undefined}>
      <div
        style={{
          display: "flex",
          justifyContent: "space-between",
          alignItems: "center",
          flexWrap: "wrap",
          gap: 10,
          marginBottom: 10,
        }}
      >
        <div>
          <h2 style={{ marginBottom: 2 }}>Booth Monitor (What You Hear Locally)</h2>
          <div style={{ fontSize: 12, color: "var(--text-secondary)" }}>
            Output: <strong className="mono">{monitorOutputLabel}</strong>
          </div>
        </div>
        <div style={{ display: "flex", gap: 8, alignItems: "center" }}>
          <button
            type="button"
            className={`btn ${snapshot.monitor_muted ? "danger" : ""}`}
            onClick={() => onSetMonitorConfig({ muted: !snapshot.monitor_muted })}
          >
            {snapshot.monitor_muted ? "MONITOR MUTED" : "Mute Monitor"}
          </button>
          {onChangeOutput && (
            <button type="button" className="btn" onClick={onChangeOutput}>
              Change Output...
            </button>
          )}
        </div>
      </div>

      {/* 3-Mode Booth Source Selector */}
      <div className="mode-pill-group" role="radiogroup" aria-label="Local Booth Monitor Source">
        {(
          [
            {
              id: "partner_only",
              title: "Partner Only",
              subtitle: "Zero-echo club default",
            },
            {
              id: "master_mix",
              title: "Master Mix",
              subtitle: "Exact OBS mix (works solo)",
            },
            {
              id: "custom_mix",
              title: "Custom Mix",
              subtitle: "Independent partner + booth",
            },
          ] as { id: MonitorMode; title: string; subtitle: string }[]
        ).map((opt) => (
          <button
            key={opt.id}
            type="button"
            role="radio"
            aria-checked={mode === opt.id}
            className={`mode-pill-btn ${mode === opt.id ? "active" : ""}`}
            onClick={() => onSetMonitorConfig({ mode: opt.id })}
          >
            <span style={{ fontWeight: 700 }}>{opt.title}</span>
            <span style={{ fontSize: 11, opacity: 0.8 }}>{opt.subtitle}</span>
          </button>
        ))}
      </div>

      {/* Automatic Feedback-Loop Ear Protection Banner */}
      {snapshot.monitor_feedback_blocked && (
        <div className="error-banner" style={{ marginTop: 12 }}>
          <strong>Feedback Loop Blocked (Ear Protection Active)</strong>
          <div style={{ marginTop: 4, fontSize: 12.5 }}>
            Your DJ Audio Input is capturing loopback from the exact same device selected as Local
            Monitoring Output (<strong>{monitorOutputLabel}</strong>). Local/Master monitoring is
            safely muted to prevent howling feedback.
          </div>
          <div style={{ display: "flex", gap: 8, marginTop: 10, flexWrap: "wrap" }}>
            <button
              type="button"
              className="btn primary"
              onClick={() => onSetMonitorConfig({ mode: "partner_only" })}
            >
              Back to Partner Only
            </button>
            {onChangeOutput && (
              <button type="button" className="btn" onClick={onChangeOutput}>
                Switch Monitor Output...
              </button>
            )}
          </div>
        </div>
      )}

      {!snapshot.monitor_feedback_blocked && snapshot.monitor_loopback_conflict && (
        <div className="warn-banner" style={{ marginTop: 12, fontSize: 12 }}>
          Loopback warning: your capture input loopbacks <strong>{monitorOutputLabel}</strong>.
          Even in <strong>Partner Only</strong> mode, your remote partner&apos;s audio will leak
          back into your capture stream (echoing back to them &amp; into OBS), and{" "}
          <strong>Master Mix</strong> / <strong>Hear My Local Booth</strong> will be muted to
          block howling. Pick a separate headphone/speaker output in Step 2.
        </div>
      )}

      {/* Contextual Mode Controls */}
      <div style={{ marginTop: 14, display: "flex", flexDirection: "column", gap: 12 }}>
        {mode === "partner_only" && (
          <div>
            <label className="field-label" htmlFor="booth-mon-partner">
              Incoming Remote Partner Level:{" "}
              <span className="mono">{snapshot.remote_monitor_gain_db.toFixed(1)} dB</span>
            </label>
            <input
              id="booth-mon-partner"
              className="fader"
              type="range"
              min={-60}
              max={12}
              step={0.5}
              value={Math.max(-60, snapshot.remote_monitor_gain_db)}
              onChange={(e) =>
                onSetMonitorConfig({ remoteGainDb: parseFloat(e.target.value) })
              }
            />
            <div style={{ fontSize: 12, color: "var(--text-muted)", marginTop: 4 }}>
              Zero-echo club mode — hear only your remote partner while monitoring your own decks
              directly through your DJ controller headphones.
            </div>
          </div>
        )}

        {mode === "master_mix" && (
          <div>
            <label className="field-label" htmlFor="booth-mon-master">
              Master Mix Monitor Level:{" "}
              <span className="mono">{snapshot.master_monitor_gain_db.toFixed(1)} dB</span>
            </label>
            <input
              id="booth-mon-master"
              className="fader"
              type="range"
              min={-60}
              max={12}
              step={0.5}
              value={Math.max(-60, snapshot.master_monitor_gain_db)}
              onChange={(e) =>
                onSetMonitorConfig({ masterGainDb: parseFloat(e.target.value) })
              }
            />
            <div style={{ fontSize: 12, color: "var(--text-muted)", marginTop: 4 }}>
              Auditioning the exact post-fader, post-limiter combined Master Bus (DJ 1 + DJ 2) that
              OBS Studio &amp; listeners hear. Works immediately for solo soundchecks too.
            </div>
          </div>
        )}

        {mode === "custom_mix" && (
          <div className="grid-2">
            <div className="custom-monitor-channel">
              <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
                <label style={{ display: "flex", alignItems: "center", gap: 8, cursor: "pointer" }}>
                  <input
                    type="checkbox"
                    checked={snapshot.monitor_hear_remote}
                    onChange={(e) => onSetMonitorConfig({ hearRemote: e.target.checked })}
                  />
                  <strong>Hear Remote Partner</strong>
                </label>
                <span className="mono" style={{ fontSize: 12, color: "var(--accent)" }}>
                  {snapshot.remote_monitor_gain_db.toFixed(1)} dB
                </span>
              </div>
              <input
                aria-label="Custom Remote Partner Monitor Level"
                className="fader"
                type="range"
                min={-60}
                max={12}
                step={0.5}
                disabled={!snapshot.monitor_hear_remote}
                value={Math.max(-60, snapshot.remote_monitor_gain_db)}
                onChange={(e) =>
                  onSetMonitorConfig({ remoteGainDb: parseFloat(e.target.value) })
                }
              />
            </div>

            <div className="custom-monitor-channel">
              <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
                <label style={{ display: "flex", alignItems: "center", gap: 8, cursor: "pointer" }}>
                  <input
                    type="checkbox"
                    checked={snapshot.monitor_hear_local}
                    onChange={(e) => onSetMonitorConfig({ hearLocal: e.target.checked })}
                  />
                  <strong>Hear My Local Booth</strong>
                </label>
                <span className="mono" style={{ fontSize: 12, color: "var(--accent)" }}>
                  {snapshot.local_monitor_gain_db.toFixed(1)} dB
                </span>
              </div>
              <input
                aria-label="Custom Local Booth Monitor Level"
                className="fader"
                type="range"
                min={-60}
                max={12}
                step={0.5}
                disabled={!snapshot.monitor_hear_local}
                value={Math.max(-60, snapshot.local_monitor_gain_db)}
                onChange={(e) =>
                  onSetMonitorConfig({ localGainDb: parseFloat(e.target.value) })
                }
              />
            </div>
          </div>
        )}

        <div style={{ fontSize: 11.5, color: "var(--text-muted)" }}>
          Local Monitoring changes only what <strong>you</strong> hear — it never alters your Master
          Broadcast Output, OBS feed, or 3-track recording.
        </div>
      </div>
    </div>
  );
};
