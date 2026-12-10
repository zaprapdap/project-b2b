// SPDX-License-Identifier: GPL-3.0-or-later
import React from "react";
import type { DjAppPresetId, DjCompatDto, EngineSnapshotDto } from "../types/engine";

interface Props {
  snapshot: EngineSnapshotDto;
  compatibility: DjCompatDto[];
  platform: string;
  preferredDjApp: DjAppPresetId;
  onSelectDjApp: (appId: DjAppPresetId) => void;
  onToggleLink: (enabled: boolean) => void;
  onSetSync: (role: string, tempoFollowing: boolean, syncMode: string) => void;
  onHandoffTempoLead: (action: "take" | "pass") => void;
  onRelockToPartner: () => void;
}

const PROVENANCE_LABELS: Record<string, string> = {
  direct_app_api: "Direct DJ App API",
  local_link_bridge: "Local Ableton Link",
  audio_analysis: "Real-Time Audio BPM",
  estimated: "Estimated",
  unavailable: "Waiting for signal",
};

interface LinkSetupGuide {
  id: Exclude<DjAppPresetId, "other">;
  label: string;
  title: string;
  supportsLink: boolean;
  stepsMac: string[];
  stepsWin: string[];
}

const LINK_GUIDES: LinkSetupGuide[] = [
  {
    id: "djay_pro",
    label: "djay Pro",
    title: "Algoriddim djay Pro — 3-Step Ableton Link Checklist",
    supportsLink: true,
    stepsMac: [
      "Click the Main Volume icon (top-right) or Settings (⌘,) -> Ableton Link -> toggle Ableton Link ON.",
      "Turn Deck SYNC ON (required! Turning Link on alone will not lock tempo until SYNC is lit blue).",
      "Recommended: Settings -> General -> Sync Mode -> BPM Only (prevents phase jumps with Neural Mix & Fluid Beatgrid).",
    ],
    stepsWin: [
      "Open the ≡ menu (top-left) -> Ableton Link (under Main Volume) -> toggle Ableton Link ON.",
      "Turn Deck SYNC ON (required! Enabling Link alone will not lock your deck until SYNC is active).",
      "Recommended: Settings -> General -> Sync Mode -> BPM Only (smooth tempo lock with Neural Mix & Fluid Beatgrid).",
    ],
  },
  {
    id: "rekordbox",
    label: "Rekordbox",
    title: "Rekordbox (Performance Mode) — 3-Step Ableton Link Checklist",
    supportsLink: true,
    stepsMac: [
      "Switch to Performance Mode and click the LINK button in the top-left toolbar (or Preferences -> Controller -> Ableton Link).",
      "Confirm B2B Connect's header badge turns green: '1 local Link app connected'.",
      "Enable BEAT SYNC on your active deck to lead or follow BPM cleanly.",
    ],
    stepsWin: [
      "Switch to Performance Mode and click the LINK button in the top-left toolbar (or Preferences -> Controller -> Ableton Link).",
      "If Windows Firewall prompts, allow Private/Local network discovery so Link peers can shake hands.",
      "Enable BEAT SYNC on your active deck to lead or follow BPM cleanly.",
    ],
  },
  {
    id: "serato",
    label: "Serato DJ Pro",
    title: "Serato DJ Pro — 3-Step Ableton Link Checklist",
    supportsLink: true,
    stepsMac: [
      "Open Setup -> Sync -> enable 'Show Ableton Link' and click the LINK button in the top bar.",
      "Confirm B2B Connect shows '1 local Link app connected'.",
      "Turn Deck SYNC ON (Simple Sync recommended for remote BPM lock).",
    ],
    stepsWin: [
      "Open Setup -> Sync -> enable 'Show Ableton Link' and click the LINK button in the top bar.",
      "Allow local network access if prompted by Windows Defender Firewall.",
      "Turn Deck SYNC ON (Simple Sync recommended for remote BPM lock).",
    ],
  },
  {
    id: "traktor",
    label: "Traktor Pro",
    title: "Traktor Pro — 3-Step Ableton Link Checklist",
    supportsLink: true,
    stepsMac: [
      "Open the Master Clock panel (metronome icon top-left) and click LINK so it lights up.",
      "Confirm B2B Connect shows '1 local Link app connected'.",
      "Engage Deck SYNC on decks you want locked to the shared BPM.",
    ],
    stepsWin: [
      "Open the Master Clock panel (metronome icon top-left) and click LINK so it lights up.",
      "Confirm B2B Connect shows '1 local Link app connected'.",
      "Engage Deck SYNC on decks you want locked to the shared BPM.",
    ],
  },
  {
    id: "virtualdj",
    label: "VirtualDJ",
    title: "VirtualDJ — 3-Step Ableton Link Checklist",
    supportsLink: true,
    stepsMac: [
      "Open Settings -> Options -> search 'abletonLink' and switch Ableton Link ON (or click LINK in the master panel).",
      "Confirm B2B Connect shows '1 local Link app connected'.",
      "Turn Deck SYNC ON to lock tempo smoothly with your remote partner.",
    ],
    stepsWin: [
      "Open Settings -> Options -> search 'abletonLink' and switch Ableton Link ON (or click LINK in the master panel).",
      "Confirm B2B Connect shows '1 local Link app connected'.",
      "Turn Deck SYNC ON to lock tempo smoothly with your remote partner.",
    ],
  },
  {
    id: "mixxx",
    label: "Mixxx",
    title: "Mixxx — Direct Bridge & Audio BPM Guide",
    supportsLink: false,
    stepsMac: [
      "Mixxx does not include built-in Ableton Link; use B2B Connect's bundled Mixxx script (B2BConnect.scripts.js) or universal Audio BPM Analysis.",
      "In Tempo Lead mode, B2B Connect automatically detects BPM from your stereo audio if no direct bridge is active.",
      "Your partner using djay Pro, Rekordbox, Serato, Traktor, or VirtualDJ can still lock their Ableton Link tempo to you!",
    ],
    stepsWin: [
      "Mixxx does not include built-in Ableton Link; use B2B Connect's bundled Mixxx script (B2BConnect.scripts.js) or universal Audio BPM Analysis.",
      "In Tempo Lead mode, B2B Connect automatically detects BPM from your stereo audio if no direct bridge is active.",
      "Your partner using djay Pro, Rekordbox, Serato, Traktor, or VirtualDJ can still lock their Ableton Link tempo to you!",
    ],
  },
];

export const SyncPanel: React.FC<Props> = ({
  snapshot,
  compatibility,
  platform,
  preferredDjApp,
  onSelectDjApp,
  onToggleLink,
  onSetSync,
  onHandoffTempoLead,
  onRelockToPartner,
}) => {
  const activeGuideId: Exclude<DjAppPresetId, "other"> =
    preferredDjApp === "other" ? "djay_pro" : preferredDjApp;
  const activeGuide =
    LINK_GUIDES.find((g) => g.id === activeGuideId) ?? LINK_GUIDES[0];
  const isWindows = platform === "windows";
  const isMac = platform === "macos";
  const guideSteps = isWindows ? activeGuide.stepsWin : activeGuide.stepsMac;

  const displayBpm =
    snapshot.sync_bpm > 0
      ? snapshot.sync_bpm
      : snapshot.link_enabled && snapshot.link_peers_connected > 0
        ? snapshot.link_local_bpm
        : 0;

  const hasBarPosition = snapshot.sync_bar_position !== null;
  const activeBeat =
    snapshot.sync_bar_position !== null
      ? Math.floor(snapshot.sync_bar_position) % 4
      : snapshot.sync_beat_phase < 0.25
        ? 0
        : -1;
  const phasePct = Math.max(0, Math.min(100, snapshot.sync_beat_phase * 100));

  const peerPillClass = !snapshot.link_enabled
    ? "pill"
    : snapshot.link_peers_connected > 0
      ? "pill ok"
      : "pill warn";
  const peerPillText = !snapshot.link_enabled
    ? "○ Ableton Link Off"
    : snapshot.link_peers_connected === 0
      ? "○ Listening for local Link app…"
      : snapshot.link_peers_connected === 1
        ? "● 1 local Link app connected"
        : `● ${snapshot.link_peers_connected} local Link apps connected`;

  const clockPct = Math.round(snapshot.sync_clock_quality * 100);
  const clockLabel =
    clockPct >= 75 ? "Tight" : clockPct >= 40 ? "Fair" : "Acquiring";

  const latencyMs = snapshot.estimated_total_audio_latency_ms;
  let coachClass = "coach-bar";
  let coachText =
    "Turn Ableton Link Bridge ON and pick Tempo Lead or Follow Partner. Turning Sync off never interrupts music, OBS, or recording.";

  if (!snapshot.session_active) {
    if (snapshot.link_enabled && snapshot.link_peers_connected > 0) {
      coachClass = "coach-bar tight";
      coachText =
        "Solo Soundcheck Active — your local DJ app is connected via Ableton Link! Connect a partner to bridge this BPM over the Internet.";
    } else if (snapshot.link_enabled) {
      coachClass = "coach-bar moderate";
      coachText = isWindows
        ? "Listening on your PC — enable Ableton Link inside your DJ app (and allow local network discovery if Windows Firewall prompts)."
        : isMac
          ? "Listening on your Mac — enable Ableton Link inside your DJ app (and allow Local Network permission if macOS prompts)."
          : "Listening on your local network — enable Ableton Link inside your DJ app (ensure local multicast traffic is permitted).";
    }
  } else if (latencyMs !== null) {
    if (latencyMs < 35) {
      coachClass = "coach-bar tight";
      coachText = `Ultra-low audio delay (~${Math.round(latencyMs)} ms): both Sync BPM Only and Sync BPM + Beat Phase feel tight.`;
    } else if (latencyMs <= 90) {
      coachClass = "coach-bar moderate";
      coachText = `Audible delay ~${Math.round(latencyMs)} ms: BPM locks 100% cleanly across booths; cue your drop on the beat by ear & jogwheel nudge.`;
    } else {
      coachClass = "coach-bar high";
      coachText = `Audible delay ~${Math.round(latencyMs)} ms: Stick to Sync BPM Only and cue transitions by ear (Ableton Link locks BPM, not network travel time).`;
    }
  }

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 16 }}>
      <div className="card">
        <div
          style={{
            display: "flex",
            justifyContent: "space-between",
            alignItems: "center",
            gap: 12,
            flexWrap: "wrap",
            marginBottom: 10,
          }}
        >
          <h2 style={{ marginBottom: 0 }}>Live Tempo &amp; Ableton Link Bridge</h2>
          <span className={peerPillClass}>{peerPillText}</span>
        </div>

        <p style={{ color: "var(--text-secondary)", marginBottom: 14, fontSize: 13 }}>
          Synchronization runs on a separate encrypted channel completely independent of audio.
          Turning it off has zero effect on streaming, Master Mixing, OBS, or recording.
        </p>

        {/* Primary Booth Controls Row */}
        <div
          style={{
            display: "flex",
            gap: 16,
            alignItems: "flex-end",
            flexWrap: "wrap",
            marginBottom: 14,
          }}
        >
          <div>
            <span className="field-label">Local DJ App Bridge</span>
            <button
              type="button"
              className={`btn ${snapshot.link_enabled ? "primary" : ""}`}
              onClick={() => onToggleLink(!snapshot.link_enabled)}
            >
              Ableton Link Bridge: {snapshot.link_enabled ? "ON" : "OFF"}
            </button>
          </div>

          <div>
            <span className="field-label">Who sets the tempo?</span>
            <div className="segmented-group">
              {(
                [
                  ["off", "Off"],
                  ["master", "Tempo Lead"],
                  ["follower", "Follow Partner"],
                ] as const
              ).map(([roleId, label]) => (
                <button
                  key={roleId}
                  type="button"
                  className={`btn ${snapshot.sync_role === roleId ? "primary" : ""}`}
                  onClick={() =>
                    onSetSync(
                      roleId,
                      roleId === "follower" ? true : snapshot.sync_tempo_following,
                      snapshot.sync_mode
                    )
                  }
                >
                  {label}
                </button>
              ))}
            </div>
          </div>

          {snapshot.session_active && snapshot.sync_role !== "off" && (
            <div>
              <span className="field-label">1-Click Handoff</span>
              {snapshot.sync_role === "follower" ? (
                <button
                  type="button"
                  className="btn toggle-on"
                  onClick={() => onHandoffTempoLead("take")}
                >
                  Take Tempo Lead
                </button>
              ) : (
                <button
                  type="button"
                  className="btn"
                  onClick={() => onHandoffTempoLead("pass")}
                >
                  Pass Lead -&gt;
                </button>
              )}
            </div>
          )}
        </div>

        {/* Sync Mode Selector */}
        <div style={{ marginBottom: 12 }}>
          <span className="field-label">WAN Sync Mode</span>
          <div className="segmented-group">
            <button
              type="button"
              className={`btn ${snapshot.sync_mode === "bpm_only" ? "primary" : ""}`}
              disabled={snapshot.sync_role === "off"}
              onClick={() =>
                onSetSync(snapshot.sync_role, true, "bpm_only")
              }
            >
              Sync BPM Only (Recommended)
            </button>
            <button
              type="button"
              className={`btn ${snapshot.sync_mode === "bpm_and_beat_phase" ? "primary" : ""}`}
              disabled={snapshot.sync_role === "off"}
              onClick={() =>
                onSetSync(snapshot.sync_role, true, "bpm_and_beat_phase")
              }
            >
              Sync BPM + Beat Phase
            </button>
          </div>
        </div>

        {/* Dynamic Latency / Soundcheck Coach */}
        <div className={coachClass}>{coachText}</div>

        {/* Gentle Local Pitch-Fader Override Banner */}
        {snapshot.link_override_paused && (
          <div
            className="warn-banner"
            style={{
              marginTop: 12,
              display: "flex",
              justifyContent: "space-between",
              alignItems: "center",
              gap: 12,
              flexWrap: "wrap",
            }}
          >
            <span>
              Your local deck moved to{" "}
              <strong className="mono">
                {snapshot.link_local_override_bpm
                  ? `${snapshot.link_local_override_bpm.toFixed(2)} BPM`
                  : "a new tempo"}
              </strong>{" "}
              — remote forcing paused so B2B Connect never fights your pitch fader.
            </span>
            <div style={{ display: "flex", gap: 8 }}>
              <button
                type="button"
                className="btn primary"
                onClick={onRelockToPartner}
              >
                Re-Lock to Partner
              </button>
              <button
                type="button"
                className="btn"
                onClick={() => onHandoffTempoLead("take")}
              >
                Take Tempo Lead
              </button>
            </div>
          </div>
        )}

        {/* Booth-Readable BPM & Telemetry Grid */}
        <div className="grid-2" style={{ marginTop: 16 }}>
          <div className="mixer-strip">
            <div
              style={{
                display: "flex",
                justifyContent: "space-between",
                alignItems: "baseline",
              }}
            >
              <span className="field-label" style={{ marginBottom: 0 }}>
                {snapshot.session_active ? "Shared Session BPM" : "Local Link Soundcheck BPM"}
              </span>
              <span className="mono" style={{ fontSize: 11.5, color: "var(--text-muted)" }}>
                {hasBarPosition ? "4/4 Bar" : "Beat Pulse"}
              </span>
            </div>

            <div className="mono" style={{ fontSize: 38, fontWeight: 700, color: "var(--accent)", lineHeight: 1.1 }}>
              {displayBpm > 0 ? displayBpm.toFixed(2) : "--.--"}{" "}
              <span style={{ fontSize: 14, color: "var(--text-secondary)", fontWeight: 600 }}>
                BPM
              </span>
            </div>

            <div
              className="beat-dots"
              aria-label={hasBarPosition ? "4-beat bar phase (Beat 1 highlighted)" : "Beat pulse"}
            >
              {(hasBarPosition ? [0, 1, 2, 3] : [0]).map((b) => (
                <div
                  key={b}
                  className={`beat-dot ${b === 0 ? "downbeat" : ""} ${
                    displayBpm > 0 && activeBeat === b ? "lit" : ""
                  }`}
                  title={
                    hasBarPosition
                      ? b === 0
                        ? "Beat 1 (Downbeat)"
                        : `Beat ${b + 1}`
                      : "Beat Pulse"
                  }
                />
              ))}
            </div>

            <div className="phase-sweep-track" aria-hidden="true">
              <div
                className="phase-sweep-fill"
                style={{ width: `${displayBpm > 0 ? phasePct : 0}%` }}
              />
            </div>
          </div>

          <div className="mixer-strip">
            <span className="field-label" style={{ marginBottom: 0 }}>
              Booth Sync Status
            </span>
            <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: 10 }}>
              <div>
                <span className="field-label">Timing Source</span>
                <strong>
                  {PROVENANCE_LABELS[snapshot.sync_provenance] ?? snapshot.sync_provenance}
                </strong>
              </div>
              <div>
                <span className="field-label">Clock Lock</span>
                <strong className="mono">
                  {displayBpm > 0 ? `${clockLabel} (${clockPct}%)` : "Idle"}
                </strong>
              </div>
              <div>
                <span className="field-label">Local Link Tempo</span>
                <strong className="mono">
                  {snapshot.link_enabled && snapshot.link_local_bpm > 0
                    ? `${snapshot.link_local_bpm.toFixed(2)} BPM`
                    : "—"}
                </strong>
              </div>
              <div>
                <span className="field-label">Confidence</span>
                <strong className="mono">
                  {Math.round(snapshot.sync_confidence * 100)}%
                </strong>
              </div>
            </div>
          </div>
        </div>
      </div>

      {/* Quick Per-App Setup Cards + Collapsible Full Compatibility Matrix */}
      <div className="card">
        <div
          style={{
            display: "flex",
            justifyContent: "space-between",
            alignItems: "center",
            gap: 10,
            flexWrap: "wrap",
            marginBottom: 12,
          }}
        >
          <h2 style={{ marginBottom: 0 }}>Quick DJ App Link Setup</h2>
          <span className="pill mono" style={{ fontSize: 11.5 }}>
            OS: {isWindows ? "Windows" : platform === "macos" ? "macOS" : "Linux"}
          </span>
        </div>

        <div className="wizard-steps" style={{ marginBottom: 12 }}>
          {LINK_GUIDES.map((g) => (
            <button
              key={g.id}
              type="button"
              className={`wizard-pill ${activeGuide.id === g.id ? "active" : ""}`}
              onClick={() => onSelectDjApp(g.id)}
            >
              {g.label}
            </button>
          ))}
        </div>

        <div className="app-guide-card">
          <h3>{activeGuide.title}</h3>
          <ol>
            {guideSteps.map((stepText, idx) => (
              <li key={idx}>{stepText}</li>
            ))}
          </ol>
        </div>

        <details className="compat-details">
          <summary>
            View Full DJ Software Compatibility Matrix (Honest Technical Capabilities)
          </summary>
          <table className="compat-table">
            <thead>
              <tr>
                <th>DJ Software</th>
                <th>Universal Audio</th>
                <th>Direct BPM API</th>
                <th>Ableton Link (Local)</th>
                <th>MIDI Clock</th>
                <th>Honest Notes</th>
              </tr>
            </thead>
            <tbody>
              {compatibility.map((c) => (
                <tr key={c.display_name}>
                  <td>
                    <strong>{c.display_name}</strong>
                  </td>
                  <td>{c.universal_audio_supported ? "Yes" : "No"}</td>
                  <td>{c.direct_bpm_api ? "Yes" : "No"}</td>
                  <td>{c.supports_ableton_link_local ? "Yes" : "No"}</td>
                  <td>{c.supports_midi_clock ? "Yes" : "No"}</td>
                  <td style={{ color: "var(--text-secondary)" }}>{c.honest_notes}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </details>
      </div>
    </div>
  );
};
