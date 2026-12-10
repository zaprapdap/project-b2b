// SPDX-License-Identifier: GPL-3.0-or-later
import React, { useState } from "react";
import type {
  DeviceInventoryDto,
  DiagnosticDto,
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
  onSelectDevices: (inputId: string, outputId: string) => void;
  onSetRemoteMonitorGain: (gainDb: number) => void;
  onSetProfile: (profile: string) => void;
  onRunDiagnostics: () => void;
  onDriverAction: (action: "install" | "repair" | "uninstall") => void;
  onRefreshDriverStatus: () => void;
}

const STEPS = [
  "1. DJ Audio Input",
  "2. Local Monitoring",
  "3. Incoming Signal",
  "4. Outgoing Stream",
  "5. B2B Master Device",
  "6. OBS Studio Check",
];

export const AudioWizard: React.FC<Props> = ({
  snapshot,
  devices,
  diagnostics,
  driverStatus,
  driverBusy,
  selectedInput,
  selectedOutput,
  onSelectDevices,
  onSetRemoteMonitorGain,
  onSetProfile,
  onRunDiagnostics,
  onDriverAction,
  onRefreshDriverStatus,
}) => {
  const [step, setStep] = useState<number>(0);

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
            <p style={{ color: "var(--text-secondary)" }}>
              Select the audio source carrying your DJ software&apos;s Master Output (hardware
              interface input, WASAPI loopback, Core Audio tap, or DJ controller master bus).
            </p>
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
              Play a track in your DJ software (Rekordbox, Serato, Traktor, VirtualDJ, or Mixxx)
              and confirm both Left and Right bars respond cleanly without hitting red clip LEDs.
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
          <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
            <p style={{ color: "var(--text-secondary)" }}>
              Connect your combined B2B Master mix to OBS Studio (no OBS plugin required):
            </p>
            <ol style={{ paddingLeft: 20, color: "var(--text-primary)", display: "grid", gap: 6 }}>
              <li>Open OBS Studio and set Settings -&gt; Audio -&gt; Sample Rate to <strong>48 kHz</strong>.</li>
              <li>In Sources, click <strong>+</strong> -&gt; <strong>Audio Input Capture</strong>.</li>
              <li>Select <strong>B2B Master</strong> as the Device.</li>
              <li>Confirm OBS&apos;s audio mixer bar moves in sync with B2B Connect&apos;s Master Meter.</li>
            </ol>
            <div className="pill" style={{ alignSelf: "flex-start" }}>
              Livestream Status: {snapshot.livestream_label}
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
