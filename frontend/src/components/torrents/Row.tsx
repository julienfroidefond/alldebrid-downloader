import { AnimatePresence, motion } from "motion/react";
import type { Notify, Torrent } from "../../types";
import { ago, copyText, fmtBytes, fmtDate, fmtDuration, fmtSpeed, phaseLabel, phaseOf, plural, sizeOf, type Phase } from "../../lib";
import { Icon } from "../Icon";
import { softSpring } from "../ui";

const phaseIcon: Record<Phase, string> = {
  cloud: "cloud",
  local: "download",
  waiting: "clock",
  paused: "pause",
  done: "check",
  problem: "alert",
};

export function Row({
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
  const cloud = t.cloud_progress;
  const local = t.progress || 0;
  const extracting = t.extracting;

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
            {t.reported_to_arr && (
              <span className="tag tag-arr" title="Retiré de l’API qBittorrent : Sonarr/Radarr le marquent en échec et lancent une nouvelle recherche. Réessayer le fait réapparaître.">
                Signalé en échec aux *arr
              </span>
            )}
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
    const next = t.next_retry_at != null ? t.next_retry_at - Date.now() / 1000 : null;
    // Échéance affichée seulement si le serveur l’a réellement programmée ;
    // un torrent signalé aux *arr ou au plafond de relances n’est plus relancé.
    const retry = t.reported_to_arr
      ? "signalé en échec à Sonarr/Radarr"
      : t.auto_retry_exhausted
        ? "relances automatiques épuisées"
        : next == null
          ? "relance automatique activée"
          : next > 0
            ? `nouvelle tentative dans ${fmtDuration(next)}`
            : "nouvelle tentative en cours";
    return (
      <span className="meta-problem">
        {unavailable
          ? `Introuvable chez AllDebrid${t.error ? ` : ${t.error}` : " (aucune source)"}`
          : t.error || "Erreur inconnue"}
        {unavailable && (autoRetry > 0 || t.reported_to_arr) && <span className="muted"> · {retry}</span>}
      </span>
    );
  }
  if (phase === "local") {
    if (t.extracting) {
      return (
        <>
          <span>Décompression des archives…</span>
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
        {t.error && (
          <div className="fact-wide">
            <dt>Erreur</dt>
            <dd className="meta-problem">{t.error}</dd>
          </div>
        )}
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
                <span className="file-name" title={f.error ? `${f.name} : ${f.error}` : f.name}>
                  {f.name}
                  {f.error && <span className="meta-problem"> · {f.error}</span>}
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
