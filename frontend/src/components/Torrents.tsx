import { AnimatePresence, motion } from "motion/react";
import { useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import type { Category, Dashboard, Notify, Settings, Torrent } from "../types";
import {
  ago,
  api,
  byPriority,
  bytesParts,
  cloudProgress,
  copyText,
  fmtBytes,
  fmtDate,
  fmtDuration,
  fmtSpeed,
  isExtracting,
  localProgress,
  phaseLabel,
  phaseOf,
  plural,
  postForm,
  postJson,
  sizeOf,
  type Phase,
} from "../lib";
import type { SpeedPoint } from "./App";
import { Icon } from "./Icon";
import { Dialog, Empty, Segmented, Switch, Tween, Unit, softSpring } from "./ui";

type Filter = "all" | "active" | "waiting" | "problem" | "done";

const FILTER_PHASES: Record<Filter, Phase[] | null> = {
  all: null,
  active: ["local", "cloud"],
  waiting: ["waiting", "paused"],
  problem: ["problem"],
  done: ["done"],
};

const PAGE = 60;

export function TorrentView({
  dashboard,
  speed,
  settings,
  onReload,
  onToast,
  onAdd,
  onGoSettings,
}: {
  dashboard: Dashboard;
  speed: SpeedPoint[];
  settings: Settings | null;
  onReload: () => void;
  onToast: Notify;
  onAdd: () => void;
  onGoSettings: () => void;
}) {
  const [filter, setFilter] = useState<Filter>(() => (localStorage.getItem("ad-filter") as Filter) || "all");
  const [search, setSearch] = useState("");
  const [expanded, setExpanded] = useState<string | null>(null);
  const [limit, setLimit] = useState(PAGE);
  const [confirm, setConfirm] = useState<{ kind: "delete"; torrent: Torrent } | { kind: "clear"; hashes: string[] } | null>(
    null,
  );
  const [busy, setBusy] = useState<Set<string>>(new Set());
  const searchRef = useRef<HTMLInputElement>(null);
  const o = dashboard.overview;

  useEffect(() => localStorage.setItem("ad-filter", filter), [filter]);
  useEffect(() => setLimit(PAGE), [filter, search]);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const t = e.target as HTMLElement;
      if (e.key === "/" && !t.closest("input, textarea, select")) {
        e.preventDefault();
        searchRef.current?.focus();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const counts = useMemo(() => {
    const c: Record<Filter, number> = { all: 0, active: 0, waiting: 0, problem: 0, done: 0 };
    for (const t of dashboard.torrents) {
      c.all++;
      const p = phaseOf(t);
      (Object.keys(FILTER_PHASES) as Filter[]).forEach((f) => {
        if (f !== "all" && FILTER_PHASES[f]!.includes(p)) c[f]++;
      });
    }
    return c;
  }, [dashboard.torrents]);

  const list = useMemo(() => {
    const q = search.trim().toLowerCase();
    const phases = FILTER_PHASES[filter];
    return dashboard.torrents
      .filter((t) => !phases || phases.includes(phaseOf(t)))
      .filter((t) => !q || `${t.name} ${t.hash} ${t.category || ""} ${t.tags || ""} ${t.error || ""}`.toLowerCase().includes(q))
      .sort(byPriority);
  }, [dashboard.torrents, filter, search]);

  async function act(a: "pause" | "resume" | "retry", t: Torrent) {
    setBusy((b) => new Set(b).add(t.hash));
    try {
      if (a === "retry") await postJson(`/api/ui/torrents/${encodeURIComponent(t.hash)}/retry`, {});
      else await postForm(`/api/v2/torrents/${a}`, { hashes: t.hash });
      onToast(a === "retry" ? "Nouvelle tentative lancée" : a === "pause" ? "Mis en pause" : "Repris");
      await onReload();
    } catch (e: any) {
      onToast(e.message || "Action impossible", "error");
    } finally {
      setBusy((b) => {
        const n = new Set(b);
        n.delete(t.hash);
        return n;
      });
    }
  }

  async function retryAll() {
    const targets = dashboard.torrents.filter((t) => phaseOf(t) === "problem");
    const results = await Promise.allSettled(
      targets.map((t) => postJson(`/api/ui/torrents/${encodeURIComponent(t.hash)}/retry`, {})),
    );
    const ok = results.filter((r) => r.status === "fulfilled").length;
    onToast(ok ? `${plural(ok, "nouvelle tentative lancée", "nouvelles tentatives lancées")}` : "Aucune relance possible", ok ? "success" : "error");
    onReload();
  }

  const doneHashes = dashboard.torrents.filter((t) => t.state === "completed").map((t) => t.hash);

  return (
    <>
      <header className="page-head">
        <div>
          <h1>Téléchargements</h1>
        </div>
        <button className="btn btn-primary" onClick={onAdd} title="Ajouter (N)">
          <Icon name="plus" />
          <span>Ajouter</span>
        </button>
      </header>

      {!o.ad_configured && (
        <motion.button className="setup-banner" onClick={onGoSettings} initial={{ opacity: 0, y: -6 }} animate={{ opacity: 1, y: 0 }}>
          <Icon name="key" />
          <span>
            <strong>Liez votre compte AllDebrid pour commencer.</strong> Sans compte lié, les torrents ajoutés restent en attente.
          </span>
          <Icon name="chevron" />
        </motion.button>
      )}
      {o.ad_configured && o.ad_user_error && (
        <button className="setup-banner setup-banner-error" onClick={onGoSettings}>
          <Icon name="alert" />
          <span>
            <strong>AllDebrid refuse la connexion :</strong> {o.ad_user_error}. Vérifiez votre jeton dans les réglages.
          </span>
          <Icon name="chevron" />
        </button>
      )}

      <Flux dashboard={dashboard} speed={speed} onFilter={setFilter} />

      <section className="list-panel" aria-label="Liste des téléchargements">
        <div className="list-toolbar">
          <Segmented<Filter>
            label="Filtrer les téléchargements"
            value={filter}
            onChange={setFilter}
            options={[
              { value: "all", label: "Tous", count: counts.all },
              { value: "active", label: "En cours", count: counts.active, tone: "local" },
              { value: "waiting", label: "En file", count: counts.waiting },
              ...(counts.problem || filter === "problem"
                ? [{ value: "problem" as Filter, label: "À vérifier", count: counts.problem, tone: "problem" }]
                : []),
              { value: "done", label: "Terminés", count: counts.done, tone: "done" },
            ]}
          />
          <div className="list-tools">
            {filter === "problem" && counts.problem > 1 && (
              <button className="btn btn-ghost btn-sm" onClick={retryAll}>
                <Icon name="retry" />
                Tout relancer
              </button>
            )}
            {filter === "done" && doneHashes.length > 0 && (
              <button className="btn btn-ghost btn-sm" onClick={() => setConfirm({ kind: "clear", hashes: doneHashes })}>
                <Icon name="broom" />
                Retirer de la liste
              </button>
            )}
            <label className="search">
              <Icon name="search" />
              <input
                ref={searchRef}
                type="search"
                placeholder="Rechercher"
                aria-label="Rechercher un téléchargement"
                value={search}
                onChange={(e) => setSearch(e.target.value)}
                onKeyDown={(e) => e.key === "Escape" && (setSearch(""), e.currentTarget.blur())}
              />
              {!search && <kbd>/</kbd>}
            </label>
          </div>
        </div>

        <div className="rows">
          <AnimatePresence initial={false} mode="popLayout">
            {list.slice(0, limit).map((t) => (
              <Row
                key={t.hash}
                torrent={t}
                expanded={expanded === t.hash}
                busy={busy.has(t.hash)}
                autoRetry={settings?.auto_retry_unavailable ? settings.auto_retry_interval_secs : 0}
                onToggle={() => setExpanded((e) => (e === t.hash ? null : t.hash))}
                onAction={(a) => (a === "delete" ? setConfirm({ kind: "delete", torrent: t }) : act(a, t))}
                onToast={onToast}
              />
            ))}
          </AnimatePresence>
          {list.length > limit && (
            <button className="btn btn-ghost btn-block show-more" onClick={() => setLimit((l) => l + PAGE)}>
              Afficher {Math.min(PAGE, list.length - limit)} de plus · {list.length - limit} restants
            </button>
          )}
          {!list.length &&
            (dashboard.torrents.length === 0 ? (
              <Empty
                icon="magnet"
                title="Aucun téléchargement pour l’instant"
                action={
                  <button className="btn btn-primary" onClick={onAdd}>
                    <Icon name="plus" />
                    Ajouter un torrent
                  </button>
                }
              >
                Collez un lien magnet n’importe où sur la page, déposez un fichier .torrent, ou laissez Sonarr et Radarr
                envoyer leurs téléchargements.
              </Empty>
            ) : search ? (
              <Empty icon="search" title={`Aucun résultat pour « ${search} »`}>
                La recherche porte sur le nom, la catégorie, les tags et le hash.
              </Empty>
            ) : (
              <Empty icon={filter === "problem" ? "check" : "clock"} title={emptyTitle[filter]} />
            ))}
        </div>
      </section>

      <ConfirmDialog
        confirm={confirm}
        onClose={() => setConfirm(null)}
        onDone={() => {
          setConfirm(null);
          onReload();
        }}
        onToast={onToast}
      />
    </>
  );
}

const emptyTitle: Record<Filter, string> = {
  all: "Rien à afficher",
  active: "Aucun téléchargement en cours",
  waiting: "La file d’attente est vide",
  problem: "Aucun problème à signaler",
  done: "Aucun téléchargement terminé dans la liste",
};

/* -------------------------------------------------------------------------- */
/* Flux — the live overview                                                    */
/* -------------------------------------------------------------------------- */

function Flux({ dashboard, speed, onFilter }: { dashboard: Dashboard; speed: SpeedPoint[]; onFilter: (f: Filter) => void }) {
  const o = dashboard.overview;
  const pending = dashboard.torrents.filter((t) => ["local", "cloud", "waiting"].includes(phaseOf(t)));
  const remaining = pending.reduce((s, t) => s + Math.max(0, sizeOf(t) - (t.downloaded || 0)), 0);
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
              File terminée dans <strong>{fmtDuration(eta)}</strong> · {fmtBytes(remaining)} restants
            </>
          ) : remaining > 0 ? (
            <>{fmtBytes(remaining)} en attente</>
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

/* -------------------------------------------------------------------------- */
/* Row                                                                         */
/* -------------------------------------------------------------------------- */

const phaseIcon: Record<Phase, string> = {
  cloud: "cloud",
  local: "download",
  waiting: "clock",
  paused: "pause",
  done: "check",
  problem: "alert",
};

function Row({
  torrent: t,
  expanded,
  busy,
  autoRetry,
  onToggle,
  onAction,
  onToast,
}: {
  torrent: Torrent;
  expanded: boolean;
  busy: boolean;
  autoRetry: number;
  onToggle: () => void;
  onAction: (a: "pause" | "resume" | "retry" | "delete") => void;
  onToast: Notify;
}) {
  const phase = phaseOf(t);
  const size = sizeOf(t);
  const cloud = cloudProgress(t);
  const local = localProgress(t);
  const extracting = isExtracting(t);

  return (
    <motion.article
      layout="position"
      className={`row phase-${phase} ${expanded ? "is-open" : ""}`}
      initial={{ opacity: 0, y: 10 }}
      animate={{ opacity: 1, y: 0 }}
      exit={{ opacity: 0, scale: 0.98, transition: { duration: 0.15 } }}
      transition={softSpring}
    >
      <div className="row-main">
        <button className="row-hit" onClick={onToggle} aria-expanded={expanded} aria-label={`Détails de ${t.name}`} />
        <span className="row-icon" title={phaseLabel[phase]}>
          <Icon name={phaseIcon[phase]} />
        </span>
        <div className="row-body">
          <div className="row-title">
            <span className="row-name">{t.name || t.hash}</span>
            {t.category && <span className="tag">{t.category}</span>}
          </div>
          <div className="row-meta">
            <RowMeta t={t} phase={phase} size={size} autoRetry={autoRetry} />
          </div>
        </div>
        <div className="row-side">
          <div className="row-figure">
            {phase === "local" ? (
              <>
                <strong>{extracting ? "…" : `${Math.floor(local * 100)}\u2009%`}</strong>
                <span>{extracting ? "Décompression" : fmtSpeed(t.dlspeed)}</span>
              </>
            ) : phase === "cloud" ? (
              <>
                <strong>{cloud > 0 ? `${Math.floor(cloud * 100)} %` : "…"}</strong>
                <span>{t.ad_speed ? fmtSpeed(t.ad_speed) : "AllDebrid"}</span>
              </>
            ) : (
              <>
                {size > 0 && <strong>{fmtBytes(size)}</strong>}
                <span>{phase === "done" ? ago(t.completion_on) : phaseLabel[phase]}</span>
              </>
            )}
          </div>
          <div className="row-actions">
            {phase === "problem" ? (
              <button className="icon-btn" onClick={() => onAction("retry")} disabled={busy} aria-label="Réessayer" title="Réessayer">
                <Icon name="retry" />
              </button>
            ) : phase === "paused" ? (
              <button className="icon-btn" onClick={() => onAction("resume")} disabled={busy} aria-label="Reprendre" title="Reprendre">
                <Icon name="play" />
              </button>
            ) : (
              phase !== "done" && (
                <button className="icon-btn" onClick={() => onAction("pause")} disabled={busy} aria-label="Mettre en pause" title="Mettre en pause">
                  <Icon name="pause" />
                </button>
              )
            )}
            <button className="icon-btn icon-btn-danger" onClick={() => onAction("delete")} aria-label="Supprimer" title="Supprimer">
              <Icon name="trash" />
            </button>
          </div>
        </div>
      </div>

      {phase !== "done" && (
        <div
          className={`track ${extracting ? "track-extracting" : ""}`}
          role="progressbar"
          aria-valuemin={0}
          aria-valuemax={100}
          {...(extracting ? {} : { "aria-valuenow": Math.round(local * 100) })}
          aria-label={extracting ? "Décompression en cours" : "Progression"}
        >
          <span className="track-cloud">
            <motion.span animate={{ scaleX: cloud }} transition={softSpring} />
          </span>
          <span className="track-local">
            <motion.span animate={{ scaleX: extracting ? 1 : local }} transition={softSpring} />
          </span>
        </div>
      )}

      <AnimatePresence initial={false}>
        {expanded && (
          <motion.div
            className="row-details"
            initial={{ height: 0, opacity: 0 }}
            animate={{ height: "auto", opacity: 1 }}
            exit={{ height: 0, opacity: 0 }}
            transition={{ duration: 0.24, ease: [0.2, 0.8, 0.2, 1] }}
          >
            <Details t={t} onToast={onToast} />
          </motion.div>
        )}
      </AnimatePresence>
    </motion.article>
  );
}

function RowMeta({ t, phase, size, autoRetry }: { t: Torrent; phase: Phase; size: number; autoRetry: number }) {
  if (phase === "problem") {
    const unavailable = t.availability === "unavailable";
    const next = t.next_retry_at ? t.next_retry_at - Date.now() / 1000 : null;
    return (
      <span className="meta-problem">
        {unavailable ? "Introuvable chez AllDebrid (aucune source)" : t.error || "Erreur inconnue"}
        {unavailable && autoRetry > 0 && (
          <span className="muted"> · nouvelle tentative {next && next > 0 ? `dans ${fmtDuration(next)}` : "bientôt"}</span>
        )}
      </span>
    );
  }
  if (phase === "local") {
    if (isExtracting(t)) {
      return (
        <>
          <span>{t.stage?.replace(/^AllDebrid : /, "") || "Décompression des archives…"}</span>
          <span>Traitement en cours</span>
        </>
      );
    }
    return (
      <>
        <span>
          {fmtBytes(t.downloaded)} sur {fmtBytes(size)}
        </span>
        {t.eta_seconds != null && t.eta_seconds > 0 && <span>reste {fmtDuration(t.eta_seconds)}</span>}
        {(t.files_total || 0) > 1 && (
          <span>
            {t.files_done}/{t.files_total} fichiers
          </span>
        )}
      </>
    );
  }
  if (phase === "cloud") {
    return (
      <>
        <span>{t.stage?.replace(/^AllDebrid : /, "") || "Préparation par AllDebrid"}</span>
        {t.total_size ? <span>{fmtBytes(t.total_size)}</span> : null}
      </>
    );
  }
  if (phase === "done") {
    const took = t.completion_on && t.added_on ? t.completion_on - t.added_on : null;
    return (
      <>
        <span>{(t.files_total || 0) > 1 ? `${t.files_total} fichiers` : "1 fichier"}</span>
        {took != null && took > 0 && <span>récupéré en {fmtDuration(took)}</span>}
      </>
    );
  }
  return (
    <>
      <span>{t.stage || phaseLabel[phase]}</span>
      {size > 0 && <span>{fmtBytes(size)}</span>}
      <span>ajouté {ago(t.added_on)}</span>
    </>
  );
}

function Details({ t, onToast }: { t: Torrent; onToast: Notify }) {
  const copy = async (label: string, text?: string) => {
    if (text && (await copyText(text))) onToast(`${label} copié`, "info");
  };
  const files = (t.files || []).filter((f) => f.selected);
  const skipped = (t.files || []).length - files.length;
  return (
    <div className="details">
      <dl className="facts">
        <div>
          <dt>Ajouté</dt>
          <dd>{fmtDate(t.added_on)}</dd>
        </div>
        <div>
          <dt>Prêt chez AllDebrid</dt>
          <dd>
            {t.ready_on ? fmtDate(t.ready_on) : "—"}
            {t.ready_on && t.added_on ? <span className="muted"> · {fmtDuration(t.ready_on - t.added_on)}</span> : null}
          </dd>
        </div>
        <div>
          <dt>Terminé</dt>
          <dd>
            {t.completion_on ? fmtDate(t.completion_on) : "—"}
            {t.completion_on && t.ready_on ? <span className="muted"> · {fmtDuration(t.completion_on - t.ready_on)}</span> : null}
          </dd>
        </div>
        <div>
          <dt>Statut AllDebrid</dt>
          <dd>{t.ad_status || "—"}</dd>
        </div>
        <div className="fact-wide">
          <dt>Dossier</dt>
          <dd className="mono copyable">
            <span>{t.content_path || t.save_path || "—"}</span>
            {(t.content_path || t.save_path) && (
              <button className="icon-btn icon-btn-sm" onClick={() => copy("Chemin", t.content_path || t.save_path)} aria-label="Copier le chemin">
                <Icon name="copy" />
              </button>
            )}
          </dd>
        </div>
        <div className="fact-wide">
          <dt>Hash</dt>
          <dd className="mono copyable">
            <span>{t.hash}</span>
            <button className="icon-btn icon-btn-sm" onClick={() => copy("Hash", t.hash)} aria-label="Copier le hash">
              <Icon name="copy" />
            </button>
          </dd>
        </div>
        {t.tags && (
          <div className="fact-wide">
            <dt>Tags</dt>
            <dd>{t.tags.split(",").map((x) => <span className="tag" key={x}>{x.trim()}</span>)}</dd>
          </div>
        )}
      </dl>
      {files.length ? (
        <ul className="files">
          {files.map((f) => {
            const p = f.status === "done" ? 1 : f.size ? Math.min(1, f.downloaded / f.size) : 0;
            return (
              <li key={f.name} className={`file file-${f.status}`}>
                <Icon name={f.status === "done" ? "check" : f.status === "error" ? "alert" : "file"} />
                <span className="file-name" title={f.name}>
                  {f.name}
                </span>
                <span className="file-size">{fmtBytes(f.size)}</span>
                <span className="file-bar">
                  <span style={{ transform: `scaleX(${p})` }} />
                </span>
              </li>
            );
          })}
          {skipped > 0 && <li className="file-skipped">{plural(skipped, "fichier ignoré", "fichiers ignorés")} par le filtre d’extensions</li>}
        </ul>
      ) : (
        <p className="hint">Les fichiers apparaîtront dès qu’AllDebrid aura préparé le torrent.</p>
      )}
    </div>
  );
}

/* -------------------------------------------------------------------------- */
/* Dialogs                                                                     */
/* -------------------------------------------------------------------------- */

function ConfirmDialog({
  confirm,
  onClose,
  onDone,
  onToast,
}: {
  confirm: { kind: "delete"; torrent: Torrent } | { kind: "clear"; hashes: string[] } | null;
  onClose: () => void;
  onDone: () => void;
  onToast: Notify;
}) {
  const [files, setFiles] = useState(false);
  const [busy, setBusy] = useState(false);
  useEffect(() => setFiles(false), [confirm]);
  async function run() {
    if (!confirm) return;
    setBusy(true);
    try {
      const hashes = confirm.kind === "delete" ? [confirm.torrent.hash] : confirm.hashes;
      await postForm("/api/v2/torrents/delete", {
        hashes: hashes.join("|"),
        deleteFiles: String(confirm.kind === "delete" && files),
      });
      onToast(
        confirm.kind === "delete"
          ? files
            ? "Supprimé avec ses fichiers"
            : "Supprimé de la liste"
          : `${plural(hashes.length, "téléchargement retiré", "téléchargements retirés")} de la liste`,
      );
      onDone();
    } catch (e: any) {
      onToast(e.message || "Suppression impossible", "error");
    } finally {
      setBusy(false);
    }
  }
  return (
    <Dialog open={!!confirm} onClose={onClose} title="Confirmer la suppression">
      {confirm?.kind === "delete" && (
        <>
          <h2 className="dialog-title">Supprimer ce téléchargement ?</h2>
          <p className="dialog-text">
            <strong className="break">{confirm.torrent.name}</strong> sera retiré de la liste et d’AllDebrid.
          </p>
          {confirm.torrent.state !== "fetching" && (
            <Switch checked={files} onChange={setFiles} label="Supprimer aussi les fichiers sur le disque" hint="Action définitive." />
          )}
        </>
      )}
      {confirm?.kind === "clear" && (
        <>
          <h2 className="dialog-title">Retirer {plural(confirm.hashes.length, "téléchargement terminé", "téléchargements terminés")} ?</h2>
          <p className="dialog-text">Les fichiers restent sur le disque et l’historique des statistiques est conservé.</p>
        </>
      )}
      <div className="dialog-actions">
        <button className="btn btn-ghost" onClick={onClose}>
          Annuler
        </button>
        <button className={`btn ${files ? "btn-danger" : "btn-primary"}`} onClick={run} disabled={busy}>
          {busy ? <span className="spinner" /> : confirm?.kind === "clear" ? "Retirer" : files ? "Supprimer avec les fichiers" : "Supprimer"}
        </button>
      </div>
    </Dialog>
  );
}

export function AddDialog({
  open,
  initialMagnet,
  initialFiles,
  categories,
  addPausedDefault,
  onClose,
  onDone,
  onToast,
}: {
  open: boolean;
  initialMagnet?: string;
  initialFiles?: File[];
  categories: Category[];
  addPausedDefault: boolean;
  onClose: () => void;
  onDone: () => void;
  onToast: Notify;
}) {
  const [links, setLinks] = useState("");
  const [files, setFiles] = useState<File[]>([]);
  const [category, setCategory] = useState("");
  const [savePath, setSavePath] = useState("");
  const [tags, setTags] = useState("");
  const [paused, setPaused] = useState(addPausedDefault);
  const [advanced, setAdvanced] = useState(false);
  const [busy, setBusy] = useState(false);
  const [over, setOver] = useState(false);
  const fileRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (!open) return;
    setLinks(initialMagnet || "");
    setFiles(initialFiles || []);
    setPaused(addPausedDefault);
    setBusy(false);
  }, [open]);

  const linkCount = links.split("\n").filter((l) => l.trim()).length;
  const total = linkCount + files.length;

  async function submit(e: FormEvent) {
    e.preventDefault();
    if (!total) return onToast("Ajoutez un lien magnet ou un fichier .torrent", "error");
    setBusy(true);
    let added = 0;
    const errors: string[] = [];
    try {
      if (linkCount) {
        try {
          const r = await postJson<{ added: number; errors: string[] }>("/api/ui/torrents/add", {
            magnet: links,
            category,
            save_path: savePath,
            tags,
            paused,
          });
          added += r.added;
          errors.push(...(r.errors || []));
        } catch (err: any) {
          errors.push(err.message);
        }
      }
      if (files.length) {
        const fd = new FormData();
        files.forEach((f) => fd.append("torrents", f, f.name));
        fd.append("category", category);
        fd.append("savepath", savePath);
        fd.append("tags", tags);
        fd.append("paused", String(paused));
        const r = await api("/api/v2/torrents/add", { method: "POST", body: fd });
        if ((await r.text()).trim().startsWith("Ok")) added += files.length;
        else errors.push("Fichier .torrent refusé");
      }
      if (added) {
        onToast(`${plural(added, "torrent envoyé", "torrents envoyés")} à AllDebrid`);
        if (errors.length) onToast(errors.join(" · "), "error");
        onDone();
      } else onToast(errors.join(" · ") || "Ajout refusé", "error");
    } catch (err: any) {
      onToast(err.message || "Ajout impossible", "error");
    } finally {
      setBusy(false);
    }
  }

  const addFiles = (list: FileList | null) => {
    const picked = Array.from(list || []).filter((f) => f.name.toLowerCase().endsWith(".torrent"));
    setFiles((cur) => [...cur, ...picked.filter((p) => !cur.some((c) => c.name === p.name))]);
  };

  return (
    <Dialog open={open} onClose={onClose} title="Ajouter des torrents" wide>
      <form onSubmit={submit} className="add">
        <h2 className="dialog-title">Ajouter des torrents</h2>
        <div className="field">
          <label htmlFor="add-links">Liens magnet ou URL .torrent</label>
          <textarea
            id="add-links"
            rows={4}
            value={links}
            onChange={(e) => setLinks(e.target.value)}
            placeholder="magnet:?xt=urn:btih:…"
            spellCheck={false}
            autoFocus
          />
          <span className="hint">Un lien par ligne.</span>
        </div>

        <div
          className={`dropzone ${over ? "is-over" : ""}`}
          onDragOver={(e) => {
            e.preventDefault();
            e.stopPropagation();
            setOver(true);
          }}
          onDragLeave={() => setOver(false)}
          onDrop={(e) => {
            e.preventDefault();
            e.stopPropagation();
            setOver(false);
            addFiles(e.dataTransfer.files);
          }}
          onClick={() => fileRef.current?.click()}
          role="button"
          tabIndex={0}
          onKeyDown={(e) => (e.key === "Enter" || e.key === " ") && fileRef.current?.click()}
        >
          <input ref={fileRef} type="file" multiple accept=".torrent,application/x-bittorrent" hidden onChange={(e) => addFiles(e.target.files)} />
          <Icon name="file" />
          <span>
            <strong>Fichiers .torrent</strong> : glissez-les ici ou cliquez pour choisir
          </span>
        </div>
        <AnimatePresence initial={false}>
          {files.map((f) => (
            <motion.div
              key={f.name}
              className="chosen-file"
              initial={{ opacity: 0, height: 0 }}
              animate={{ opacity: 1, height: "auto" }}
              exit={{ opacity: 0, height: 0 }}
            >
              <Icon name="file" />
              <span className="ellipsis">{f.name}</span>
              <button type="button" className="icon-btn icon-btn-sm" aria-label={`Retirer ${f.name}`} onClick={() => setFiles((c) => c.filter((x) => x !== f))}>
                <Icon name="close" />
              </button>
            </motion.div>
          ))}
        </AnimatePresence>

        <div className="field">
          <span className="label">Catégorie</span>
          <div className="choice-row">
            <button type="button" className={`choice ${!category ? "is-on" : ""}`} onClick={() => setCategory("")}>
              Aucune
            </button>
            {categories.map((c) => (
              <button
                type="button"
                key={c.name}
                className={`choice ${category === c.name ? "is-on" : ""}`}
                onClick={() => setCategory(c.name)}
                title={c.save_path || undefined}
              >
                {c.name}
              </button>
            ))}
            <input
              className="choice-input"
              placeholder="Autre…"
              aria-label="Autre catégorie"
              value={categories.some((c) => c.name === category) ? "" : category}
              onChange={(e) => setCategory(e.target.value)}
            />
          </div>
        </div>

        <button type="button" className="disclosure" aria-expanded={advanced} onClick={() => setAdvanced((a) => !a)}>
          <Icon name="chevron" /> Options
        </button>
        <AnimatePresence initial={false}>
          {advanced && (
            <motion.div
              className="advanced"
              initial={{ height: 0, opacity: 0 }}
              animate={{ height: "auto", opacity: 1 }}
              exit={{ height: 0, opacity: 0 }}
              transition={{ duration: 0.2 }}
            >
              <div className="form-grid">
                <div className="field">
                  <label htmlFor="add-path">Dossier</label>
                  <input id="add-path" value={savePath} onChange={(e) => setSavePath(e.target.value)} placeholder="Dossier de la catégorie" />
                </div>
                <div className="field">
                  <label htmlFor="add-tags">Tags</label>
                  <input id="add-tags" value={tags} onChange={(e) => setTags(e.target.value)} placeholder="séparés par des virgules" />
                </div>
              </div>
              <Switch checked={paused} onChange={setPaused} label="Ajouter en pause" />
            </motion.div>
          )}
        </AnimatePresence>

        <div className="dialog-actions">
          <button type="button" className="btn btn-ghost" onClick={onClose}>
            Annuler
          </button>
          <button className="btn btn-primary" disabled={busy || !total}>
            {busy ? <span className="spinner" /> : total > 1 ? `Envoyer ${total} torrents` : "Envoyer à AllDebrid"}
          </button>
        </div>
      </form>
    </Dialog>
  );
}

