// SPDX-License-Identifier: GPL-3.0-or-later
import React, { useEffect, useState } from "react";
import type {
  DeviceInventoryDto,
  DiagnosticDto,
  DjAppPresetId,
  DriverInstallerStatusDto,
  EngineSnapshotDto,
  MonitorConfigPatch,
} from "../types/engine";
import { BoothMonitorCard } from "./BoothMonitorCard";
import { StereoMeterBar } from "./StereoMeterBar";

interface Props {
  snapshot: EngineSnapshotDto;
  devices: DeviceInventoryDto;
  diagnostics: DiagnosticDto[];
  driverStatus: DriverInstallerStatusDto | null;
  selectedInput: string;
  selectedOutput: string;
  selectedBroadcastOutput: string;
  monitorOutputLabel: string;
  preferredDjApp: DjAppPresetId;
  initialStep?: number;
  stepRequestNonce?: number;
  onSelectDjApp: (appId: DjAppPresetId) => void;
  onSelectDevices: (inputId: string, outputId: string) => void;
  onSelectMicDevice: (micId: string) => void;
  onSelectBroadcastOutput: (outputId: string) => void;
  onAutoDetectVirtualCable: () => void;
  onOpenVirtualCableWebsite: () => void;
  onTriggerTestTone: () => void;
  onSetMonitorConfig: (patch: MonitorConfigPatch) => void;
  onSetProfile: (profile: string) => void;
  onRunDiagnostics: () => void;
  onGoToSync: () => void;
}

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
          "Select the controller loopback or shared Master capture below.",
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
  selectedInput,
  selectedOutput,
  selectedBroadcastOutput,
  monitorOutputLabel,
  preferredDjApp,
  initialStep = 0,
  stepRequestNonce = 0,
  onSelectDjApp,
  onSelectDevices,
  onSelectMicDevice,
  onSelectBroadcastOutput,
  onAutoDetectVirtualCable,
  onOpenVirtualCableWebsite,
  onTriggerTestTone,
  onSetMonitorConfig,
  onSetProfile,
  onRunDiagnostics,
  onGoToSync,
}) => {
  const [step, setStep] = useState<number>(initialStep);

  useEffect(() => {
    if (stepRequestNonce > 0) {
      setStep(initialStep);
    }
  }, [initialStep, stepRequestNonce]);

  const platform = driverStatus?.platform ?? "";
  const isMac = platform === "macos";
  const cableBrand = isMac ? "BlackHole 2ch" : "VB-Cable";
  const cableInputName = isMac ? "BlackHole 2ch" : "CABLE Input";
  const cableObsSourceName = isMac ? "BlackHole 2ch" : "CABLE Output";

  const hasDefaultInput = devices.inputs.some((d) => d.id === "default");
  const hasSelectedInput =
    selectedInput === "default" || devices.inputs.some((d) => d.id === selectedInput);
  const hasDefaultOutput = devices.outputs.some((d) => d.id === "default");
  const hasSelectedOutput =
    selectedOutput === "default" || devices.outputs.some((d) => d.id === selectedOutput);
  const hasSelectedBroadcast =
    selectedBroadcastOutput === "none" ||
    selectedBroadcastOutput === "auto" ||
    devices.outputs.some((d) => d.id === selectedBroadcastOutput);

  const micCandidates = devices.inputs.filter(
    (d) =>
      !d.is_b2b_master &&
      d.kind !== "SystemLoopback" &&
      !d.id.toLowerCase().includes("loopback")
  );
  const hasMicSelected =
    snapshot.mic_device_id !== "" && snapshot.mic_device_id.toLowerCase() !== "none";
  const hasSelectedMicInList =
    !hasMicSelected || micCandidates.some((d) => d.id === snapshot.mic_device_id);

  const steps = [
    "1. DJ Audio Input",
    "2. Local Monitoring",
    "3. Incoming Signal",
    "4. Outgoing Stream",
    "5. OBS & Stream Output",
    "6. OBS Studio Check",
  ];
  const routingGuide = getAudioRoutingGuide(preferredDjApp, platform);

  const isVirtualCableName = (name: string) => {
    const lower = name.toLowerCase();
    return (
      lower.includes("vb-audio") ||
      lower.includes("cable input") ||
      lower.includes("voicemeeter") ||
      lower.includes("blackhole")
    );
  };

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 16 }}>
      <div className="card">
        <h2>Guided Audio Setup Wizard</h2>
        <div className="wizard-steps">
          {steps.map((label, idx) => (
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

        {/* STEP 1: DJ Audio Input (+ Optional Booth Talkback Mic) */}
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

            {isMac && (
              <div className="pill" style={{ whiteSpace: "normal", lineHeight: 1.45 }}>
                Tip for Mac DJs: macOS labels all audio inputs (including USB DJ controllers and
                mixers) as &ldquo;Microphone&rdquo; in permission pop-ups. Click{" "}
                <strong>Allow</strong> so B2B Connect can hear your decks.
              </div>
            )}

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
                {!hasDefaultInput && (
                  <option value="default">System Default Audio Input (48 kHz Stereo)</option>
                )}
                {!hasSelectedInput && (
                  <option value={selectedInput}>Disconnected Device ({selectedInput})</option>
                )}
                {devices.inputs.map((d) => (
                  <option key={d.id} value={d.id}>
                    [{d.host_api}] {d.name} ({d.channels}ch @ {d.sample_rate} Hz)
                  </option>
                ))}
              </select>
            </div>

            <div>
              <label className="field-label" htmlFor="wizard-mic-select">
                Optional: Booth Talkback Microphone (Talk to your partner or MC On-Air)
              </label>
              <select
                id="wizard-mic-select"
                className="select"
                value={hasMicSelected ? snapshot.mic_device_id : "none"}
                onChange={(e) => onSelectMicDevice(e.target.value)}
              >
                <option value="none">Off (No Booth Mic)</option>
                {!hasSelectedMicInList && (
                  <option value={snapshot.mic_device_id}>
                    Disconnected Mic ({snapshot.mic_device_name})
                  </option>
                )}
                {micCandidates.map((d) => {
                  const matchesDj =
                    d.id === selectedInput || (selectedInput === "default" && d.is_default);
                  return (
                    <option key={d.id} value={d.id} disabled={matchesDj}>
                      [{d.host_api}] {d.name}
                      {matchesDj ? " (In use for DJ Music)" : ""}
                    </option>
                  );
                })}
              </select>
            </div>
          </div>
        )}

        {/* STEP 2: Local Booth Monitoring (Device + 3-Mode Source Selector) */}
        {step === 1 && (
          <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
            <p style={{ color: "var(--text-secondary)" }}>
              Pick the headphones or booth speakers where you listen locally, then choose whether to
              hear <strong>Partner Only</strong>, the full <strong>Master Mix</strong> (works solo!),
              or a <strong>Custom Mix</strong>.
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
                {!hasDefaultOutput && (
                  <option value="default">System Default Monitoring Output (48 kHz Stereo)</option>
                )}
                {!hasSelectedOutput && (
                  <option value={selectedOutput}>Disconnected Device ({selectedOutput})</option>
                )}
                {devices.outputs.map((d) => (
                  <option key={d.id} value={d.id}>
                    [{d.host_api}] {d.name} ({d.channels}ch @ {d.sample_rate} Hz)
                  </option>
                ))}
              </select>
            </div>

            <BoothMonitorCard
              snapshot={snapshot}
              monitorOutputLabel={monitorOutputLabel}
              onSetMonitorConfig={onSetMonitorConfig}
              compact
            />
          </div>
        )}

        {/* STEP 3: Verify Incoming Signal */}
        {step === 2 && (
          <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
            <p style={{ color: "var(--text-secondary)" }}>
              Play a track in your DJ software (Algoriddim djay Pro, Rekordbox, Serato, Traktor,
              VirtualDJ, or Mixxx) and confirm both Left and Right bars respond cleanly without
              hitting red clip LEDs. Tip: switch Step 2 to <strong>Master Mix</strong> if you want
              to hear your own booth right through B2B Connect!
            </p>
            <StereoMeterBar meter={snapshot.dj1_meter} />
            <div className="mono" style={{ fontSize: 12, color: "var(--text-muted)" }}>
              Status:{" "}
              {snapshot.dj1_meter.silent
                ? "No audio signal detected yet"
                : "Active stereo signal detected"}
            </div>
          </div>
        )}

        {/* STEP 4: Outgoing Stream Quality */}
        {step === 3 && (
          <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
            <p style={{ color: "var(--text-secondary)" }}>
              Choose your Opus 48 kHz stereo quality profile. B2B Connect always prioritizes
              uninterrupted music over excessive bitrate and never applies voice echo cancellation
              to your DJ tracks.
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

        {/* STEP 5: Unified OBS & Stream Output (VB-Cable on Windows, BlackHole 2ch on macOS) */}
        {step === 4 && (
          <div style={{ display: "flex", flexDirection: "column", gap: 14 }}>
            <p style={{ color: "var(--text-secondary)" }}>
              Send your combined 48 kHz stereo Master Mix straight to OBS Studio, Streamlabs,
              Audacity, or Reaper.
            </p>

            {snapshot.virtual_cable_detected_name ? (
              <div className="pill ok" style={{ alignSelf: "flex-start" }}>
                Virtual Cable Ready: {snapshot.virtual_cable_detected_name}
              </div>
            ) : (
              <div className="grid-2">
                <div className="broadcast-option-card">
                  <h3>Option 1: Free {cableBrand} (Best for OBS)</h3>
                  <p>
                    Install free <strong>{cableBrand}</strong> as a dedicated stereo patch cable
                    straight into OBS Studio, Audacity, or Reaper.
                  </p>
                  <div style={{ display: "flex", gap: 8, flexWrap: "wrap", marginTop: 10 }}>
                    <button
                      type="button"
                      className="btn primary"
                      onClick={onOpenVirtualCableWebsite}
                    >
                      Get Free {cableBrand} -&gt;
                    </button>
                    <button
                      type="button"
                      className="btn"
                      onClick={onAutoDetectVirtualCable}
                    >
                      Refresh &amp; Auto-Detect
                    </button>
                  </div>
                </div>

                <div className="broadcast-option-card">
                  <h3>Option 2: OBS Application Audio Capture</h3>
                  <p>
                    No extra install needed: leave OBS Output <strong>Off</strong> below and capture{" "}
                    <strong>B2B Connect</strong> directly inside OBS Studio using{" "}
                    <strong>{isMac ? "macOS Application Audio Capture" : "Application Audio Capture"}</strong>{" "}
                    (or route to any spare playback device).
                  </p>
                </div>
              </div>
            )}

            <div>
              <label className="field-label" htmlFor="broadcast-output-select">
                OBS &amp; Stream Output Device (Independent of Local Headphones)
              </label>
              <select
                id="broadcast-output-select"
                className="select"
                value={selectedBroadcastOutput}
                onChange={(e) => onSelectBroadcastOutput(e.target.value)}
              >
                <option value="none">
                  Off (Use OBS Application Audio Capture / 3-Track Recording Only)
                </option>
                {!hasSelectedBroadcast && (
                  <option value={selectedBroadcastOutput}>
                    Disconnected Device ({selectedBroadcastOutput})
                  </option>
                )}
                {devices.outputs.map((d) => (
                  <option key={d.id} value={d.id}>
                    [{d.host_api}] {d.name}
                    {isVirtualCableName(d.name) ? " (Recommended)" : ""} ({d.channels}ch @{" "}
                    {d.sample_rate} Hz)
                  </option>
                ))}
              </select>
            </div>

            {snapshot.broadcast_feedback_blocked && (
              <div className="error-banner" style={{ fontSize: 12.5 }}>
                <strong>Broadcast Feedback Loop Blocked:</strong> Your DJ capture input is capturing
                loopback from this same output device. Choose <code>{cableInputName}</code> or a
                different playback device.
              </div>
            )}

            {!snapshot.broadcast_feedback_blocked && snapshot.broadcast_same_as_monitor && (
              <div className="warn-banner" style={{ fontSize: 12.5 }}>
                Heads-up: Your OBS &amp; Stream Output and Local Booth Monitor are set to the same
                device. To avoid double volume in your headphones—and keep monitor changes out of
                OBS—pick <code>{cableInputName}</code> or a separate spare output.
              </div>
            )}

            <div>
              <span className="field-label">
                Live Master Broadcast Bus Meter (DJ 1 + DJ 2 + On-Air Mic)
              </span>
              <StereoMeterBar meter={snapshot.master_meter} />
            </div>

            <div style={{ display: "flex", gap: 10, flexWrap: "wrap", alignItems: "center" }}>
              <button
                type="button"
                className="btn primary"
                disabled={snapshot.session_active || snapshot.broadcast_test_tone_active}
                onClick={onTriggerTestTone}
              >
                {snapshot.broadcast_test_tone_active
                  ? "Playing 2s L -> R Pulse..."
                  : "Test OBS Feed (2s L/R Pulse)"}
              </button>
              <button
                type="button"
                className="btn"
                onClick={onAutoDetectVirtualCable}
              >
                Refresh &amp; Auto-Detect Cable
              </button>
            </div>
          </div>
        )}

        {/* STEP 6: Dynamic Device-Aware OBS Studio Checklist */}
        {step === 5 && (
          <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
            <p style={{ color: "var(--text-secondary)" }}>
              Connect your combined Master Mix to OBS Studio (no OBS plugin required):
            </p>

            {snapshot.broadcast_output_kind === "vb_cable" ||
            snapshot.broadcast_output_kind === "voicemeeter" ||
            snapshot.broadcast_output_kind === "blackhole" ? (
              <ol style={{ paddingLeft: 20, color: "var(--text-primary)", display: "grid", gap: 6 }}>
                <li>
                  Open OBS Studio and set Settings -&gt; Audio -&gt; Sample Rate to{" "}
                  <strong>48 kHz</strong>.
                </li>
                <li>
                  In Sources, click <strong>+</strong> -&gt; <strong>Audio Input Capture</strong>.
                </li>
                <li>
                  Select <strong>{snapshot.broadcast_obs_source_hint}</strong> as the Device.
                </li>
                <li>
                  Click <strong>Test OBS Feed</strong> below (or play a track) and confirm OBS&apos;s
                  audio mixer bounces Left then Right in sync with B2B Connect.
                </li>
              </ol>
            ) : snapshot.broadcast_output_kind === "standard_output" ? (
              <ol style={{ paddingLeft: 20, color: "var(--text-primary)", display: "grid", gap: 6 }}>
                <li>
                  Open OBS Studio and set Settings -&gt; Audio -&gt; Sample Rate to{" "}
                  <strong>48 kHz</strong>.
                </li>
                <li>
                  In Sources, click <strong>+</strong> -&gt; <strong>Audio Output Capture</strong>.
                </li>
                <li>
                  Select <strong>{snapshot.broadcast_output_name}</strong> as the Device.
                </li>
                <li>
                  Click <strong>Test OBS Feed</strong> below and confirm OBS&apos;s audio mixer bar
                  moves in sync with B2B Connect.
                </li>
              </ol>
            ) : snapshot.b2b_master_installed ? (
              <ol style={{ paddingLeft: 20, color: "var(--text-primary)", display: "grid", gap: 6 }}>
                <li>
                  Open OBS Studio and set Settings -&gt; Audio -&gt; Sample Rate to{" "}
                  <strong>48 kHz</strong>.
                </li>
                <li>
                  In Sources, click <strong>+</strong> -&gt; <strong>Audio Input Capture</strong>.
                </li>
                <li>
                  Select <strong>B2B Master</strong> as the Device.
                </li>
                <li>
                  Click <strong>Test OBS Feed</strong> below and confirm OBS&apos;s audio mixer bar
                  moves in sync with B2B Connect&apos;s Master Meter.
                </li>
              </ol>
            ) : (
              <ol style={{ paddingLeft: 20, color: "var(--text-primary)", display: "grid", gap: 6 }}>
                <li>
                  <strong>Option A (OBS Built-In — OBS 28+):</strong> In OBS Sources, click{" "}
                  <strong>+</strong> -&gt;{" "}
                  <strong>
                    {isMac ? "macOS Application Audio Capture" : "Application Audio Capture (BETA)"}
                  </strong>
                  , pick <strong>B2B Connect</strong>, and set Booth Monitor (Step 2) to{" "}
                  <strong>Master Mix</strong>.
                </li>
                <li>
                  <strong>Option B (Dedicated Virtual Cable):</strong> Go back to Step 5, install
                  free <strong>{cableBrand}</strong>, and select <strong>{cableInputName}</strong>{" "}
                  so OBS captures <strong>{cableObsSourceName}</strong> completely separately from
                  your headphones.
                </li>
                <li>
                  Confirm OBS Settings -&gt; Audio -&gt; Sample Rate is set to <strong>48 kHz</strong>.
                </li>
                <li>
                  Click <strong>Test OBS Feed</strong> below to verify clean Left/Right stereo bars.
                </li>
              </ol>
            )}

            <div style={{ display: "flex", gap: 10, alignItems: "center", flexWrap: "wrap" }}>
              <div className={snapshot.livestream_audio_active ? "pill ok" : "pill"}>
                Livestream Status: {snapshot.livestream_label}
              </div>
              <button
                type="button"
                className="btn"
                disabled={snapshot.session_active || snapshot.broadcast_test_tone_active}
                onClick={onTriggerTestTone}
              >
                {snapshot.broadcast_test_tone_active
                  ? "Playing L -> R Pulse..."
                  : "Test OBS Feed (2s L/R)"}
              </button>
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
              disabled={step === steps.length - 1}
              onClick={() => setStep((s) => Math.min(steps.length - 1, s + 1))}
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
