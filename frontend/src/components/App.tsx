import { useEffect, useState } from "react";
import type { Dashboard, Log, Settings, View } from "../types";
import { api, formBody, json } from "../lib";
import { Icon } from "./Icon";
import { Login } from "./Login";
import { LogsView } from "./Logs";
import { SettingsView } from "./Settings";
import { StatsView } from "./Stats";
import { TorrentView } from "./Torrents";

export function App() {
  const [authenticated, setAuthenticated] = useState<boolean | null>(null);
  const [view, setView] = useState<View>("torrents");
  const [dashboard, setDashboard] = useState<Dashboard | null>(null);
  const [settings, setSettings] = useState<Settings | null>(null);
  const [logs, setLogs] = useState<Log[]>([]);
  const [toast, setToast] = useState<{
    message: string;
    error?: boolean;
  } | null>(null);
  const [user, setUser] = useState<any>(null);
  const notify = (message: string, error = false) => {
    setToast({ message, error });
    window.setTimeout(() => setToast(null), 4200);
  };
  const loadDashboard = async () => {
    try {
      setDashboard(await json<Dashboard>("/api/ui/dashboard"));
    } catch (e: any) {
      if (e.message === "SESSION") setAuthenticated(false);
      else notify(e.message, true);
    }
  };
  const loadSettings = async () => {
    try {
      setSettings(await json<Settings>("/api/ui/settings"));
    } catch (e: any) {
      if (e.message === "SESSION") setAuthenticated(false);
      else notify(e.message, true);
    }
  };
  const loadLogs = async () => {
    try {
      setLogs(await json<Log[]>("/api/ui/logs"));
    } catch (e: any) {
      if (e.message === "SESSION") setAuthenticated(false);
      else notify(e.message, true);
    }
  };
  useEffect(() => {
    json<any>("/api/ui/me")
      .then((me) => {
        setUser(me);
        setAuthenticated(!!me.authenticated);
      })
      .catch(() => setAuthenticated(false));
  }, []);
  useEffect(() => {
    if (!authenticated) return;
    loadDashboard();
    loadSettings();
    const timer = window.setInterval(() => {
      if (document.visibilityState === "visible") loadDashboard();
    }, 1800);
    return () => clearInterval(timer);
  }, [authenticated]);
  useEffect(() => {
    if (authenticated && view === "logs") loadLogs();
  }, [authenticated, view]);
  async function login(username: string, password: string) {
    try {
      const r = await fetch("/api/v2/auth/login", {
        method: "POST",
        headers: { "Content-Type": "application/x-www-form-urlencoded" },
        credentials: "same-origin",
        body: formBody({ username, password }),
      });
      if ((await r.text()).trim() === "Ok.") {
        setUser({ username });
        setAuthenticated(true);
        return null;
      }
      return "Identifiant ou mot de passe incorrect.";
    } catch {
      return "Impossible de joindre le serveur.";
    }
  }
  async function logout() {
    await fetch("/api/v2/auth/logout", {
      method: "POST",
      credentials: "same-origin",
    }).catch(() => {});
    setAuthenticated(false);
    setDashboard(null);
    setSettings(null);
  }
  if (authenticated === null)
    return (
      <div className="boot-screen">
        <div className="boot-label">AllDebrid Downloader</div>
      </div>
    );
  if (!authenticated) return <Login onLogin={login} />;
  const titles: Record<View, [string, string]> = {
    torrents: ["Torrents", "Suivi des téléchargements AllDebrid"],
    stats: ["Statistiques", "Historique des téléchargements"],
    settings: [
      "Réglages",
      "Connexion AllDebrid, téléchargements et accès qBittorrent",
    ],
    logs: ["Journaux", "Journal d’activité du serveur"],
  };
  return (
    <div className="app">
      <aside className="sidebar">
        <div className="brand">
          <div className="brand-mark">
            <Icon name="bolt" />
          </div>
          <div className="brand-text">
            <span className="brand-name">AllDebrid</span>
            <span className="brand-sub">Downloader</span>
          </div>
        </div>
        <nav className="nav" aria-label="Navigation principale">
          {(
            [
              ["torrents", "Torrents", "torrent"],
              ["stats", "Statistiques", "chart"],
              ["settings", "Réglages", "settings"],
              ["logs", "Journaux", "logs"],
            ] as const
          ).map(([id, label, icon]) => (
            <button
              key={id}
              className={`nav-item ${view === id ? "active" : ""}`}
              onClick={() => setView(id)}
            >
              <Icon name={icon} />
              <span className="nav-label">{label}</span>
              {id === "torrents" && (
                <span className="nav-badge">
                  {dashboard?.overview.total || 0}
                </span>
              )}
            </button>
          ))}
        </nav>
        <div className="sidebar-foot">
          <div className="account-card">
            <span className="account-avatar">
              {(user?.username || "A").slice(0, 1).toUpperCase()}
            </span>
            <span className="account-text">
              <span className="account-name">
                {user?.username || "Administrateur"}
              </span>
              <span className="account-sub">Interface web</span>
            </span>
            <span className="dot dot-green" />
          </div>
          <button className="btn btn-ghost btn-sm btn-block" onClick={logout}>
            <Icon name="logout" />
            <span>Déconnexion</span>
          </button>
        </div>
      </aside>
      <main id="main" className="main" tabIndex={-1}>
        <header className="topbar">
          <div className="topbar-title">
            <h1>{titles[view][0]}</h1>
            <p className="page-sub">{titles[view][1]}</p>
          </div>
          <div className="topbar-actions">
            <span className="conn-pill">
              <span className="dot dot-green" />
              AllDebrid
            </span>
            <button
              className="btn btn-ghost btn-icon"
              onClick={() =>
                view === "torrents"
                  ? loadDashboard()
                  : view === "logs"
                    ? loadLogs()
                    : loadSettings()
              }
              aria-label="Rafraîchir"
            >
              <Icon name="refresh" />
            </button>
          </div>
        </header>
        <div className="view-stage" key={view}>
          {view === "torrents" && dashboard && (
            <TorrentView
              dashboard={dashboard}
              onReload={loadDashboard}
              onToast={notify}
            />
          )}
          {view === "stats" && <StatsView />}
          {view === "settings" && settings && (
            <SettingsView
              settings={settings}
              reload={loadSettings}
              onToast={notify}
            />
          )}
          {view === "logs" && <LogsView logs={logs} reload={loadLogs} />}
        </div>
      </main>
      {toast && (
        <div className="toasts">
          <div className={`toast ${toast.error ? "error" : "success"}`}>
            <Icon name={toast.error ? "alert" : "check"} />
            <span>{toast.message}</span>
          </div>
        </div>
      )}
    </div>
  );
}
