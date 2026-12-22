import { AnimatePresence, motion } from "motion/react";
import { useCallback, useEffect, useRef, useState } from "react";
import type { Dashboard, Notify, Settings, Statistics, View } from "../types";
import { fmtSpeed, isNetworkError, json, useInterval, useSingleFlight } from "../lib";
import { Icon } from "./Icon";
import { Login } from "./Login";
import { LogsView } from "./Logs";
import { SettingsView } from "./Settings";
import { StatsView } from "./Stats";
import { AddDialog, TorrentView } from "./torrents";
import { spring } from "./ui";

type Toast = { id: number; message: string; tone: "success" | "error" | "info" };
export type SpeedPoint = { ts: number; v: number };

const NAV: { id: View; label: string; icon: string }[] = [
  { id: "torrents", label: "Téléchargements", icon: "torrent" },
  { id: "stats", label: "Statistiques", icon: "chart" },
  { id: "settings", label: "Réglages", icon: "settings" },
  { id: "logs", label: "Journal", icon: "logs" },
];

const HISTORY_WINDOW = 15 * 60;
/** Échecs réseau consécutifs avant d’afficher le bandeau « Serveur injoignable ». */
const OFFLINE_AFTER = 2;

function viewFromHash(): View {
  const h = window.location.hash.replace("#/", "");
  return (NAV.find((n) => n.id === h)?.id as View) || "torrents";
}

export function App() {
  const [authenticated, setAuthenticated] = useState<boolean | null>(null);
  const [username, setUsername] = useState<string>("");
  const [view, setViewState] = useState<View>(viewFromHash);
  const [dashboard, setDashboard] = useState<Dashboard | null>(null);
  const [settings, setSettings] = useState<Settings | null>(null);
  const [toasts, setToasts] = useState<Toast[]>([]);
  const [speed, setSpeed] = useState<SpeedPoint[]>([]);
  const [add, setAdd] = useState<{ open: boolean; magnet?: string; files?: File[] }>({ open: false });
  const [dragging, setDragging] = useState(false);
  const [offline, setOffline] = useState(false);
  const toastId = useRef(0);
  const networkFailures = useRef(0);
  const lastPollError = useRef<string | null>(null);
  const dashboardFlight = useSingleFlight();
  const settingsFlight = useSingleFlight();

  const setView = (v: View) => {
    setViewState(v);
    window.history.replaceState(null, "", `#/${v}`);
  };

  const notify: Notify = useCallback((message, tone = "success") => {
    const id = ++toastId.current;
    setToasts((t) => [...t.slice(-2), { id, message, tone }]);
    window.setTimeout(() => setToasts((t) => t.filter((x) => x.id !== id)), tone === "error" ? 6500 : 3800);
  }, []);

  /** Le serveur a répondu : on retire le bandeau « injoignable ». */
  const markOnline = useCallback(() => {
    networkFailures.current = 0;
    setOffline(false);
  }, []);

  /**
   * Erreurs réseau : pas de toast (un par requête en échec, toutes les 1,8 s),
   * mais un bandeau unique après plusieurs échecs consécutifs.
   */
  const onError = useCallback(
    (e: any) => {
      if (e?.message === "SESSION") setAuthenticated(false);
      else if (isNetworkError(e)) {
        networkFailures.current++;
        if (networkFailures.current >= OFFLINE_AFTER) setOffline(true);
      } else notify(e?.message || "Erreur inattendue", "error");
    },
    [notify],
  );

  /**
   * Charge le tableau de bord. Une seule requête de polling en vol ; un
   * rechargement explicite (après une action) passe devant et rend périmée la
   * réponse en cours, qui est alors ignorée.
   */
  const loadDashboard = useCallback(
    async ({ poll = false } = {}) => {
      const r = await dashboardFlight(() => json<Dashboard>("/api/ui/dashboard"), { skipIfBusy: poll });
      if (r.status === "stale") return;
      if (r.status === "error") {
        const message = (r.error as Error)?.message || "";
        // En polling, une même erreur serveur n’est signalée qu’une fois.
        if (poll && !isNetworkError(r.error) && message === lastPollError.current) return;
        if (!isNetworkError(r.error)) lastPollError.current = message;
        onError(r.error);
        return;
      }
      lastPollError.current = null;
      markOnline();
      const d = r.value;
      setDashboard(d);
      const now = Math.floor(Date.now() / 1000);
      setSpeed((s) => [...s.filter((p) => p.ts > now - HISTORY_WINDOW), { ts: now, v: d.overview.dl_speed }]);
    },
    [onError, markOnline, dashboardFlight],
  );

  const loadSettings = useCallback(async () => {
    const r = await settingsFlight(() => json<Settings>("/api/ui/settings"));
    if (r.status === "ok") setSettings(r.value);
    else if (r.status === "error") onError(r.error);
  }, [onError, settingsFlight]);

  useEffect(() => {
    json<{ authenticated: boolean; username?: string }>("/api/ui/me")
      .then((me) => {
        setUsername(me.username || "");
        setAuthenticated(!!me.authenticated);
      })
      .catch(() => setAuthenticated(false));
  }, []);

  useEffect(() => {
    if (!authenticated) return;
    loadDashboard();
    loadSettings();
    // Seed the live speed curve with the last quarter-hour of server samples.
    json<Statistics>("/api/ui/statistics?range=3600")
      .then((s) => {
        const now = Math.floor(Date.now() / 1000);
        const seeded = s.samples.filter((p) => p.ts > now - HISTORY_WINDOW).map((p) => ({ ts: p.ts, v: p.speed }));
        setSpeed((cur) => [...seeded, ...cur.filter((p) => !seeded.length || p.ts > seeded[seeded.length - 1].ts)]);
      })
      .catch(() => {});
  }, [authenticated]);

  useInterval(() => loadDashboard({ poll: true }), authenticated ? 1800 : null);

  // Réglages relus à chaque ouverture de la vue : Sonarr/Radarr ont pu créer
  // des catégories entre-temps, qu’un enregistrement ne doit pas effacer.
  useEffect(() => {
    if (authenticated && view === "settings") loadSettings();
  }, [authenticated, view, loadSettings]);

  useEffect(() => {
    const onHash = () => setViewState(viewFromHash());
    window.addEventListener("hashchange", onHash);
    return () => window.removeEventListener("hashchange", onHash);
  }, []);

  // Live speed in the tab title.
  useEffect(() => {
    const o = dashboard?.overview;
    document.title =
      o && o.dl_speed > 0 ? `↓ ${fmtSpeed(o.dl_speed)} · AllDebrid Downloader` : "AllDebrid Downloader";
  }, [dashboard?.overview.dl_speed]);

  // Paste a magnet anywhere, drop a .torrent anywhere.
  useEffect(() => {
    if (!authenticated) return;
    const isField = (el: EventTarget | null) =>
      el instanceof HTMLElement && (el.closest("input, textarea, select, [contenteditable]") !== null);
    const onPaste = (e: ClipboardEvent) => {
      if (isField(e.target) || add.open) return;
      const text = e.clipboardData?.getData("text") || "";
      if (/^\s*magnet:\?/i.test(text) || /^\s*https?:\/\/\S+\.torrent\b/i.test(text)) {
        e.preventDefault();
        setView("torrents");
        setAdd({ open: true, magnet: text.trim() });
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (isField(e.target) || e.metaKey || e.ctrlKey || e.altKey || add.open) return;
      if (e.key === "n") {
        e.preventDefault();
        setAdd({ open: true });
      }
      const idx = ["1", "2", "3", "4"].indexOf(e.key);
      if (idx >= 0) setView(NAV[idx].id);
    };
    let depth = 0;
    const hasFiles = (e: DragEvent) => Array.from(e.dataTransfer?.types || []).includes("Files");
    const onEnter = (e: DragEvent) => {
      if (!hasFiles(e)) return;
      depth++;
      setDragging(true);
    };
    const onLeave = (e: DragEvent) => {
      if (!hasFiles(e)) return;
      depth = Math.max(0, depth - 1);
      if (!depth) setDragging(false);
    };
    const onOver = (e: DragEvent) => hasFiles(e) && e.preventDefault();
    const onDrop = (e: DragEvent) => {
      if (!hasFiles(e)) return;
      e.preventDefault();
      depth = 0;
      setDragging(false);
      const files = Array.from(e.dataTransfer?.files || []).filter((f) => f.name.toLowerCase().endsWith(".torrent"));
      if (!files.length) return notify("Déposez un fichier .torrent", "error");
      setView("torrents");
      setAdd({ open: true, files });
    };
    window.addEventListener("paste", onPaste);
    window.addEventListener("keydown", onKey);
    window.addEventListener("dragenter", onEnter);
    window.addEventListener("dragleave", onLeave);
    window.addEventListener("dragover", onOver);
    window.addEventListener("drop", onDrop);
    return () => {
      window.removeEventListener("paste", onPaste);
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("dragenter", onEnter);
      window.removeEventListener("dragleave", onLeave);
      window.removeEventListener("dragover", onOver);
      window.removeEventListener("drop", onDrop);
    };
  }, [authenticated, add.open, notify]);

  async function login(user: string, password: string) {
    try {
      const r = await fetch("/api/v2/auth/login", {
        method: "POST",
        headers: { "Content-Type": "application/x-www-form-urlencoded" },
        credentials: "same-origin",
        body: new URLSearchParams({ username: user, password }).toString(),
      });
      const text = (await r.text()).trim();
      if (text === "Ok.") {
        setUsername(user);
        setAuthenticated(true);
        return null;
      }
      if (r.status === 403 || r.status === 429)
        return "Trop de tentatives. Patientez quelques minutes avant de réessayer.";
      return "Identifiant ou mot de passe incorrect.";
    } catch {
      return "Le serveur ne répond pas. Vérifiez qu’il est démarré.";
    }
  }

  async function logout() {
    await fetch("/api/v2/auth/logout", { method: "POST", credentials: "same-origin" }).catch(() => {});
    setAuthenticated(false);
    setOffline(false);
    setDashboard(null);
    setSettings(null);
  }

  if (authenticated === null) return <div className="boot" aria-busy="true" />;
  if (!authenticated) return <Login onLogin={login} />;

  const o = dashboard?.overview;
  const user = o?.ad_user;
  const daysLeft = user?.premium_until
    ? Math.max(0, Math.ceil((user.premium_until - Date.now() / 1000) / 86400))
    : null;
  const adState = !o
    ? "idle"
    : !o.ad_configured
      ? "missing"
      : o.ad_user_error
        ? "error"
        : user && !user.is_premium
          ? "warn"
          : "ok";
  const problems = (o?.errored || 0) + (o?.unavailable || 0);

  return (
    <div className="app">
      <aside className="sidebar">
        <div className="brand">
          <span className="brand-mark" aria-hidden="true">
            <svg viewBox="0 0 32 32">
              <path d="M6 10a6 6 0 0 1 11.3-2.8A5 5 0 1 1 22 17H9.5A4.5 4.5 0 0 1 6 10z" className="brand-cloud" />
              <path d="M16 15v12m0 0 4-4m-4 4-4-4" className="brand-arrow" />
            </svg>
          </span>
          <span className="brand-name">AllDebrid<br />Downloader</span>
        </div>
        <nav className="nav" aria-label="Navigation principale">
          {NAV.map((n, i) => {
            const badge = n.id === "torrents" ? o?.active || 0 : 0;
            return (
              <button
                key={n.id}
                className={`nav-item ${view === n.id ? "is-active" : ""}`}
                onClick={() => setView(n.id)}
                aria-current={view === n.id ? "page" : undefined}
                title={`${n.label} (${i + 1})`}
              >
                {view === n.id && <motion.span layoutId="nav-pill" className="nav-pill" transition={spring} />}
                <Icon name={n.icon} />
                <span className="nav-label">{n.label}</span>
                {n.id === "torrents" && badge > 0 && (
                  <span className="nav-badge" aria-label={`${badge} actifs`}>
                    <span className="live-dot" />
                    {badge}
                  </span>
                )}
                {n.id === "torrents" && !badge && problems > 0 && (
                  <span className="nav-badge nav-badge-problem">{problems}</span>
                )}
              </button>
            );
          })}
        </nav>
        <div className="sidebar-foot">
          <button className={`account account-${adState}`} onClick={() => setView("settings")}>
            <span className="account-avatar">{(user?.username || "?").slice(0, 1).toUpperCase()}</span>
            <span className="account-text">
              <span className="account-name">
                {adState === "missing" ? "AllDebrid non lié" : user?.username || "AllDebrid"}
              </span>
              <span className="account-sub">
                {adState === "missing"
                  ? "Lier mon compte"
                  : adState === "error"
                    ? "Connexion en échec"
                    : user?.is_premium
                      ? daysLeft !== null
                        ? `Premium · ${daysLeft} j restants`
                        : "Premium"
                      : user
                        ? "Compte gratuit"
                        : "Connexion…"}
              </span>
            </span>
            <span className={`status-dot status-${adState}`} />
          </button>
          <button className="logout" onClick={logout} title={`Se déconnecter (${username})`}>
            <Icon name="logout" />
            <span>Se déconnecter</span>
          </button>
        </div>
      </aside>

      <main id="main" className="main" tabIndex={-1}>
        {offline && (
          <div className="setup-banner setup-banner-error" role="alert">
            <Icon name="alert" />
            <span>
              <strong>Serveur injoignable.</strong> Les données affichées ne sont plus à jour ; nouvel essai automatique.
            </span>
          </div>
        )}
        <AnimatePresence mode="wait" initial={false}>
          <motion.div
            key={view}
            className="view"
            initial={{ opacity: 0, y: 8 }}
            animate={{ opacity: 1, y: 0 }}
            exit={{ opacity: 0, y: -4, transition: { duration: 0.1 } }}
            transition={{ duration: 0.22, ease: [0.2, 0.8, 0.2, 1] }}
          >
            {view === "torrents" &&
              (dashboard ? (
                <TorrentView
                  dashboard={dashboard}
                  speed={speed}
                  settings={settings}
                  onReload={() => loadDashboard()}
                  onToast={notify}
                  onAdd={() => setAdd({ open: true })}
                  onGoSettings={() => setView("settings")}
                  onSettingsChange={setSettings}
                />
              ) : (
                <div className="skeleton-page" />
              ))}
            {view === "stats" && <StatsView onError={onError} />}
            {view === "settings" &&
              (settings ? (
                <SettingsView settings={settings} onSaved={setSettings} reload={loadSettings} onToast={notify} />
              ) : (
                <div className="skeleton-page" />
              ))}
            {view === "logs" && <LogsView onError={onError} />}
          </motion.div>
        </AnimatePresence>
      </main>

      <AddDialog
        open={add.open}
        initialMagnet={add.magnet}
        initialFiles={add.files}
        categories={settings?.categories || []}
        addPausedDefault={!!settings?.add_paused_default}
        onClose={() => setAdd({ open: false })}
        onDone={() => {
          setAdd({ open: false });
          loadDashboard();
        }}
        onToast={notify}
      />

      <AnimatePresence>
        {dragging && (
          <motion.div
            className="drop-overlay"
            initial={{ opacity: 0 }}
            animate={{ opacity: 1 }}
            exit={{ opacity: 0 }}
          >
            <motion.div
              className="drop-target"
              initial={{ scale: 0.94 }}
              animate={{ scale: 1 }}
              transition={spring}
            >
              <Icon name="download" size={28} />
              <strong>Déposez vos fichiers .torrent</strong>
              <span>Ils seront envoyés à AllDebrid</span>
            </motion.div>
          </motion.div>
        )}
      </AnimatePresence>

      <div className="toasts" role="status" aria-live="polite">
        <AnimatePresence initial={false}>
          {toasts.map((t) => (
            <motion.div
              key={t.id}
              layout
              className={`toast toast-${t.tone}`}
              initial={{ opacity: 0, y: 16, scale: 0.96 }}
              animate={{ opacity: 1, y: 0, scale: 1 }}
              exit={{ opacity: 0, x: 24, transition: { duration: 0.16 } }}
              transition={spring}
            >
              <Icon name={t.tone === "error" ? "alert" : t.tone === "info" ? "sparkle" : "check"} />
              <span>{t.message}</span>
            </motion.div>
          ))}
        </AnimatePresence>
      </div>
    </div>
  );
}
