// SPDX-License-Identifier: GPL-3.0-or-later
import React, { useState } from "react";
import type {
  DeviceInventoryDto,
  DiagnosticDto,
  DjAppPresetId,
  DriverInstallerStatusDto,
  EngineSnapshotDto,
} from "../types/engine";
import { StereoMeterBar } from "./StereoMeterBar";

interface Props {
  snapshot: EngineSnapshotDto;
  devices: DeviceInventoryDto;
  diagnostics: DiagnosticDto[];
  driverStatus: DriverInstallerStatusDto | null;
  driverBusy: boolean;
  selectedInput: string;
  selectedOutput: string;
  preferredDjApp: DjAppPresetId;
  onSelectDjApp: (appId: DjAppPresetId) => void;
  onSelectDevices: (inputId: string, outputId: string) => void;
  onSetRemoteMonitorGain: (gainDb: number) => void;
  onSetProfile: (profile: string) => void;
  onRunDiagnostics: () => void;
  onDriverAction: (action: "install" | "repair" | "uninstall") => void;
  onRefreshDriverStatus: () => void;
  onGoToSync: () => void;
}

const STEPS = [
  "1. DJ Audio Input",
  "2. Local Monitoring",
  "3. Incoming Signal",
  "4. Outgoing Stream",
  "5. B2B Master Device",
  "6. OBS Studio Check",
];

const DJ_APP_PILLS: { id: DjAppPresetId; label: string }[] = [
  { id: "djay_pro", label: "djay Pro" },
  { id: "rekordbox", label: "Rekordbox" },
  { id: "serato", label: "Serato DJ Pro" },
  { id: "traktor", label: "Traktor Pro" },
  { id: "virtualdj", label: "VirtualDJ" },
  { id: "mixxx", label: "Mixxx" },
  { id: "other", label: "Hardware / Other" },
];

function getAudioRoutingGuide(appId: DjAppPresetId, platform: string): {
  title: string;
  bullets: string[];
} {
  const isWin = platform === "windows";
  const isMac = platform === "macos";
  switch (appId) {
    case "djay_pro":
      return isWin
        ? {
            title: "Algoriddim djay Pro (Windows) Audio Routing",
            bullets: [
              "Best: pick your controller's USB Master/Rec loopback capture input below — OR route djay Pro Main Output to a shared 48 kHz Windows device and pick its [WASAPI Loopback] input.",
              "CRITICAL: Keep Split Output OFF in djay Pro Audio Setup so your partner & OBS receive true 48 kHz stereo and never hear your headphone Pre-Cue.",
            ],
          }
        : isMac
          ? {
              title: "Algoriddim djay Pro (macOS) Audio Routing",
              bullets: [
                "In djay Pro -> Settings (⌘,) -> Devices -> Audio Setup, set Main Output to your controller/loopback and Pre-Cueing to controller headphones (Ch 3–4).",
                "CRITICAL: Keep Split Output OFF so Master stays true 48 kHz stereo and headphone cue never leaks to your partner or OBS.",
              ],
            }
          : {
              title: "Algoriddim djay Pro (macOS / Windows) Audio Routing",
              bullets: [
                "djay Pro runs natively on macOS and Windows. Route Main Output to your controller/loopback and Pre-Cueing to headphones.",
                "CRITICAL: Keep Split Output OFF so Master stays true 48 kHz stereo with zero headphone cue bleed.",
              ],
            };
    case "rekordbox":
      return {
        title: "Rekordbox Audio Routing",
        bullets: [
          "In Rekordbox Preferences -> Audio, enable PC Master Out (or pick your controller's USB Master/Rec capture bus below).",
          "Keep sample rate at 48,000 Hz to match B2B Connect's internal 48 kHz stereo pipeline.",
        ],
      };
    case "serato":
      return {
        title: "Serato DJ Pro Audio Routing",
        bullets: [
          "Open Serato Settings -> Audio and enable 'Make Audio Available to Other Applications' (or capture your controller/interface hardware loopback).",
          "Select that stereo Master input below and keep headphones routed only to your controller's Cue output.",
        ],
      };
    case "traktor":
      return {
        title: "Traktor Pro Audio Routing",
        bullets: [
          "Route Traktor Output Master to your interface loopback or shared system output (48 kHz) while keeping Output Monitor on your headphones.",
          "Pick the matching stereo capture or loopback device below.",
        ],
      };
    case "virtualdj":
      return {
        title: "VirtualDJ Audio Routing",
        bullets: [
          "In VirtualDJ Settings -> Audio, send Master to your controller/shared 48 kHz output and Headphones to your cue channels.",
          "Select the controller loopback or WASAPI/Core Audio Master capture below.",
        ],
      };
    case "mixxx":
      return {
        title: "Mixxx Audio Routing",
        bullets: [
          "In Mixxx Preferences -> Sound Hardware, set Sample Rate to 48000 Hz and route Master to your capture/loopback device.",
          "Select the matching stereo input below (optional: install B2BConnect.scripts.js for direct Mixxx BPM telemetry).",
        ],
      };
    default:
      return {
        title: "Hardware Mixer / CDJs / Other DJ Software",
        bullets: [
          "Connect your mixer's Booth/Rec Out (stereo) to a USB audio interface line-in and select that stereo input below.",
          "Check Step 3 to confirm clean Left/Right stereo meters with zero red clip LEDs.",
        ],
      };
  }
}

export const AudioWizard: React.FC<Props> = ({
  snapshot,
  devices,
  diagnostics,
  driverStatus,
  driverBusy,
  selectedInput,
  selectedOutput,
  preferredDjApp,
  onSelectDjApp,
  onSelectDevices,
  onSetRemoteMonitorGain,
  onSetProfile,
  onRunDiagnostics,
  onDriverAction,
  onRefreshDriverStatus,
  onGoToSync,
}) => {
  const [step, setStep] = useState<number>(0);
  const platform = driverStatus?.platform ?? "macos";
  const routingGuide = getAudioRoutingGuide(preferredDjApp, platform);

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 16 }}>
      <div className="card">
        <h2>Guided Audio Setup Wizard</h2>
        <div className="wizard-steps">
          {STEPS.map((label, idx) => (
            <button
              key={label}
              type="button"
              className={`wizard-pill ${step === idx ? "active" : ""}`}
              onClick={() => setStep(idx)}
            >
              {label}
            </button>
          ))}
        </div>

        {step === 0 && (
          <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
            <div>
              <span className="field-label">Which DJ software are you using? (Quick routing tip)</span>
              <div className="wizard-steps" style={{ marginBottom: 10 }}>
                {DJ_APP_PILLS.map((app) => (
                  <button
                    key={app.id}
                    type="button"
                    className={`wizard-pill ${preferredDjApp === app.id ? "active" : ""}`}
                    onClick={() => onSelectDjApp(app.id)}
                  >
                    {app.label}
                  </button>
                ))}
              </div>
              <div className="app-guide-card">
                <h3>{routingGuide.title}</h3>
                <ul>
                  {routingGuide.bullets.map((b, i) => (
                    <li key={i}>{b}</li>
                  ))}
                </ul>
              </div>
            </div>

            <div>
              <label className="field-label" htmlFor="dj-input-select">
                DJ Software Output / Capture Device
              </label>
              <select
                id="dj-input-select"
                className="select"
                value={selectedInput}
                onChange={(e) => onSelectDevices(e.target.value, selectedOutput)}
              >
                {devices.inputs.length === 0 && (
                  <option value="default">System Default Audio Input (48 kHz Stereo)</option>
                )}
                {devices.inputs.map((d) => (
                  <option key={d.id} value={d.id}>
                    [{d.host_api}] {d.name} ({d.channels}ch @ {d.sample_rate} Hz)
                  </option>
                ))}
              </select>
            </div>
          </div>
        )}

        {step === 1 && (
          <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
            <p style={{ color: "var(--text-secondary)" }}>
              Select the headphones or booth speakers where you want to hear your remote B2B
              partner. Changing incoming monitor volume never alters the broadcast Master Mix.
            </p>
            <div>
              <label className="field-label" htmlFor="monitor-output-select">
                Local Monitoring Output Device
              </label>
              <select
                id="monitor-output-select"
                className="select"
                value={selectedOutput}
                onChange={(e) => onSelectDevices(selectedInput, e.target.value)}
              >
                {devices.outputs.length === 0 && (
                  <option value="default">System Default Monitoring Output (48 kHz Stereo)</option>
                )}
                {devices.outputs.map((d) => (
                  <option key={d.id} value={d.id}>
                    [{d.host_api}] {d.name} ({d.channels}ch @ {d.sample_rate} Hz)
                  </option>
                ))}
              </select>
            </div>
            <div>
              <label className="field-label" htmlFor="remote-mon-gain">
                Incoming Remote DJ Volume:{" "}
                <span className="mono">{snapshot.remote_monitor_gain_db.toFixed(1)} dB</span>
              </label>
              <input
                id="remote-mon-gain"
                className="fader"
                type="range"
                min={-60}
                max={6}
                step={0.5}
                value={Math.max(-60, snapshot.remote_monitor_gain_db)}
                onChange={(e) => onSetRemoteMonitorGain(parseFloat(e.target.value))}
              />
            </div>
          </div>
        )}

        {step === 2 && (
          <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
            <p style={{ color: "var(--text-secondary)" }}>
              Play a track in your DJ software (Algoriddim djay Pro, Rekordbox, Serato, Traktor,
              VirtualDJ, or Mixxx) and confirm both Left and Right bars respond cleanly without
              hitting red clip LEDs.
            </p>
            <StereoMeterBar meter={snapshot.dj1_meter} />
            <div className="mono" style={{ fontSize: 12, color: "var(--text-muted)" }}>
              Status: {snapshot.dj1_meter.silent ? "No audio signal detected yet" : "Active stereo signal detected"}
            </div>
          </div>
        )}

        {step === 3 && (
          <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
            <p style={{ color: "var(--text-secondary)" }}>
              Choose your Opus 48 kHz stereo quality profile. B2B Connect always prioritizes
              uninterrupted music over excessive bitrate and never applies voice echo cancellation.
            </p>
            <div className="grid-3">
              {[
                {
                  id: "performance",
                  title: "Performance",
                  desc: "48 kHz Stereo Opus ~160 kbps • Balanced latency",
                },
                {
                  id: "high_quality",
                  title: "High Quality",
                  desc: "48 kHz Stereo Opus ~288 kbps • Maximum fidelity",
                },
                {
                  id: "unstable_connection",
                  title: "Unstable Connection",
                  desc: "Adaptive 64–128 kbps • Wider jitter buffer & strong FEC",
                },
              ].map((p) => (
                <button
                  key={p.id}
                  type="button"
                  className={`btn ${snapshot.quality_profile === p.id ? "primary" : ""}`}
                  style={{ textAlign: "left", padding: 14 }}
                  onClick={() => onSetProfile(p.id)}
                >
                  <div style={{ fontWeight: 700, marginBottom: 4 }}>{p.title}</div>
                  <div style={{ fontSize: 11.5, opacity: 0.85 }}>{p.desc}</div>
                </button>
              ))}
            </div>
          </div>
        )}

        {step === 4 && (
          <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
            <p style={{ color: "var(--text-secondary)" }}>
              Verify that the dedicated <strong>B2B Master</strong> virtual audio device is
              registered with your operating system.
            </p>
            <div
              className={
                snapshot.b2b_master_installed
                  ? "pill ok"
                  : driverStatus?.platform === "linux"
                    ? "pill"
                    : "warn-banner"
              }
            >
              {snapshot.b2b_master_installed
                ? "B2B Master virtual audio device is installed and visible to the OS."
                : driverStatus?.platform === "linux"
                  ? "Linux shared-memory / PipeWire monitor mode active (no kernel driver required)."
                  : "B2B Master virtual audio device is not currently detected in OS audio devices."}
            </div>
            {driverStatus && (
              <p style={{ fontSize: 12.5, color: "var(--text-secondary)", margin: 0 }}>
                {driverStatus.message}
              </p>
            )}
            <div style={{ display: "flex", flexWrap: "wrap", gap: 10 }}>
              {driverStatus?.platform !== "linux" && (
                <button
                  type="button"
                  className="btn primary"
                  disabled={driverBusy || !driverStatus?.can_install}
                  onClick={() =>
                    onDriverAction(snapshot.b2b_master_installed ? "repair" : "install")
                  }
                >
                  {driverBusy
                    ? "Running Driver Setup..."
                    : snapshot.b2b_master_installed
                      ? "Repair B2B Master Driver"
                      : "Install B2B Master Driver"}
                </button>
              )}
              {driverStatus?.can_uninstall && (
                <button
                  type="button"
                  className="btn"
                  disabled={driverBusy}
                  onClick={() => onDriverAction("uninstall")}
                >
                  Uninstall Driver
                </button>
              )}
              <button
                type="button"
                className="btn"
                disabled={driverBusy}
                onClick={onRefreshDriverStatus}
              >
                Refresh Status
              </button>
            </div>
          </div>
        )}

        {step === 5 && (
          <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
            <p style={{ color: "var(--text-secondary)" }}>
              Connect your combined B2B Master mix to OBS Studio (no OBS plugin required):
            </p>
            <ol style={{ paddingLeft: 20, color: "var(--text-primary)", display: "grid", gap: 6 }}>
              <li>Open OBS Studio and set Settings -&gt; Audio -&gt; Sample Rate to <strong>48 kHz</strong>.</li>
              <li>In Sources, click <strong>+</strong> -&gt; <strong>Audio Input Capture</strong>.</li>
              <li>Select <strong>B2B Master</strong> as the Device.</li>
              <li>Confirm OBS&apos;s audio mixer bar moves in sync with B2B Connect&apos;s Master Meter.</li>
            </ol>
            <div style={{ display: "flex", gap: 10, alignItems: "center", flexWrap: "wrap" }}>
              <div className="pill">
                Livestream Status: {snapshot.livestream_label}
              </div>
              <button type="button" className="btn primary" onClick={onGoToSync}>
                Optional: Set Up Ableton Link BPM Sync -&gt;
              </button>
            </div>
          </div>
        )}

        <div style={{ display: "flex", justifyContent: "space-between", marginTop: 18 }}>
          <button
            type="button"
            className="btn"
            disabled={step === 0}
            onClick={() => setStep((s) => Math.max(0, s - 1))}
          >
            Previous
          </button>
          <div style={{ display: "flex", gap: 10 }}>
            <button type="button" className="btn" onClick={onRunDiagnostics}>
              Run Audio Diagnostics
            </button>
            <button
              type="button"
              className="btn primary"
              disabled={step === STEPS.length - 1}
              onClick={() => setStep((s) => Math.min(STEPS.length - 1, s + 1))}
            >
              Next Step
            </button>
          </div>
        </div>
      </div>

      <div className="card">
        <h2>Detected Configuration Issues</h2>
        {diagnostics.length === 0 ? (
          <div className="pill ok">No audio configuration errors detected.</div>
        ) : (
          <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
            {diagnostics.map((d, idx) => (
              <div key={`${d.kind}-${idx}`} className="warn-banner">
                <strong>{d.summary}</strong>
                <div style={{ marginTop: 4, color: "var(--text-primary)" }}>
                  {d.dj_remediation}
                </div>
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  );
};
