import { useMemo, useState, type FormEvent, type ReactNode } from "react";
import type { Dashboard, Overview, Torrent } from "../types";
import { age, api, fmtBytes, fmtDate, fmtSpeed, formBody, json } from "../lib";
import { Badge as SharedBadge, Icon } from "./Icon";

function Badge({
  children,
  tone = "neutral",
}: {
  children: ReactNode;
  tone?: string;
}) {
  return <SharedBadge tone={tone}>{children}</SharedBadge>;
}
function TorrentBadge({ torrent }: { torrent: Torrent }) {
  if (torrent.state === "completed") return <Badge tone="green">Terminé</Badge>;
  if (torrent.state === "paused") return <Badge tone="amber">En pause</Badge>;
  if (torrent.availability === "unavailable")
    return <Badge tone="red">Indisponible</Badge>;
  if (torrent.state === "error") return <Badge tone="red">Erreur</Badge>;
  if (torrent.availability === "available")
    return <Badge tone="green">Disponible</Badge>;
  if (torrent.availability === "debrid_downloading")
    return <Badge tone="blue">Préparation AllDebrid</Badge>;
  return <Badge>En attente</Badge>;
}
function TorrentCard({
  torrent,
  compact,
  expanded,
  onAction,
}: {
  torrent: Torrent;
  compact: boolean;
  expanded: boolean;
  onAction: (action: string, torrent: Torrent) => void;
}) {
  const pct =
    torrent.state === "completed"
      ? 100
      : Math.round((torrent.progress || 0) * 100);
  const tone =
    torrent.state === "completed"
      ? "green"
      : torrent.state === "error" || torrent.availability === "unavailable"
        ? "red"
        : torrent.state === "downloading"
          ? "accent"
          : "blue";
  return (
    <article
      className={`torrent-card state-${torrent.state} ${expanded ? "expanded" : ""}`}
    >
      <div className="torrent-main">
        <div className={`tone tone-${tone}`}>
          <Icon
            name={
              tone === "green"
                ? "check"
                : tone === "red"
                  ? "alert"
                  : tone === "accent"
                    ? "download"
                    : "clock"
            }
          />
        </div>
        <div className="torrent-body">
          <div className="torrent-top">
            <div className="torrent-heading">
              <button
                className="torrent-toggle"
                onClick={() => onAction("toggle", torrent)}
                aria-label="Afficher les détails"
                aria-expanded={expanded}
              >
                <Icon name="chevron" />
              </button>
              <div className="torrent-title-block">
                <button
                  className="torrent-name"
                  onClick={() => onAction("toggle", torrent)}
                >
                  {torrent.name}
                </button>
                <div className="torrent-badges">
                  <TorrentBadge torrent={torrent} />
                  {torrent.category && (
                    <span className="badge badge-cat">
                      <Icon name="folder" />
                      {torrent.category}
                    </span>
                  )}
                </div>
              </div>
            </div>
            <div className="torrent-actions">
              {torrent.state === "error" ? (
                <button
                  className="icon-btn accent"
                  onClick={() => onAction("retry", torrent)}
                  aria-label="Réessayer"
                >
                  <Icon name="retry" />
                </button>
              ) : torrent.state === "paused" ? (
                <button
                  className="icon-btn accent"
                  onClick={() => onAction("resume", torrent)}
                  aria-label="Reprendre"
                >
                  <Icon name="play" />
                </button>
              ) : (
                torrent.state !== "completed" && (
                  <button
                    className="icon-btn"
                    onClick={() => onAction("pause", torrent)}
                    aria-label="Mettre en pause"
                  >
                    <Icon name="pause" />
                  </button>
                )
              )}
              <button
                className="icon-btn danger"
                onClick={() => onAction("delete", torrent)}
                aria-label="Supprimer"
              >
                <Icon name="trash" />
              </button>
            </div>
          </div>
          <div className="progress-row">
            <div
              className="progress"
              role="progressbar"
              aria-valuenow={pct}
              aria-valuemin={0}
              aria-valuemax={100}
            >
              <span style={{ width: `${pct}%` }} />
            </div>
            <span className="progress-pct">{pct} %</span>
          </div>
          <div className="stage">{torrent.stage || ""}</div>
          {torrent.error && (
            <div className="torrent-error">
              <Icon name="alert" />
              <span>{torrent.error}</span>
            </div>
          )}
          <div className="torrent-meta">
            <span className="meta-item">
              <Icon name="download" />
              <strong>
                {fmtBytes(torrent.downloaded)} /{" "}
                {fmtBytes(torrent.size || torrent.total_size)}
              </strong>
            </span>
            {(torrent.dlspeed || 0) > 0 && (
              <span className="meta-item">
                <Icon name="bolt" />
                <strong>{fmtSpeed(torrent.dlspeed)}</strong>
              </span>
            )}
            <span className="meta-item">
              <Icon name="clock" />
              ajouté {age(torrent.added_on)}
            </span>
          </div>
        </div>
      </div>
      {expanded && (
        <div className="torrent-details">
          <div className="detail-grid">
            <Detail label="Hash" value={torrent.hash} mono />
            <Detail label="État AllDebrid" value={torrent.ad_status || "—"} />
            <Detail
              label="Taille"
              value={fmtBytes(torrent.total_size || torrent.size)}
            />
            <Detail label="Dossier" value={torrent.save_path || "—"} mono />
            <Detail label="Catégorie" value={torrent.category || "—"} />
            <Detail label="Ajouté le" value={fmtDate(torrent.added_on)} />
          </div>
          {torrent.files?.length ? (
            <div className="files-scroll">
              <table className="files-table">
                <thead>
                  <tr>
                    <th>Fichier</th>
                    <th>Taille</th>
                    <th>État</th>
                  </tr>
                </thead>
                <tbody>
                  {torrent.files.map((file) => (
                    <tr key={file.name}>
                      <td>{file.name}</td>
                      <td>{fmtBytes(file.size)}</td>
                      <td>
                        {file.status === "done"
                          ? "Terminé"
                          : file.status === "error"
                            ? "Erreur"
                            : "En attente"}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          ) : (
            <p className="help">
              Les fichiers seront listés dès qu'AllDebrid aura préparé le
              torrent.
            </p>
          )}
        </div>
      )}
    </article>
  );
}
function Detail({
  label,
  value,
  mono,
}: {
  label: string;
  value: string;
  mono?: boolean;
}) {
  return (
    <div className="detail-item">
      <span className="detail-label">{label}</span>
      <span className={`detail-value ${mono ? "mono" : ""}`}>{value}</span>
    </div>
  );
}

const filters = [
  ["all", "Tous"],
  ["active", "En cours"],
  ["waiting", "En attente"],
  ["completed", "Terminés"],
  ["paused", "En pause"],
  ["unavailable", "Indisponibles"],
  ["error", "Erreurs"],
] as const;
function matches(t: Torrent, f: string) {
  if (f === "active")
    return t.state === "downloading" || t.state === "fetching";
  if (f === "waiting") return t.state === "queued";
  if (f === "completed") return t.state === "completed";
  if (f === "paused") return t.state === "paused";
  if (f === "unavailable") return t.availability === "unavailable";
  if (f === "error")
    return t.state === "error" && t.availability !== "unavailable";
  return true;
}

export function TorrentView({
  dashboard,
  onReload,
  onToast,
}: {
  dashboard: Dashboard;
  onReload: () => void;
  onToast: (m: string, error?: boolean) => void;
}) {
  const [filter, setFilter] = useState("all");
  const [search, setSearch] = useState("");
  const [compact, setCompact] = useState(
    () => localStorage.getItem("ad-torrent-list-density") === "compact",
  );
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const [showAdd, setShowAdd] = useState(false);
  const [deleteTarget, setDeleteTarget] = useState<Torrent | null>(null);
  const list = useMemo(
    () =>
      dashboard.torrents.filter(
        (t) =>
          matches(t, filter) &&
          `${t.name} ${t.hash} ${t.category || ""} ${t.tags || ""} ${t.error || ""}`
            .toLowerCase()
            .includes(search.toLowerCase()),
      ),
    [dashboard.torrents, filter, search],
  );
  async function action(a: string, t: Torrent) {
    if (a === "toggle")
      return setExpanded((prev) => {
        const next = new Set(prev);
        next.has(t.hash) ? next.delete(t.hash) : next.add(t.hash);
        return next;
      });
    if (a === "delete") return setDeleteTarget(t);
    try {
      if (a === "retry")
        await json(`/api/ui/torrents/${encodeURIComponent(t.hash)}/retry`, {
          method: "POST",
        });
      else
        await api(`/api/v2/torrents/${a === "pause" ? "pause" : "resume"}`, {
          method: "POST",
          headers: { "Content-Type": "application/x-www-form-urlencoded" },
          body: formBody({ hashes: t.hash }),
        });
      onToast(
        a === "retry"
          ? "Nouvelle tentative lancée"
          : a === "pause"
            ? "Torrent mis en pause"
            : "Torrent repris",
      );
      onReload();
    } catch (e: any) {
      onToast(e.message || "Action impossible", true);
    }
  }
  function toggleCompact() {
    const next = !compact;
    setCompact(next);
    localStorage.setItem(
      "ad-torrent-list-density",
      next ? "compact" : "detailed",
    );
  }
  return (
    <>
      <Stats overview={dashboard.overview} />
      <div className="panel">
        <div className="panel-head">
          <div className="toolbar">
            <div className="filter-chips" role="tablist">
              {filters.map(([id, label]) => (
                <button
                  key={id}
                  className={`chip ${filter === id ? "active" : ""}`}
                  onClick={() => setFilter(id)}
                  role="tab"
                  aria-selected={filter === id}
                >
                  {label}{" "}
                  <span className="chip-count">
                    {dashboard.torrents.filter((t) => matches(t, id)).length}
                  </span>
                </button>
              ))}
            </div>
            <label className="search-box">
              <Icon name="search" />
              <input
                type="search"
                placeholder="Rechercher un torrent…"
                value={search}
                onChange={(e) => setSearch(e.target.value)}
              />
            </label>
          </div>
          <div className="row gap-sm">
            <button
              className={`btn btn-ghost btn-icon ${compact ? "active" : ""}`}
              onClick={toggleCompact}
              aria-label={
                compact ? "Activer la vue détaillée" : "Activer la vue compacte"
              }
              aria-pressed={compact}
            >
              <Icon name="list" />
            </button>
            <button
              className="btn btn-primary"
              onClick={() => setShowAdd((v) => !v)}
            >
              <Icon name="plus" />
              <span>Ajouter</span>
            </button>
          </div>
        </div>
        {showAdd && (
          <AddTorrent
            onDone={() => {
              setShowAdd(false);
              onReload();
            }}
            onToast={onToast}
          />
        )}
        <div
          id="torrent-list"
          className={compact ? "torrent-list-compact" : ""}
        >
          {list.length ? (
            list.map((t) => (
              <TorrentCard
                key={t.hash}
                torrent={t}
                compact={compact}
                expanded={expanded.has(t.hash)}
                onAction={action}
              />
            ))
          ) : (
            <div className="empty-state">
              <div className="empty-icon">
                <Icon name="search" />
              </div>
              <div className="empty-title">Aucun résultat</div>
              <p className="empty-text">
                Aucun torrent ne correspond à ce filtre ou à cette recherche.
              </p>
            </div>
          )}
        </div>
      </div>
      {deleteTarget && (
        <DeleteModal
          torrent={deleteTarget}
          onClose={() => setDeleteTarget(null)}
          onDone={() => {
            setDeleteTarget(null);
            onReload();
          }}
          onToast={onToast}
        />
      )}
    </>
  );
}
function Stats({ overview: o }: { overview: Overview }) {
  const cards = [
    [
      "Vitesse actuelle",
      fmtSpeed(o.dl_speed),
      `${o.downloading} téléchargement${o.downloading > 1 ? "s" : ""} actif${o.downloading > 1 ? "s" : ""}`,
      "accent",
      "bolt",
    ],
    [
      "En préparation",
      String(o.fetching + o.queued),
      `${o.fetching} chez AllDebrid · ${o.queued} en attente`,
      "blue",
      "cloud",
    ],
    [
      "Terminés",
      String(o.completed),
      `sur ${o.total} torrent${o.total > 1 ? "s" : ""}`,
      "green",
      "check",
    ],
    [
      "Indisponibles",
      String(o.unavailable),
      `${o.errored} erreur${o.errored > 1 ? "s" : ""}`,
      o.unavailable ? "red" : "",
      "alert",
    ],
    [
      "Espace disque",
      fmtBytes(o.free_space),
      o.total_space
        ? `libre sur ${fmtBytes(o.total_space)}`
        : "dossier de destination",
      "",
      "disk",
    ],
  ];
  return (
    <div className="stats">
      {cards.map(([label, value, sub, cls, icon]) => (
        <div className={`stat ${cls}`} key={label}>
          <div className="stat-top">
            <span className="stat-label">{label}</span>
            <span className="stat-icon">
              <Icon name={icon} />
            </span>
          </div>
          <div className="stat-value">{value}</div>
          <div className="stat-sub">{sub}</div>
        </div>
      ))}
    </div>
  );
}
function AddTorrent({
  onDone,
  onToast,
}: {
  onDone: () => void;
  onToast: (m: string, error?: boolean) => void;
}) {
  const [magnet, setMagnet] = useState("");
  const [category, setCategory] = useState("");
  const [savePath, setSavePath] = useState("");
  const [tags, setTags] = useState("");
  const [file, setFile] = useState<File>();
  const [busy, setBusy] = useState(false);
  async function submit(e: FormEvent) {
    e.preventDefault();
    if (!magnet.trim() && !file)
      return onToast("Ajoutez un lien magnet ou un fichier .torrent", true);
    setBusy(true);
    try {
      if (file) {
        const fd = new FormData();
        fd.append("torrents", file, file.name);
        if (magnet) fd.append("urls", magnet);
        fd.append("category", category);
        fd.append("savepath", savePath);
        fd.append("tags", tags);
        const r = await api("/api/v2/torrents/add", {
          method: "POST",
          body: fd,
        });
        if (!(await r.text()).trim().startsWith("Ok"))
          throw new Error("Ajout refusé");
      } else
        await json("/api/ui/torrents/add", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ magnet, category, save_path: savePath, tags }),
        });
      onToast("Torrent envoyé à AllDebrid");
      onDone();
    } catch (e: any) {
      onToast(e.message || "Ajout impossible", true);
    } finally {
      setBusy(false);
    }
  }
  return (
    <form className="add-panel" onSubmit={submit}>
      <div className="field field-full">
        <label htmlFor="add-magnet">Lien magnet</label>
        <textarea
          id="add-magnet"
          rows={3}
          value={magnet}
          onChange={(e) => setMagnet(e.target.value)}
          placeholder="magnet:?xt=urn:btih:…"
        />
      </div>
      <div className="form-grid">
        <div className="field">
          <label>Fichier .torrent</label>
          <input
            type="file"
            accept=".torrent,application/x-bittorrent"
            onChange={(e) => setFile(e.target.files?.[0])}
          />
        </div>
        <div className="field">
          <label>Catégorie</label>
          <input
            value={category}
            onChange={(e) => setCategory(e.target.value)}
            placeholder="tv"
          />
        </div>
        <div className="field">
          <label>Dossier</label>
          <input
            value={savePath}
            onChange={(e) => setSavePath(e.target.value)}
            placeholder="Dossier par défaut"
          />
        </div>
        <div className="field">
          <label>Tags</label>
          <input value={tags} onChange={(e) => setTags(e.target.value)} />
        </div>
      </div>
      <div className="add-actions">
        <button className="btn btn-primary" disabled={busy}>
          {busy ? "Envoi…" : "Envoyer à AllDebrid"}
        </button>
        <button type="button" className="btn btn-ghost" onClick={onDone}>
          Annuler
        </button>
      </div>
    </form>
  );
}
function DeleteModal({
  torrent,
  onClose,
  onDone,
  onToast,
}: {
  torrent: Torrent;
  onClose: () => void;
  onDone: () => void;
  onToast: (m: string, error?: boolean) => void;
}) {
  const [files, setFiles] = useState(false);
  const [busy, setBusy] = useState(false);
  async function remove() {
    setBusy(true);
    try {
      await api("/api/v2/torrents/delete", {
        method: "POST",
        headers: { "Content-Type": "application/x-www-form-urlencoded" },
        body: formBody({ hashes: torrent.hash, deleteFiles: String(files) }),
      });
      onToast("Torrent supprimé");
      onDone();
    } catch (e: any) {
      onToast(e.message || "Suppression impossible", true);
    } finally {
      setBusy(false);
    }
  }
  return (
    <div className="modal" role="dialog" aria-modal="true">
      <div className="modal-card">
        <h2>Supprimer le torrent ?</h2>
        <p className="modal-text">
          <strong>{torrent.name}</strong> sera retiré d’AllDebrid.
        </p>
        <label className="check">
          <input
            type="checkbox"
            checked={files}
            onChange={(e) => setFiles(e.target.checked)}
          />{" "}
          Supprimer aussi les fichiers téléchargés
        </label>
        <div className="modal-actions">
          <button className="btn btn-ghost" onClick={onClose}>
            Annuler
          </button>
          <button className="btn btn-danger" onClick={remove} disabled={busy}>
            {busy ? "Suppression…" : "Supprimer"}
          </button>
        </div>
      </div>
    </div>
  );
}
