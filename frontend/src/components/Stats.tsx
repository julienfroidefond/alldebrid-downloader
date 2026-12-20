import { motion } from "motion/react";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import type { HistoryEntry, Statistics, StatsPoint } from "../types";
import { bytesParts, fmtBytes, fmtDate, fmtDuration, fmtNumber, fmtSpeed, json, plural } from "../lib";
import { Icon } from "./Icon";
import { Empty, Segmented, Unit, softSpring } from "./ui";

const RANGES = [
  { value: 86_400, label: "24 h" },
  { value: 604_800, label: "7 jours" },
  { value: 2_592_000, label: "30 jours" },
  { value: 31_536_000, label: "1 an" },
];

const median = (xs: number[]) => {
  if (!xs.length) return null;
  const s = [...xs].sort((a, b) => a - b);
  const m = Math.floor(s.length / 2);
  return s.length % 2 ? s[m] : (s[m - 1] + s[m]) / 2;
};

export function StatsView({ onError }: { onError: (e: unknown) => void }) {
  const [range, setRange] = useState<number>(() => Number(localStorage.getItem("ad-stats-range")) || 604_800);
  const [data, setData] = useState<Statistics | null>(null);
  const [previous, setPrevious] = useState<HistoryEntry[] | null>(null);
  const [loading, setLoading] = useState(true);

  useEffect(() => {
    localStorage.setItem("ad-stats-range", String(range));
    let cancelled = false;
    setLoading(true);
    Promise.all([
      json<Statistics>(`/api/ui/statistics?range=${range}`),
      json<Statistics>(`/api/ui/statistics?range=${Math.min(range * 2, 31_536_000)}`).catch(() => null),
    ])
      .then(([cur, wide]) => {
        if (cancelled) return;
        setData(cur);
        const cutoff = Date.now() / 1000 - range;
        setPrevious(wide && range * 2 <= 31_536_000 ? wide.history.filter((h) => h.completed_on < cutoff) : null);
      })
      .catch(onError)
      .finally(() => !cancelled && setLoading(false));
    return () => {
      cancelled = true;
    };
  }, [range]);

  const derived = useMemo(() => {
    if (!data) return null;
    const h = data.history;
    const bytes = h.reduce((s, x) => s + x.size, 0);
    const activeSamples = data.samples.filter((s) => s.speed > 0);
    const avgSpeed = activeSamples.length ? activeSamples.reduce((s, x) => s + x.speed, 0) / activeSamples.length : 0;
    const peak = data.samples.reduce((m, s) => Math.max(m, s.speed_max || s.speed), 0);
    const endToEnd = median(h.filter((x) => x.added_on > 0).map((x) => x.completed_on - x.added_on).filter((x) => x >= 0));
    const cloud = median(h.filter((x) => x.ready_on && x.added_on).map((x) => x.ready_on! - x.added_on).filter((x) => x >= 0));
    const local = median(h.filter((x) => x.ready_on).map((x) => x.completed_on - x.ready_on!).filter((x) => x >= 0));
    const prevBytes = previous?.reduce((s, x) => s + x.size, 0);
    return { bytes, avgSpeed, peak, endToEnd, cloud, local, prevBytes, prevCount: previous?.length };
  }, [data, previous]);

  return (
    <>
      <header className="page-head">
        <h1>Statistiques</h1>
        <Segmented label="Période" value={range} onChange={setRange} options={RANGES} size="sm" />
      </header>

      {!data || !derived ? (
        <div className="skeleton-page" />
      ) : (
        <motion.div className={`stats ${loading ? "is-loading" : ""}`} initial={{ opacity: 0 }} animate={{ opacity: 1 }}>
          <div className="kpis">
            <Kpi
              label="Volume récupéré"
              value={<Unit parts={bytesParts(derived.bytes)} />}
              delta={derived.prevBytes !== undefined ? [derived.bytes, derived.prevBytes] : undefined}
              hint={data.totals.count ? `${fmtBytes(data.totals.bytes)} depuis le début` : undefined}
            />
            <Kpi
              label="Téléchargements terminés"
              value={fmtNumber(data.history.length)}
              delta={derived.prevCount !== undefined ? [data.history.length, derived.prevCount] : undefined}
              hint={data.totals.count ? `${fmtNumber(data.totals.count)} au total` : undefined}
            />
            <Kpi
              label="Délai médian"
              value={fmtDuration(derived.endToEnd)}
              hint="de l’ajout au fichier sur disque"
            />
            <Kpi
              label="Débit moyen"
              value={<Unit parts={[bytesParts(derived.avgSpeed)[0], `${bytesParts(derived.avgSpeed)[1]}/s`]} />}
              hint={derived.peak ? `pointe à ${fmtSpeed(derived.peak)}` : "pendant les téléchargements"}
            />
          </div>

          <div className="stats-grid">
            <Card title="Volume récupéré" className="span-2">
              <VolumeBars history={data.history} range={range} />
            </Card>

            <Card title="Où passe le temps" subtitle="Durées médianes par étape">
              <PhaseSplit cloud={derived.cloud} local={derived.local} />
            </Card>

            <Card title="Débit" className="span-2" subtitle={range > 2_592_000 ? "Les 30 derniers jours (rétention de l’échantillonnage)" : undefined}>
              <TimeChart
                samples={data.samples}
                series={[{ key: "speed", label: "Débit moyen", color: "var(--local)", format: fmtSpeed }]}
                yFormat={(v) => fmtSpeed(v)}
              />
            </Card>

            <Card title="Par catégorie" subtitle="Volume récupéré">
              <Categories history={data.history} />
            </Card>

            <Card title="File d’attente" className="span-2" subtitle="Nombre de téléchargements par étape">
              <TimeChart
                stacked
                samples={data.samples}
                series={[
                  { key: "downloading", label: "Vers le disque", color: "var(--local)" },
                  { key: "fetching", label: "Chez AllDebrid", color: "var(--cloud)" },
                  { key: "queued", label: "En file", color: "var(--waiting)" },
                  { key: "paused", label: "En pause", color: "var(--paused)" },
                  { key: "errors", label: "À vérifier", color: "var(--problem)" },
                ]}
                yFormat={(v) => fmtNumber(v)}
              />
            </Card>

            <Card title="Rythme" subtitle="Téléchargements terminés par jour et par heure">
              <Heatmap history={data.history} />
            </Card>

            <Card title="Derniers terminés" className="span-3">
              <Recent history={data.history} />
            </Card>
          </div>
        </motion.div>
      )}
    </>
  );
}

function Card({ title, subtitle, children, className = "" }: { title: string; subtitle?: string; children: ReactNode; className?: string }) {
  return (
    <section className={`card ${className}`}>
      <header className="card-head">
        <h2>{title}</h2>
        {subtitle && <p>{subtitle}</p>}
      </header>
      {children}
    </section>
  );
}

function Kpi({
  label,
  value,
  suffix,
  hint,
  delta,
}: {
  label: string;
  value: ReactNode;
  suffix?: string;
  hint?: string;
  delta?: [number, number];
}) {
  let d: ReactNode = null;
  if (delta && delta[1] > 0) {
    const pct = Math.round(((delta[0] - delta[1]) / delta[1]) * 100);
    d = (
      <span className={`delta ${pct >= 0 ? "up" : "down"}`} title="Par rapport à la période précédente">
        {pct >= 0 ? "+" : "−"}
        {Math.abs(pct)}&thinsp;%
      </span>
    );
  }
  return (
    <div className="kpi">
      <span className="kpi-label">{label}</span>
      <span className="kpi-value">
        {value}
        {suffix && <span className="unit">{suffix}</span>}
        {d}
      </span>
      {hint && <span className="kpi-hint">{hint}</span>}
    </div>
  );
}

/* -------------------------------------------------------------------------- */

function VolumeBars({ history, range }: { history: HistoryEntry[]; range: number }) {
  const [hover, setHover] = useState<number | null>(null);
  const buckets = useMemo(() => {
    const now = new Date();
    const out: { start: number; label: string; long: string; bytes: number; count: number }[] = [];
    if (range <= 86_400) {
      for (let i = 23; i >= 0; i--) {
        const d = new Date(now);
        d.setMinutes(0, 0, 0);
        d.setHours(d.getHours() - i);
        out.push({
          start: d.getTime() / 1000,
          label: i % 6 === 0 ? `${d.getHours()} h` : "",
          long: `${d.getHours()} h – ${d.getHours() + 1} h`,
          bytes: 0,
          count: 0,
        });
      }
    } else if (range <= 2_592_000) {
      const days = Math.round(range / 86_400);
      for (let i = days - 1; i >= 0; i--) {
        const d = new Date(now);
        d.setHours(0, 0, 0, 0);
        d.setDate(d.getDate() - i);
        const every = days > 10 ? 5 : 1;
        out.push({
          start: d.getTime() / 1000,
          label: i % every === 0 ? d.toLocaleDateString("fr-FR", days > 10 ? { day: "numeric", month: "short" } : { weekday: "short" }) : "",
          long: d.toLocaleDateString("fr-FR", { weekday: "long", day: "numeric", month: "long" }),
          bytes: 0,
          count: 0,
        });
      }
    } else {
      for (let i = 11; i >= 0; i--) {
        const d = new Date(now.getFullYear(), now.getMonth() - i, 1);
        out.push({
          start: d.getTime() / 1000,
          label: d.toLocaleDateString("fr-FR", { month: "short" }),
          long: d.toLocaleDateString("fr-FR", { month: "long", year: "numeric" }),
          bytes: 0,
          count: 0,
        });
      }
    }
    for (const h of history) {
      for (let i = out.length - 1; i >= 0; i--) {
        if (h.completed_on >= out[i].start) {
          out[i].bytes += h.size;
          out[i].count++;
          break;
        }
      }
    }
    return out;
  }, [history, range]);

  if (!history.length)
    return (
      <Empty icon="chart" title="Pas encore d’historique">
        Chaque téléchargement terminé viendra alimenter ce graphique.
      </Empty>
    );

  const max = Math.max(1, ...buckets.map((b) => b.bytes));
  const shown = hover != null ? buckets[hover] : null;
  return (
    <div className="bars-wrap">
      <div className="bars-readout">
        {shown ? (
          <>
            <strong>{fmtBytes(shown.bytes)}</strong> · {plural(shown.count, "téléchargement")} · <span className="muted">{shown.long}</span>
          </>
        ) : (
          <span className="muted">Survolez une barre pour le détail</span>
        )}
      </div>
      <div className="bars" onMouseLeave={() => setHover(null)} style={{ gridTemplateColumns: `repeat(${buckets.length}, 1fr)` }}>
        {buckets.map((b, i) => (
          <div
            key={b.start}
            className={`bar ${hover === i ? "is-hover" : ""}`}
            onMouseEnter={() => setHover(i)}
            onFocus={() => setHover(i)}
            tabIndex={0}
            aria-label={`${b.long} : ${fmtBytes(b.bytes)}, ${b.count} téléchargements`}
          >
            <motion.span
              className="bar-fill"
              initial={{ scaleY: 0 }}
              animate={{ scaleY: b.bytes ? Math.max(0.02, b.bytes / max) : 0 }}
              transition={{ ...softSpring, delay: Math.min(0.4, i * 0.012) }}
            />
            <span className="bar-label">{b.label}</span>
          </div>
        ))}
      </div>
    </div>
  );
}

function PhaseSplit({ cloud, local }: { cloud: number | null; local: number | null }) {
  if (cloud == null && local == null)
    return (
      <Empty icon="clock" title="Pas encore de mesure">
        Les durées sont mesurées sur les prochains téléchargements terminés.
      </Empty>
    );
  const c = cloud || 0;
  const l = local || 0;
  const total = Math.max(1, c + l);
  return (
    <div className="phase-split">
      <div className="phase-total">
        <strong>{fmtDuration(c + l)}</strong>
        <span className="muted">au total, en médiane</span>
      </div>
      <div className="phase-bar">
        <motion.span className="phase-cloud" initial={{ flexGrow: 0 }} animate={{ flexGrow: c / total }} transition={softSpring} />
        <motion.span className="phase-local" initial={{ flexGrow: 0 }} animate={{ flexGrow: l / total }} transition={softSpring} />
      </div>
      <dl className="phase-legend">
        <div className="phase-cloud">
          <dt>
            <Icon name="cloud" /> Préparation AllDebrid
          </dt>
          <dd>{fmtDuration(cloud)}</dd>
        </div>
        <div className="phase-local">
          <dt>
            <Icon name="download" /> Transfert vers le disque
          </dt>
          <dd>{fmtDuration(local)}</dd>
        </div>
      </dl>
      <p className="hint">
        {c > l * 2
          ? "AllDebrid est l’étape la plus lente : les torrents peu partagés y attendent des sources."
          : l > c * 2
            ? "Le transfert local domine : augmentez les fichiers en parallèle si votre connexion le permet."
            : "Les deux étapes sont équilibrées."}
      </p>
    </div>
  );
}

function Categories({ history }: { history: HistoryEntry[] }) {
  const rows = useMemo(() => {
    const m = new Map<string, { bytes: number; count: number }>();
    for (const h of history) {
      const k = h.category || "Sans catégorie";
      const cur = m.get(k) || { bytes: 0, count: 0 };
      cur.bytes += h.size;
      cur.count++;
      m.set(k, cur);
    }
    return [...m.entries()].sort((a, b) => b[1].bytes - a[1].bytes).slice(0, 6);
  }, [history]);
  if (!rows.length) return <Empty icon="folder" title="Aucune catégorie pour l’instant" />;
  const max = Math.max(1, ...rows.map((r) => r[1].bytes));
  return (
    <ul className="cats">
      {rows.map(([name, v], i) => (
        <li key={name}>
          <div className="cat-line">
            <span className="cat-name">{name}</span>
            <span className="cat-value">
              {fmtBytes(v.bytes)} <span className="muted">· {v.count}</span>
            </span>
          </div>
          <span className="cat-bar">
            <motion.span initial={{ scaleX: 0 }} animate={{ scaleX: v.bytes / max }} transition={{ ...softSpring, delay: i * 0.05 }} />
          </span>
        </li>
      ))}
    </ul>
  );
}

const DAYS = ["lun.", "mar.", "mer.", "jeu.", "ven.", "sam.", "dim."];

function Heatmap({ history }: { history: HistoryEntry[] }) {
  const grid = useMemo(() => {
    const g = Array.from({ length: 7 }, () => Array(24).fill(0) as number[]);
    for (const h of history) {
      const d = new Date(h.completed_on * 1000);
      g[(d.getDay() + 6) % 7][d.getHours()]++;
    }
    return g;
  }, [history]);
  if (!history.length) return <Empty icon="clock" title="Pas encore d’activité" />;
  const max = Math.max(1, ...grid.flat());
  return (
    <div className="heatmap" role="img" aria-label="Répartition des téléchargements terminés par jour de la semaine et par heure">
      {grid.map((row, d) => (
        <div className="heat-row" key={d}>
          <span className="heat-day">{DAYS[d]}</span>
          {row.map((n, h) => (
            <span
              key={h}
              className="heat-cell"
              title={`${DAYS[d]} ${h} h : ${n}`}
              style={{ opacity: n ? 0.25 + 0.75 * (n / max) : undefined }}
              data-on={n > 0 || undefined}
            />
          ))}
        </div>
      ))}
      <div className="heat-row heat-axis">
        <span className="heat-day" />
        {Array.from({ length: 24 }, (_, h) => (
          <span key={h} className="heat-hour">
            {h % 6 === 0 ? `${h}h` : ""}
          </span>
        ))}
      </div>
    </div>
  );
}

function Recent({ history }: { history: HistoryEntry[] }) {
  if (!history.length) return <Empty icon="check" title="Aucun téléchargement terminé sur la période" />;
  return (
    <ul className="recent">
      {history.slice(0, 8).map((h) => (
        <li key={`${h.hash}-${h.completed_on}`}>
          <span className="recent-icon">
            <Icon name="check" />
          </span>
          <span className="recent-name" title={h.name}>
            {h.name}
          </span>
          {h.category && <span className="tag">{h.category}</span>}
          <span className="recent-size">{fmtBytes(h.size)}</span>
          <span className="recent-took">{h.added_on ? fmtDuration(h.completed_on - h.added_on) : "—"}</span>
          <span className="recent-date">{fmtDate(h.completed_on)}</span>
        </li>
      ))}
    </ul>
  );
}

/* -------------------------------------------------------------------------- */
/* Time chart with crosshair                                                   */
/* -------------------------------------------------------------------------- */

type SeriesKey = keyof StatsPoint | "downloading";
type Series = { key: SeriesKey; label: string; color: string; format?: (v: number) => string };

const valueOf = (s: StatsPoint, key: SeriesKey) =>
  key === "downloading" ? Math.max(0, s.active - s.fetching - s.queued) : Number(s[key as keyof StatsPoint]) || 0;

function TimeChart({
  samples,
  series,
  stacked,
  yFormat,
}: {
  samples: StatsPoint[];
  series: Series[];
  stacked?: boolean;
  yFormat: (v: number) => string;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const [hover, setHover] = useState<number | null>(null);
  const W = 800;
  const H = 200;
  const PAD_T = 10;
  const PAD_B = 4;

  const model = useMemo(() => {
    if (samples.length < 2) return null;
    const t0 = samples[0].ts;
    const t1 = samples[samples.length - 1].ts;
    const stacks = samples.map((s) => {
      let acc = 0;
      return series.map((se) => {
        const v = valueOf(s, se.key);
        const lo = stacked ? acc : 0;
        acc = stacked ? acc + v : v;
        return [lo, stacked ? acc : v] as [number, number];
      });
    });
    const max = Math.max(1, ...stacks.flat().map((x) => x[1]));
    const x = (ts: number) => ((ts - t0) / Math.max(1, t1 - t0)) * W;
    const y = (v: number) => H - PAD_B - (v / max) * (H - PAD_T - PAD_B);
    const paths = series.map((_, si) => {
      const top = samples.map((s, i) => `${x(s.ts).toFixed(1)},${y(stacks[i][si][1]).toFixed(1)}`);
      const bottom = samples
        .map((s, i) => `${x(s.ts).toFixed(1)},${y(stacks[i][si][0]).toFixed(1)}`)
        .reverse();
      return { line: `M${top.join(" L")}`, area: `M${top.join(" L")} L${bottom.join(" L")} Z` };
    });
    return { t0, t1, max, x, y, stacks, paths };
  }, [samples, series, stacked]);

  if (!model)
    return (
      <Empty icon="chart" title="Pas encore assez de mesures">
        Un point est enregistré toutes les 10 secondes.
      </Empty>
    );

  const onMove = (e: React.PointerEvent) => {
    const r = ref.current!.getBoundingClientRect();
    const ratio = Math.min(1, Math.max(0, (e.clientX - r.left) / r.width));
    const ts = model.t0 + ratio * (model.t1 - model.t0);
    let best = 0;
    for (let i = 1; i < samples.length; i++) if (Math.abs(samples[i].ts - ts) < Math.abs(samples[best].ts - ts)) best = i;
    setHover(best);
  };

  const hs = hover != null ? samples[hover] : null;
  const hx = hs ? (model.x(hs.ts) / W) * 100 : 0;
  const span = model.t1 - model.t0;
  const fmtTick = (ts: number) =>
    new Date(ts * 1000).toLocaleString("fr-FR", span > 2 * 86_400 ? { day: "numeric", month: "short" } : { hour: "2-digit", minute: "2-digit" });

  return (
    <div className="tchart">
      <div className="tchart-y">
        <span>{yFormat(model.max)}</span>
        <span>{yFormat(model.max / 2)}</span>
        <span>0</span>
      </div>
      <div className="tchart-plot" ref={ref} onPointerMove={onMove} onPointerLeave={() => setHover(null)}>
        <svg viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" aria-hidden="true">
          {[0.5, 1].map((f) => (
            <line key={f} x1="0" x2={W} y1={model.y(model.max * f)} y2={model.y(model.max * f)} className="grid" vectorEffect="non-scaling-stroke" />
          ))}
          {series.map((se, i) => (
            <g key={String(se.key)}>
              <motion.path
                d={model.paths[i].area}
                fill={se.color}
                initial={{ opacity: 0 }}
                animate={{ opacity: stacked ? 0.55 : 0.16 }}
                transition={{ duration: 0.5, delay: i * 0.05 }}
              />
              <motion.path
                d={model.paths[i].line}
                fill="none"
                stroke={se.color}
                strokeWidth={stacked ? 1.25 : 2}
                vectorEffect="non-scaling-stroke"
                initial={{ pathLength: 0 }}
                animate={{ pathLength: 1 }}
                transition={{ duration: 0.9, ease: [0.2, 0.8, 0.2, 1] }}
              />
            </g>
          ))}
        </svg>
        {hs && (
          <>
            <span className="crosshair" style={{ left: `${hx}%` }} />
            {series.map((se, i) => (
              <span
                key={String(se.key)}
                className="cross-dot"
                style={{ left: `${hx}%`, top: `${(model.y(model.stacks[hover!][i][1]) / H) * 100}%`, background: se.color }}
              />
            ))}
            <div className={`tooltip ${hx > 65 ? "is-left" : ""}`} style={{ left: `${hx}%` }}>
              <div className="tooltip-title">{fmtDate(hs.ts)}</div>
              {[...series].reverse().map((se) => (
                <div className="tooltip-row" key={String(se.key)}>
                  <span className="legend-dot" style={{ background: se.color }} />
                  {se.label}
                  <strong>{(se.format || yFormat)(valueOf(hs, se.key))}</strong>
                </div>
              ))}
              {!stacked && hs.speed_max > hs.speed && (
                <div className="tooltip-row muted">
                  pointe <strong>{fmtSpeed(hs.speed_max)}</strong>
                </div>
              )}
            </div>
          </>
        )}
      </div>
      <div className="tchart-x">
        <span>{fmtTick(model.t0)}</span>
        <span>{fmtTick(model.t0 + span / 2)}</span>
        <span>{fmtTick(model.t1)}</span>
      </div>
      {series.length > 1 && (
        <div className="tchart-legend">
          {series.map((se) => (
            <span key={String(se.key)}>
              <span className="legend-dot" style={{ background: se.color }} />
              {se.label}
            </span>
          ))}
        </div>
      )}
    </div>
  );
}
