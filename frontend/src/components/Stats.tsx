import { useEffect, useState, type ReactNode } from "react";
import type { StatsPoint } from "../types";
import { fmtBytes, fmtSpeed, json } from "../lib";
import { Icon } from "./Icon";

type ChartField = "speed" | "active" | "total" | "downloaded" | "completed" | "errors";

function Chart({ samples, field, color }: { samples: StatsPoint[]; field: ChartField; color: string }) {
  const width = 720;
  const height = 220;
  const pad = 18;
  const stride = Math.max(1, Math.ceil(samples.length / 720));
  const plotSamples = samples.length > 720
    ? samples.filter((_, index) => index % stride === 0 || index === samples.length - 1)
    : samples;
  const values = plotSamples.map((s) => Number(s[field]) || 0);
  const max = Math.max(1, values.reduce((current, value) => Math.max(current, value), 0));
  const points = values
    .map((value, i) => `${pad + (i / Math.max(1, values.length - 1)) * (width - pad * 2)},${height - pad - (value / max) * (height - pad * 2)}`)
    .join(" ");
  if (!plotSamples.length) return <div className="chart-empty">Les statistiques apparaîtront après quelques secondes.</div>;
  return (
    <svg className="stats-chart" viewBox={`0 0 ${width} ${height}`} role="img" aria-label="Historique des téléchargements">
      <defs>
        <linearGradient id={`fill-${field}`} x1="0" x2="0" y1="0" y2="1">
          <stop offset="0%" stopColor={color} stopOpacity=".28" />
          <stop offset="100%" stopColor={color} stopOpacity="0" />
        </linearGradient>
      </defs>
      <path d={`M ${pad},${height - pad} L ${points.split(" ").join(" L ")} L ${width - pad},${height - pad} Z`} fill={`url(#fill-${field})`} />
      <polyline points={points} fill="none" stroke={color} strokeWidth="3" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

function ChartCard({ title, description, icon, children }: { title: string; description: string; icon: Parameters<typeof Icon>[0]["name"]; children: ReactNode }) {
  return (
    <section className="chart-card">
      <div className="chart-head">
        <div><h3>{title}</h3><p>{description}</p></div>
        <Icon name={icon} />
      </div>
      {children}
    </section>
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
  const averageSpeed = samples.length ? samples.reduce((sum, sample) => sum + sample.speed, 0) / samples.length : 0;
  const maxActive = samples.reduce((max, sample) => Math.max(max, sample.active), 0);
  const maxTotal = samples.reduce((max, sample) => Math.max(max, sample.total), 0);

  return (
    <div className="stats-view">
      <div className="stats-toolbar">
        <div><h2>Statistiques</h2><p className="help">Historique local des téléchargements, conservé dans SQLite.</p></div>
        <select value={range} onChange={(e) => setRange(Number(e.target.value))}>
          <option value="21600">6 dernières heures</option>
          <option value="86400">24 dernières heures</option>
          <option value="604800">7 derniers jours</option>
          <option value="2592000">30 derniers jours</option>
        </select>
      </div>

      <div className="stats-summary">
        <div className="stat blue"><span className="stat-label">Total de torrents</span><strong>{latest?.total || 0}</strong><span className="stat-sub">bibliothèque au dernier échantillon</span></div>
        <div className="stat"><span className="stat-label">Vitesse actuelle</span><strong>{fmtSpeed(latest?.speed || 0)}</strong><span className="stat-sub">échantillon le plus récent</span></div>
        <div className="stat accent"><span className="stat-label">Pic de vitesse</span><strong>{fmtSpeed(peak)}</strong><span className="stat-sub">sur la période</span></div>
        <div className="stat blue"><span className="stat-label">Volume en cours</span><strong>{fmtBytes(latest?.downloaded || 0)}</strong><span className="stat-sub">instantané des torrents conservés</span></div>
        <div className="stat green"><span className="stat-label">Vitesse moyenne</span><strong>{fmtSpeed(averageSpeed)}</strong><span className="stat-sub">sur les échantillons de la période</span></div>
        <div className={`stat ${(latest?.errors || 0) > 0 ? "red" : ""}`}><span className="stat-label">Erreurs</span><strong>{latest?.errors || 0}</strong><span className="stat-sub">sur le dernier échantillon</span></div>
      </div>

      <div className="chart-grid">
        <ChartCard title="Vitesse de téléchargement" description="Évolution de la vitesse locale" icon="bolt"><Chart samples={samples} field="speed" color="#ff8a3d" /><div className="chart-scale"><span>0 o/s</span><span>{fmtSpeed(peak)}</span></div></ChartCard>
        <ChartCard title="Torrents actifs" description="File d’attente et téléchargements" icon="chart"><Chart samples={samples} field="active" color="#69aefc" /><div className="chart-scale"><span>0</span><span>{Math.max(1, maxActive)}</span></div></ChartCard>
        <ChartCard title="Volume des torrents" description="Instantané des données déjà reçues" icon="disk"><Chart samples={samples} field="downloaded" color="#9b8cff" /><div className="chart-scale"><span>0</span><span>{fmtBytes(latest?.downloaded || 0)}</span></div></ChartCard>
        <ChartCard title="Torrents terminés" description="Évolution du nombre de torrents terminés" icon="check"><Chart samples={samples} field="completed" color="#68d391" /><div className="chart-scale"><span>0</span><span>{latest?.completed || 0}</span></div></ChartCard>
        <ChartCard title="Erreurs" description="Évolution des torrents en erreur" icon="alert"><Chart samples={samples} field="errors" color="#f27777" /><div className="chart-scale"><span>0</span><span>{latest?.errors || 0}</span></div></ChartCard>
        <ChartCard title="Total de torrents" description="Volume de la bibliothèque suivie" icon="chart"><Chart samples={samples} field="total" color="#f6c85f" /><div className="chart-scale"><span>0</span><span>{maxTotal}</span></div></ChartCard>
      </div>
    </div>
  );
}
