// SPDX-License-Identifier: GPL-3.0-or-later
import React from "react";
import type { MeterDto } from "../types/engine";

interface Props {
  meter: MeterDto;
}

function dbToPercent(db: number): number {
  const clamped = Math.max(-60, Math.min(0, db));
  return ((clamped + 60) / 60) * 100;
}

function formatDb(db: number): string {
  if (db <= -90) return "-inf";
  return `${db >= 0 ? "+" : ""}${db.toFixed(1)}`;
}

export const StereoMeterBar: React.FC<Props> = ({ meter }) => {
  return (
    <div className="meter-box" aria-label="Stereo audio meter">
      <div className="meter-row">
        <span className="mono" style={{ fontSize: 11, color: "var(--text-muted)" }}>
          L
        </span>
        <div className="meter-track">
          <div
            className="meter-fill"
            style={{ width: `${dbToPercent(meter.peak_left_db)}%` }}
          />
        </div>
        <span className="mono" style={{ fontSize: 11, textAlign: "right" }}>
          {formatDb(meter.peak_left_db)}
        </span>
        <span
          className={`clip-led ${meter.clip_left ? "hot" : ""}`}
          title={meter.clip_left ? "Left channel clipped (>= 0 dBFS)" : "No clip"}
        />
      </div>

      <div className="meter-row">
        <span className="mono" style={{ fontSize: 11, color: "var(--text-muted)" }}>
          R
        </span>
        <div className="meter-track">
          <div
            className="meter-fill"
            style={{ width: `${dbToPercent(meter.peak_right_db)}%` }}
          />
        </div>
        <span className="mono" style={{ fontSize: 11, textAlign: "right" }}>
          {formatDb(meter.peak_right_db)}
        </span>
        <span
          className={`clip-led ${meter.clip_right ? "hot" : ""}`}
          title={meter.clip_right ? "Right channel clipped (>= 0 dBFS)" : "No clip"}
        />
      </div>
    </div>
  );
};
