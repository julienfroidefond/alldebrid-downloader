import { useEffect, useState } from "react";
import type { StatsPoint } from "../types";
import { fmtBytes, fmtSpeed, json } from "../lib";
import { Icon } from "./Icon";

function Chart({
  samples,
  field,
  color,
}: {
  samples: StatsPoint[];
  field: "speed" | "active";
  color: string;
}) {
  const width = 720;
  const height = 220;
  const pad = 18;
  const values = samples.map((s) => Number(s[field]) || 0);
  const max = Math.max(1, ...values);
  const points = values
    .map(
      (value, i) =>
        `${pad + (i / Math.max(1, values.length - 1)) * (width - pad * 2)},${height - pad - (value / max) * (height - pad * 2)}`,
    )
    .join(" ");
  if (!samples.length)
    return (
      <div className="chart-empty">
        Les statistiques apparaîtront après quelques secondes.
      </div>
    );
  return (
    <svg
      className="stats-chart"
      viewBox={`0 0 ${width} ${height}`}
      role="img"
      aria-label="Historique des téléchargements"
    >
      <defs>
        <linearGradient id={`fill-${field}`} x1="0" x2="0" y1="0" y2="1">
          <stop offset="0%" stopColor={color} stopOpacity=".28" />
          <stop offset="100%" stopColor={color} stopOpacity="0" />
        </linearGradient>
      </defs>
      <path
        d={`M ${pad},${height - pad} L ${points.split(" ").join(" L ")} L ${width - pad},${height - pad} Z`}
        fill={`url(#fill-${field})`}
      />
      <polyline
        points={points}
        fill="none"
        stroke={color}
        strokeWidth="3"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}
export function StatsView() {
  const [range, setRange] = useState(86_400);
  const [samples, setSamples] = useState<StatsPoint[]>([]);
  useEffect(() => {
    json<{ samples: StatsPoint[] }>(`/api/ui/statistics?range=${range}`)
      .then((data) => setSamples(data.samples || []))
      .catch(() => setSamples([]));
  }, [range]);
  const latest = samples[samples.length - 1];
  const peak = samples.reduce((max, sample) => Math.max(max, sample.speed), 0);
  const first = samples[0];
  const downloaded =
    latest && first ? Math.max(0, latest.downloaded - first.downloaded) : 0;
  return (
    <div className="stats-view">
      <div className="stats-toolbar">
        <div>
          <h2>Statistiques</h2>
          <p className="help">
            Historique local des téléchargements, conservé dans SQLite.
          </p>
        </div>
        <select
          value={range}
          onChange={(e) => setRange(Number(e.target.value))}
        >
          <option value="21600">6 dernières heures</option>
          <option value="86400">24 dernières heures</option>
          <option value="604800">7 derniers jours</option>
          <option value="2592000">30 derniers jours</option>
        </select>
      </div>
      <div className="stats-summary">
        <div className="stat">
          <span className="stat-label">Vitesse actuelle</span>
          <strong>{fmtSpeed(latest?.speed || 0)}</strong>
          <span className="stat-sub">échantillon le plus récent</span>
        </div>
        <div className="stat accent">
          <span className="stat-label">Pic de vitesse</span>
          <strong>{fmtSpeed(peak)}</strong>
          <span className="stat-sub">sur la période</span>
        </div>
        <div className="stat blue">
          <span className="stat-label">Données téléchargées</span>
          <strong>{fmtBytes(downloaded)}</strong>
          <span className="stat-sub">depuis le début de la période</span>
        </div>
        <div className="stat green">
          <span className="stat-label">Torrents actifs</span>
          <strong>{latest?.active || 0}</strong>
          <span className="stat-sub">sur {latest?.total || 0}</span>
        </div>
      </div>
      <div className="chart-grid">
        <section className="chart-card">
          <div className="chart-head">
            <div>
              <h3>Vitesse de téléchargement</h3>
              <p>Évolution de la vitesse locale</p>
            </div>
            <Icon name="bolt" />
          </div>
          <Chart samples={samples} field="speed" color="#ff8a3d" />
          <div className="chart-scale">
            <span>0 o/s</span>
            <span>{fmtSpeed(peak)}</span>
          </div>
        </section>
        <section className="chart-card">
          <div className="chart-head">
            <div>
              <h3>Torrents actifs</h3>
              <p>File d’attente et téléchargements</p>
            </div>
            <Icon name="chart" />
          </div>
          <Chart samples={samples} field="active" color="#69aefc" />
          <div className="chart-scale">
            <span>0</span>
            <span>{Math.max(1, ...samples.map((s) => s.active))}</span>
          </div>
        </section>
      </div>
    </div>
  );
}
