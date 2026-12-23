import { AnimatePresence, motion } from "motion/react";
import { useEffect, useMemo, useRef, useState } from "react";
import type { Dashboard, Notify, Settings, Torrent } from "../../types";
import { phaseOf, plural, postForm, postJson } from "../../lib";
import type { SpeedPoint } from "../App";
import { Icon } from "../Icon";
import { Empty, Segmented, Stepper } from "../ui";
import { ConfirmDialog, type Confirm } from "./ConfirmDialog";
import { FILTER_PHASES, type Filter } from "./filter";
import { Flux } from "./Flux";
import { Row } from "./Row";
import { SortMenu } from "./SortMenu";
import { loadSort, saveSort, sortTorrents, type SortRule } from "./sort";

const PAGE = 60;

export function TorrentView({
  dashboard,
  speed,
  settings,
  onReload,
  onToast,
  onAdd,
  onGoSettings,
  onSettingsChange,
}: {
  dashboard: Dashboard;
  speed: SpeedPoint[];
  settings: Settings | null;
  onReload: () => void;
  onToast: Notify;
  onAdd: () => void;
  onGoSettings: () => void;
  onSettingsChange: (s: Settings) => void;
}) {
  const [filter, setFilter] = useState<Filter>(() => (localStorage.getItem("ad-filter") as Filter) || "all");
  const [sort, setSort] = useState<SortRule[]>(loadSort);
  const [search, setSearch] = useState("");
  const [expanded, setExpanded] = useState<string | null>(null);
  const [limit, setLimit] = useState(PAGE);
  const [confirm, setConfirm] = useState<Confirm>(null);
  const [busy, setBusy] = useState<Set<string>>(new Set());
  const [limitBusy, setLimitBusy] = useState(false);
  const searchRef = useRef<HTMLInputElement>(null);
  const o = dashboard.overview;

  useEffect(() => localStorage.setItem("ad-filter", filter), [filter]);
  useEffect(() => saveSort(sort), [sort]);
  useEffect(() => setLimit(PAGE), [filter, search, sort]);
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
    const filtered = dashboard.torrents
      .filter((t) => !phases || phases.includes(phaseOf(t)))
      .filter((t) => !q || `${t.name} ${t.hash} ${t.category || ""} ${t.tags || ""} ${t.error || ""}`.toLowerCase().includes(q));
    return sortTorrents(filtered, sort);
  }, [dashboard.torrents, filter, search, sort]);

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

  async function changeLimit(v: number) {
    if (!settings || limitBusy || v === settings.max_concurrent_downloads) return;
    setLimitBusy(true);
    try {
      const next = await postJson<Settings>("/api/ui/settings", { max_concurrent_downloads: v });
      onSettingsChange(next);
      onToast("Réglages enregistrés");
      await onReload();
    } catch (e: any) {
      onToast(e.message || "Enregistrement impossible", "error");
    } finally {
      setLimitBusy(false);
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
        <div className="page-head-tools">
          {settings && (
            <div className="limit-control" title="Nombre maximal de téléchargements simultanés">
              <span>Torrents simultanés</span>
              <Stepper
                id="home-max-concurrent"
                label="Torrents simultanés"
                min={1}
                max={20}
                value={settings.max_concurrent_downloads}
                onChange={changeLimit}
                disabled={limitBusy}
              />
            </div>
          )}
          <button className="btn btn-primary" onClick={onAdd} title="Ajouter (N)">
            <Icon name="plus" />
            <span>Ajouter</span>
          </button>
        </div>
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
            <SortMenu rules={sort} onChange={setSort} />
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
