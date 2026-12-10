// SPDX-License-Identifier: GPL-3.0-or-later
import React from "react";
import type { DjCompatDto, EngineSnapshotDto } from "../types/engine";

interface Props {
  snapshot: EngineSnapshotDto;
  compatibility: DjCompatDto[];
  onSetSync: (role: string, tempoFollowing: boolean) => void;
}

const PROVENANCE_LABELS: Record<string, string> = {
  direct_app_api: "Direct DJ Application API",
  local_link_bridge: "Local Ableton Link Bridge",
  audio_analysis: "Derived from Real-Time Audio Analysis",
  estimated: "Estimated",
  unavailable: "Unavailable",
};

export const SyncPanel: React.FC<Props> = ({ snapshot, compatibility, onSetSync }) => {
  const activeBeat =
    snapshot.sync_bar_position !== null
      ? Math.floor(snapshot.sync_bar_position) % 4
      : Math.floor(snapshot.sync_beat_phase * 4) % 4;

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 16 }}>
      <div className="card">
        <h2>Optional Musical Synchronization (Independent of Audio)</h2>
        <p style={{ color: "var(--text-secondary)", marginBottom: 14 }}>
          Synchronization runs on a separate encrypted channel. Turning Sync off has zero effect
          on audio streaming, Master Mixing, or recording.
        </p>

        <div style={{ display: "flex", gap: 10, alignItems: "center", flexWrap: "wrap" }}>
          {(["off", "master", "follower"] as const).map((r) => (
            <button
              key={r}
              type="button"
              className={`btn ${snapshot.sync_role === r ? "primary" : ""}`}
              onClick={() => onSetSync(r, snapshot.sync_tempo_following)}
            >
              Role: {r.toUpperCase()}
            </button>
          ))}

          <label style={{ display: "inline-flex", alignItems: "center", gap: 8, marginLeft: 12 }}>
            <input
              type="checkbox"
              checked={snapshot.sync_tempo_following}
              disabled={snapshot.sync_role !== "follower"}
              onChange={(e) => onSetSync(snapshot.sync_role, e.target.checked)}
            />
            <span>Enable Smooth Tempo Following</span>
          </label>
        </div>

        <div className="grid-3" style={{ marginTop: 18 }}>
          <div className="mixer-strip">
            <span className="field-label">Shared BPM</span>
            <div className="mono" style={{ fontSize: 30, fontWeight: 700, color: "var(--accent)" }}>
              {snapshot.sync_bpm > 0 ? snapshot.sync_bpm.toFixed(2) : "--.--"}
            </div>
            <div className="beat-dots" aria-label="4-beat bar phase">
              {[0, 1, 2, 3].map((b) => (
                <div
                  key={b}
                  className={`beat-dot ${snapshot.sync_bpm > 0 && activeBeat === b ? "lit" : ""}`}
                />
              ))}
            </div>
          </div>

          <div className="mixer-strip">
            <span className="field-label">Timing Provenance (Honest Source)</span>
            <strong>{PROVENANCE_LABELS[snapshot.sync_provenance] ?? snapshot.sync_provenance}</strong>
            <span className="mono" style={{ fontSize: 12, color: "var(--text-secondary)" }}>
              Clock Lock Quality: {Math.round(snapshot.sync_clock_quality * 100)}%
            </span>
          </div>

          <div className="mixer-strip">
            <span className="field-label">Sync Confidence</span>
            <div className="mono" style={{ fontSize: 24, fontWeight: 700 }}>
              {Math.round(snapshot.sync_confidence * 100)}%
            </div>
            <span style={{ fontSize: 12, color: "var(--text-muted)" }}>
              Phase: {snapshot.sync_beat_phase.toFixed(2)}
            </span>
          </div>
        </div>
      </div>

      <div className="card">
        <h2>DJ Software Integration Matrix (Honest Capabilities)</h2>
        <table className="compat-table">
          <thead>
            <tr>
              <th>DJ Software</th>
              <th>Universal Audio</th>
              <th>Direct BPM API</th>
              <th>Ableton Link (Local)</th>
              <th>MIDI Clock</th>
              <th>Integration Notes</th>
            </tr>
          </thead>
          <tbody>
            {compatibility.map((c) => (
              <tr key={c.display_name}>
                <td><strong>{c.display_name}</strong></td>
                <td>{c.universal_audio_supported ? "Yes" : "No"}</td>
                <td>{c.direct_bpm_api ? "Yes" : "No"}</td>
                <td>{c.supports_ableton_link_local ? "Yes" : "No"}</td>
                <td>{c.supports_midi_clock ? "Yes" : "No"}</td>
                <td style={{ color: "var(--text-secondary)" }}>{c.honest_notes}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
};
