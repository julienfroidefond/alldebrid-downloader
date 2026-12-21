import { motion } from "motion/react";
import type { Dashboard } from "../../types";
import { ago, bytesParts, fmtBytes, fmtDuration, phaseOf, sizeOf, type Phase } from "../../lib";
import type { SpeedPoint } from "../App";
import { Icon } from "../Icon";
import { Tween, Unit, softSpring } from "../ui";
import type { Filter } from "./filter";

export function Flux({ dashboard, speed, onFilter }: { dashboard: Dashboard; speed: SpeedPoint[]; onFilter: (f: Filter) => void }) {
  const o = dashboard.overview;
  const pending = dashboard.torrents.filter((t) => ["local", "cloud", "waiting"].includes(phaseOf(t)));
  // Reste à écrire sur le disque, d’après la taille sélectionnée (fichiers
  // retenus par le filtre d’extensions, `effective_size`) et non la taille totale.
  const remaining = pending.reduce((s, t) => s + Math.max(0, sizeOf(t) - (t.downloaded || 0)), 0);
  // Estimation au débit actuel : n’inclut pas la préparation chez AllDebrid.
  const eta = o.dl_speed > 0 && remaining > 0 ? remaining / o.dl_speed : null;
  const used = o.total_space ? o.total_space - o.free_space : 0;
  const tight = o.free_space > 0 && remaining > o.free_space * 0.9;
  const lastDone = dashboard.torrents
    .filter((t) => t.state === "completed" && t.completion_on)
    .sort((a, b) => (b.completion_on || 0) - (a.completion_on || 0))[0];
  const live = o.dl_speed > 0;

  const segments: { key: Filter; phase: Phase; label: string; n: number }[] = [
    { key: "active", phase: "cloud", label: "chez AllDebrid", n: o.fetching },
    { key: "active", phase: "local", label: "vers le disque", n: o.downloading },
    { key: "waiting", phase: "waiting", label: "en file", n: o.queued + o.paused },
    { key: "problem", phase: "problem", label: "à vérifier", n: o.errored + o.unavailable },
    { key: "done", phase: "done", label: "terminés", n: o.completed },
  ];
  const total = segments.reduce((s, x) => s + x.n, 0);

  return (
    <section className={`flux ${live ? "is-live" : ""}`} aria-label="Activité en direct">
      <div className="flux-speed">
        <div className="flux-label">
          {live ? (
            <>
              <span className="live-dot" /> Débit actuel
            </>
          ) : (
            "Débit actuel"
          )}
        </div>
        <div className="flux-value">
          <Tween
            value={o.dl_speed}
            format={(v) => {
              const [n, u] = bytesParts(v);
              return <Unit parts={[n, `${u}/s`]} />;
            }}
          />
        </div>
        <div className="flux-sub">
          {live && eta ? (
            <>
              <span title="Estimation au débit actuel, sur la taille des fichiers sélectionnés ; hors préparation chez AllDebrid">
                File terminée dans <strong>~{fmtDuration(eta)}</strong> au débit actuel · {fmtBytes(remaining)} sélectionnés restants
              </span>
            </>
          ) : remaining > 0 ? (
            <>{fmtBytes(remaining)} sélectionnés en attente</>
          ) : lastDone ? (
            <>
              Dernier terminé {ago(lastDone.completion_on)} : <span className="ellipsis">{lastDone.name}</span>
            </>
          ) : (
            "Prêt à télécharger"
          )}
        </div>
      </div>

      <Sparkline points={speed} live={live} />

      <div className="flux-foot">
        <div className="pipeline">
          <div className="pipeline-bar" role="img" aria-label="Répartition des téléchargements par étape">
            {total === 0 ? (
              <span className="pipeline-empty" />
            ) : (
              segments
                .filter((s) => s.n > 0)
                .map((s) => (
                  <motion.span
                    key={s.phase}
                    layout
                    className={`pipeline-seg phase-${s.phase}`}
                    style={{ flexGrow: s.n }}
                    transition={softSpring}
                  />
                ))
            )}
          </div>
          <div className="pipeline-legend">
            {segments
              .filter((s) => s.n > 0 || s.phase === "local" || s.phase === "cloud")
              .map((s) => (
                <button key={s.phase} className={`legend phase-${s.phase}`} onClick={() => onFilter(s.key)}>
                  <span className="legend-dot" />
                  <strong>{s.n}</strong> {s.label}
                </button>
              ))}
          </div>
        </div>

        <div className={`disk ${tight ? "is-tight" : ""}`}>
          <div className="disk-head">
            <span>
              <Icon name="disk" /> {fmtBytes(o.free_space)} libres
            </span>
            {o.total_space > 0 && <span className="muted">sur {fmtBytes(o.total_space)}</span>}
          </div>
          {o.total_space > 0 && (
            <div className="disk-bar" title={`${fmtBytes(used)} utilisés · ${fmtBytes(remaining)} à venir`}>
              <motion.span className="disk-used" animate={{ width: `${(used / o.total_space) * 100}%` }} transition={softSpring} />
              <motion.span
                className="disk-incoming"
                animate={{ width: `${Math.min(100 - (used / o.total_space) * 100, (remaining / o.total_space) * 100)}%` }}
                transition={softSpring}
              />
            </div>
          )}
          {tight && <div className="disk-warn">La file dépasse presque l’espace libre</div>}
        </div>
      </div>
    </section>
  );
}

function Sparkline({ points, live }: { points: SpeedPoint[]; live: boolean }) {
  const W = 600;
  const H = 120;
  const now = Math.floor(Date.now() / 1000);
  const start = now - 15 * 60;
  const max = Math.max(1, ...points.map((p) => p.v));
  const pts = points.filter((p) => p.ts >= start);
  const x = (ts: number) => ((ts - start) / (now - start)) * W;
  const y = (v: number) => H - 6 - (v / max) * (H - 16);
  let d = "";
  if (pts.length > 1) {
    d = pts.map((p, i) => `${i ? "L" : "M"}${x(p.ts).toFixed(1)},${y(p.v).toFixed(1)}`).join(" ");
  }
  const last = pts[pts.length - 1];
  return (
    <div className="spark" aria-hidden="true">
      <svg viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none">
        <defs>
          <linearGradient id="spark-fill" x1="0" x2="0" y1="0" y2="1">
            <stop offset="0" stopColor="var(--local)" stopOpacity=".32" />
            <stop offset="1" stopColor="var(--local)" stopOpacity="0" />
          </linearGradient>
        </defs>
        {d ? (
          <>
            <path d={`${d} L${x(last.ts)},${H} L${x(pts[0].ts)},${H} Z`} fill="url(#spark-fill)" />
            <path d={d} className="spark-line" vectorEffect="non-scaling-stroke" />
          </>
        ) : (
          <line x1="0" x2={W} y1={H - 6} y2={H - 6} className="spark-flat" vectorEffect="non-scaling-stroke" />
        )}
      </svg>
      {last && live && (
        <span className="spark-head" style={{ left: `${(x(last.ts) / W) * 100}%`, top: `${(y(last.v) / H) * 100}%` }} />
      )}
      <div className="spark-axis">
        <span>il y a 15 min</span>
        <span>maintenant</span>
      </div>
    </div>
  );
}
