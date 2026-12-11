// SPDX-License-Identifier: GPL-3.0-or-later
import React, { useEffect, useRef } from "react";
import type {
  DeviceDto,
  EngineSnapshotDto,
  NoiseGatePreset,
  TalkbackConfigPatch,
  TalkbackMode,
} from "../types/engine";

interface Props {
  snapshot: EngineSnapshotDto;
  inputDevices: DeviceDto[];
  selectedDjInputId: string;
  onSelectMicDevice: (micId: string) => void;
  onSetTalkbackConfig: (patch: TalkbackConfigPatch) => void;
  onPanicMute: () => void;
}

function dbToPct(db: number): number {
  if (!Number.isFinite(db) || db <= -60) return 0;
  return Math.max(0, Math.min(100, ((db + 60) / 60) * 100));
}

export const BoothTalkbackCard: React.FC<Props> = ({
  snapshot,
  inputDevices,
  selectedDjInputId,
  onSelectMicDevice,
  onSetTalkbackConfig,
  onPanicMute,
}) => {
  const pointerHeldRef = useRef<boolean>(false);
  const onSetTalkbackRef = useRef(onSetTalkbackConfig);
  onSetTalkbackRef.current = onSetTalkbackConfig;

  // Release pointer PTT cleanly if the card unmounts (e.g. tab switch while holding pad)
  useEffect(() => {
    return () => {
      if (pointerHeldRef.current) {
        pointerHeldRef.current = false;
        onSetTalkbackRef.current({ pttActive: false });
      }
    };
  }, []);

  const mode = (snapshot.talkback_mode || "muted") as TalkbackMode;
  const gatePreset = (snapshot.talkback_gate_preset || "booth") as NoiseGatePreset;
  const hasMicSelected =
    snapshot.mic_device_id !== "" && snapshot.mic_device_id.toLowerCase() !== "none";
  const micOffline =
    hasMicSelected && !snapshot.mic_same_as_dj_input && !snapshot.mic_stream_open;
  const micUsable = hasMicSelected && !snapshot.mic_same_as_dj_input && snapshot.mic_stream_open;
  const isArmedOnAir = micUsable && mode !== "muted" && snapshot.talkback_on_air;
  const isLiveOnAir =
    isArmedOnAir &&
    (mode === "open_mic" ? snapshot.talkback_local_speaking : snapshot.talkback_ptt_active);

  // Filter out virtual loopback / B2B Master endpoints (including wasapi:default-loopback)
  const micCandidates = inputDevices.filter(
    (d) =>
      !d.is_b2b_master &&
      d.kind !== "SystemLoopback" &&
      !d.id.toLowerCase().includes("loopback")
  );
  const hasSelectedInList =
    !hasMicSelected || micCandidates.some((d) => d.id === snapshot.mic_device_id);

  const localMeterPct = dbToPct(snapshot.talkback_local_level_db);
  const partnerMeterPct = dbToPct(snapshot.talkback_partner_level_db);

  const handlePttDown = (e: React.PointerEvent<HTMLButtonElement>) => {
    if (!micUsable || mode !== "push_to_talk") return;
    try {
      e.currentTarget.setPointerCapture(e.pointerId);
    } catch {
      /* Synthetic or cancelled pointer events may not support capture */
    }
    pointerHeldRef.current = true;
    onSetTalkbackConfig({ pttActive: true });
  };

  const handlePttUp = () => {
    if (pointerHeldRef.current || snapshot.talkback_ptt_active) {
      pointerHeldRef.current = false;
      onSetTalkbackConfig({ pttActive: false });
    }
  };

  const statusBadge = !hasMicSelected ? (
    <span className="pill">No Mic Selected</span>
  ) : snapshot.mic_same_as_dj_input ? (
    <span className="pill rec">Mic Paused (Same as DJ Input)</span>
  ) : micOffline ? (
    <span className="pill rec">Mic Unavailable</span>
  ) : mode === "muted" ? (
    <span className="pill">Muted (Safe)</span>
  ) : snapshot.talkback_on_air ? (
    <span className={`pill on-air ${snapshot.talkback_local_speaking ? "speaking" : ""}`}>
      ● ON AIR -&gt; BROADCAST
    </span>
  ) : (
    <span className="pill intercom">
      {snapshot.talkback_local_speaking ? "● INTERCOM LIVE" : "Booth Intercom (Private)"}
    </span>
  );

  return (
    <div
      className={`card talkback-card ${
        isArmedOnAir
          ? "on-air-armed"
          : snapshot.talkback_local_speaking
            ? "intercom-speaking"
            : ""
      }`}
    >
      <div
        style={{
          display: "flex",
          justifyContent: "space-between",
          alignItems: "center",
          flexWrap: "wrap",
          gap: 8,
          marginBottom: 10,
        }}
      >
        <h2 style={{ margin: 0 }}>Booth Talkback &amp; On-Air Mic</h2>
        <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
          {statusBadge}
          {micUsable && mode !== "muted" && (
            <button type="button" className="btn danger" onClick={onPanicMute}>
              Mute Mic Now
            </button>
          )}
        </div>
      </div>

      <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
        {/* 1. Dedicated Booth Microphone Picker */}
        <div className="grid-2">
          <div>
            <label className="field-label" htmlFor="booth-mic-select">
              Booth Microphone Input (Separate from DJ Decks)
            </label>
            <select
              id="booth-mic-select"
              className="select"
              value={hasMicSelected ? snapshot.mic_device_id : "none"}
              onChange={(e) => onSelectMicDevice(e.target.value)}
            >
              <option value="none">Off (No Booth Mic)</option>
              {!hasSelectedInList && (
                <option value={snapshot.mic_device_id}>
                  Disconnected Mic ({snapshot.mic_device_name})
                </option>
              )}
              {micCandidates.map((d) => {
                const matchesDj =
                  d.id === selectedDjInputId || (selectedDjInputId === "default" && d.is_default);
                return (
                  <option key={d.id} value={d.id} disabled={matchesDj}>
                    [{d.host_api}] {d.name}
                    {matchesDj ? " (In use for DJ Music)" : ""}
                  </option>
                );
              })}
            </select>
          </div>

          <div>
            <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
              <span className="field-label">
                Your Mic Level{" "}
                {micUsable && mode === "muted" ? "(Silent Soundcheck — Muted)" : ""}
              </span>
              <span className="mono" style={{ fontSize: 11.5, color: "var(--text-secondary)" }}>
                {snapshot.talkback_local_level_db > -90
                  ? `${snapshot.talkback_local_level_db.toFixed(0)} dBFS`
                  : "—"}
              </span>
            </div>
            <div className="mono-meter-track" style={{ marginTop: 6 }}>
              <div
                className={`mono-meter-fill ${
                  mode === "muted" ? "muted" : snapshot.talkback_on_air ? "on-air" : ""
                }`}
                style={{ width: `${localMeterPct}%` }}
              />
            </div>
            <div
              style={{
                display: "flex",
                alignItems: "center",
                gap: 8,
                marginTop: 6,
                fontSize: 11.5,
                color: "var(--text-secondary)",
              }}
            >
              <span>Mic Gain</span>
              <input
                aria-label="Booth Mic Gain"
                className="fader"
                style={{ flex: 1 }}
                type="range"
                min={-12}
                max={12}
                step={0.5}
                disabled={!micUsable}
                value={snapshot.talkback_mic_gain_db}
                onChange={(e) =>
                  onSetTalkbackConfig({ micGainDb: parseFloat(e.target.value) })
                }
              />
              <span className="mono" style={{ minWidth: 46, textAlign: "right" }}>
                {snapshot.talkback_mic_gain_db >= 0 ? "+" : ""}
                {snapshot.talkback_mic_gain_db.toFixed(1)} dB
              </span>
            </div>
          </div>
        </div>

        {snapshot.mic_same_as_dj_input && (
          <div className="error-banner" style={{ fontSize: 12.5 }}>
            <strong>Same Device Blocked:</strong> Your Booth Mic matches your DJ Audio Input. Pick a
            separate USB, headset, or built-in microphone so your DJ music stays completely clean.
          </div>
        )}

        {micOffline && (
          <div className="error-banner" style={{ fontSize: 12.5 }}>
            <strong>Mic Unavailable:</strong> Could not capture audio from{" "}
            <code>{snapshot.mic_device_name}</code>. Check the USB/XLR cable, close exclusive apps,
            or allow Microphone permission in OS settings, then re-select the mic.
          </div>
        )}

        {/* 2. Destination Switch (Booth Intercom vs ON AIR -> Broadcast) */}
        <div>
          <span className="field-label">Where Should Your Voice Go?</span>
          <div className="talkback-dest-grid">
            <button
              type="button"
              className={`dest-btn ${!snapshot.talkback_on_air ? "active-intercom" : ""}`}
              disabled={!micUsable}
              onClick={() => onSetTalkbackConfig({ onAir: false })}
            >
              <strong>Booth Intercom (Private)</strong>
              <span style={{ fontSize: 11.5, opacity: 0.85 }}>
                Partner&apos;s headphones only — never sent to OBS or recorded
              </span>
            </button>
            <button
              type="button"
              className={`dest-btn ${snapshot.talkback_on_air ? "active-on-air" : ""}`}
              disabled={!micUsable}
              onClick={() => onSetTalkbackConfig({ onAir: true })}
            >
              <strong>● ON AIR -&gt; Broadcast</strong>
              <span style={{ fontSize: 11.5, opacity: 0.85 }}>
                Sent to partner + OBS livestream + Track 3 Master recording
              </span>
            </button>
          </div>
        </div>

        {/* 3. Mic Activation Mode (Muted | Push-to-Talk | Open Mic) */}
        <div>
          <span className="field-label">Mic Activation Mode (Always starts Muted for safety)</span>
          <div className="mode-pill-group">
            {(
              [
                ["muted", "Muted", "Mic closed — zero audio sent"],
                ["push_to_talk", "Push-to-Talk", "Hold pad or ` key to speak"],
                ["open_mic", "Open Mic", "Hands-free with noise gate"],
              ] as [TalkbackMode, string, string][]
            ).map(([m, title, desc]) => (
              <button
                key={m}
                type="button"
                className={`mode-pill-btn ${mode === m ? "active" : ""}`}
                disabled={!micUsable && m !== "muted"}
                onClick={() => onSetTalkbackConfig({ mode: m })}
              >
                <strong>{title}</strong>
                <span style={{ fontSize: 11, opacity: 0.82 }}>{desc}</span>
              </button>
            ))}
          </div>
        </div>

        {/* Push-to-Talk Tactile Pad */}
        {mode === "push_to_talk" && (
          <button
            type="button"
            className={`ptt-pad ${
              snapshot.talkback_ptt_active
                ? snapshot.talkback_on_air
                  ? "held-on-air"
                  : "held-intercom"
                : ""
            }`}
            disabled={!micUsable}
            onPointerDown={handlePttDown}
            onPointerUp={handlePttUp}
            onPointerCancel={handlePttUp}
            onLostPointerCapture={handlePttUp}
          >
            {snapshot.talkback_ptt_active
              ? snapshot.talkback_on_air
                ? "● TALKING ON AIR — RELEASE TO MUTE"
                : "● TALKING TO PARTNER — RELEASE TO MUTE"
              : "HOLD TO TALK  (or hold ` key)"}
          </button>
        )}

        {/* Open Mic 3-Preset Noise Gate + Closed-Back Headphones Tip */}
        {mode === "open_mic" && (
          <div className="custom-monitor-channel">
            <div
              style={{
                display: "flex",
                justifyContent: "space-between",
                alignItems: "center",
                flexWrap: "wrap",
                gap: 8,
              }}
            >
              <span className="field-label" style={{ margin: 0 }}>
                Room Noise Gate (Cuts booth speaker bleed)
              </span>
              <div style={{ display: "flex", gap: 6 }}>
                {(
                  [
                    ["quiet_room", "Quiet Room"],
                    ["booth", "Booth"],
                    ["loud_club", "Loud Club"],
                  ] as [NoiseGatePreset, string][]
                ).map(([gp, label]) => (
                  <button
                    key={gp}
                    type="button"
                    className={`wizard-pill ${gatePreset === gp ? "active" : ""}`}
                    onClick={() => onSetTalkbackConfig({ gatePreset: gp })}
                  >
                    {label}
                  </button>
                ))}
              </div>
            </div>
            <div style={{ fontSize: 11.5, color: "var(--text-secondary)" }}>
              Tip: Use closed-back headphones in Open Mic mode so your speakers don&apos;t bleed into
              the mic. Music decks are never filtered or gated.
            </div>
          </div>
        )}

        {/* 4. Broadcast Auto-Ducking + Partner On-Air Safety Gate + Partner Voice Level */}
        <div className="grid-2">
          <div className="custom-monitor-channel">
            <div
              style={{
                display: "flex",
                justifyContent: "space-between",
                alignItems: "center",
                gap: 8,
              }}
            >
              <strong>Broadcast Mix Options</strong>
              {snapshot.talkback_ducking_gr_db < -0.2 && (
                <span className="pill on-air mono" style={{ fontSize: 11 }}>
                  Ducking {snapshot.talkback_ducking_gr_db.toFixed(1)} dB
                </span>
              )}
            </div>

            <label
              style={{
                display: "flex",
                alignItems: "center",
                gap: 8,
                fontSize: 12.5,
                cursor: "pointer",
              }}
            >
              <input
                type="checkbox"
                checked={snapshot.talkback_ducking_enabled}
                onChange={(e) =>
                  onSetTalkbackConfig({ duckingEnabled: e.target.checked })
                }
              />
              <span>Auto-Duck Music (-6 dB) while speaking On-Air</span>
            </label>

            <div style={{ display: "flex", flexDirection: "column", gap: 4, marginTop: 2 }}>
              <span style={{ fontSize: 11, color: "var(--text-muted)" }}>
                Partner Mic into Your OBS / Track 3 Master:
              </span>
              <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                <button
                  type="button"
                  className={`wizard-pill ${!snapshot.talkback_allow_partner_on_air ? "active" : ""}`}
                  onClick={() => onSetTalkbackConfig({ allowPartnerOnAir: false })}
                >
                  Partner Mic: Booth Only
                </button>
                <button
                  type="button"
                  className={`wizard-pill ${snapshot.talkback_allow_partner_on_air ? "active" : ""}`}
                  onClick={() => onSetTalkbackConfig({ allowPartnerOnAir: true })}
                >
                  Allow Partner On-Air
                </button>
              </div>
            </div>

            {isLiveOnAir && (
              <div style={{ fontSize: 11.5, color: "#fca5a5" }}>
                {snapshot.is_host || !snapshot.session_active
                  ? "Your voice is live on Master Broadcast (excluded from your own headphones to prevent echo)."
                  : "Sending ON AIR to your local Master Broadcast & Host (Host must also enable 'Allow Partner On-Air' for Host's OBS feed)."}
              </div>
            )}
          </div>

          <div className="custom-monitor-channel">
            <div
              style={{
                display: "flex",
                justifyContent: "space-between",
                alignItems: "center",
                gap: 8,
              }}
            >
              <strong>Partner Voice (Your Headphones)</strong>
              {snapshot.talkback_partner_speaking ? (
                <span
                  className={`pill ${snapshot.talkback_partner_on_air ? "on-air speaking" : "intercom"}`}
                  style={{ fontSize: 11 }}
                >
                  {snapshot.talkback_partner_on_air ? "● Partner ON AIR" : "Partner Talking"}
                </span>
              ) : (
                <span style={{ fontSize: 11.5, color: "var(--text-muted)" }}>Quiet</span>
              )}
            </div>

            <div className="mono-meter-track">
              <div
                className={`mono-meter-fill ${snapshot.talkback_partner_on_air ? "on-air" : ""}`}
                style={{ width: `${partnerMeterPct}%` }}
              />
            </div>

            <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
              <input
                aria-label="Partner Voice Volume"
                className="fader"
                style={{ flex: 1 }}
                type="range"
                min={-24}
                max={12}
                step={0.5}
                value={snapshot.talkback_partner_gain_db}
                onChange={(e) =>
                  onSetTalkbackConfig({ partnerGainDb: parseFloat(e.target.value) })
                }
              />
              <span className="mono" style={{ fontSize: 11.5, minWidth: 46, textAlign: "right" }}>
                {snapshot.talkback_partner_gain_db >= 0 ? "+" : ""}
                {snapshot.talkback_partner_gain_db.toFixed(1)} dB
              </span>
              <button
                type="button"
                className={`btn ${snapshot.talkback_partner_muted ? "danger" : ""}`}
                onClick={() =>
                  onSetTalkbackConfig({ partnerMuted: !snapshot.talkback_partner_muted })
                }
              >
                {snapshot.talkback_partner_muted ? "Muted" : "Mute"}
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
};
