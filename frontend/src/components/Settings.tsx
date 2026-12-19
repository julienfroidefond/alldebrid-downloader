import { useState, type FormEvent } from "react";
import type { Settings } from "../types";
import { json } from "../lib";
import { Icon } from "./Icon";

export function SettingsView({
  settings,
  reload,
  onToast,
}: {
  settings: Settings;
  reload: () => void;
  onToast: (m: string, error?: boolean) => void;
}) {
  const [token, setToken] = useState("");
  const [path, setPath] = useState(settings.default_save_path || "");
  const [max, setMax] = useState(settings.max_concurrent_downloads || 2);
  const [parallel, setParallel] = useState(settings.download_parallelism || 2);
  const [poll, setPoll] = useState(settings.ad_poll_interval_secs || 3);
  const [extensions, setExtensions] = useState(
    (settings.allowed_extensions || []).join(", "),
  );
  const [samples, setSamples] = useState(!!settings.exclude_samples);
  const [paused, setPaused] = useState(!!settings.add_paused_default);
  const [retry, setRetry] = useState(!!settings.auto_retry_unavailable);
  const [busy, setBusy] = useState(false);
  async function save(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    try {
      await json("/api/ui/settings", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          ...(token ? { alldebrid_token: token } : {}),
          default_save_path: path,
          max_concurrent_downloads: Number(max),
          download_parallelism: Number(parallel),
          ad_poll_interval_secs: Number(poll),
          allowed_extensions: extensions
            .split(",")
            .map((x: string) => x.trim())
            .filter(Boolean),
          exclude_samples: samples,
          add_paused_default: paused,
          auto_retry_unavailable: retry,
        }),
      });
      setToken("");
      onToast("Réglages enregistrés");
      reload();
    } catch (e: any) {
      onToast(e.message || "Enregistrement impossible", true);
    } finally {
      setBusy(false);
    }
  }
  return (
    <form className="settings-grid" onSubmit={save}>
      <section className="card">
        <div className="card-head">
          <span className="icon-wrap">
            <Icon name="key" />
          </span>
          <div>
            <h2>Compte AllDebrid</h2>
            <p>Jeton API et connexion au compte</p>
          </div>
        </div>
        <div className="card-body">
          <div
            className={`ad-status ${settings.alldebrid_token_set ? "ok" : "err"}`}
          >
            <div className="ad-avatar">
              {settings.alldebrid_user?.username?.slice(0, 1).toUpperCase() ||
                "?"}
            </div>
            <div className="ad-info">
              <div className="ad-name">
                {settings.alldebrid_user?.username ||
                  "Aucun compte AllDebrid lié"}
              </div>
              <div className="ad-sub">
                {settings.alldebrid_token_set
                  ? "Jeton enregistré"
                  : "Ajoutez votre jeton API pour commencer."}
              </div>
            </div>
          </div>
          <div className="field">
            <label htmlFor="settings-token">Nouveau jeton API</label>
            <input
              id="settings-token"
              type="password"
              value={token}
              onChange={(e) => setToken(e.target.value)}
              placeholder={
                settings.alldebrid_token_set
                  ? "Laisser vide pour conserver"
                  : "Collez votre jeton"
              }
            />
            <p className="help">
              Le jeton reste local et n’est transmis qu’à AllDebrid.
            </p>
          </div>
        </div>
      </section>
      <section className="card">
        <div className="card-head">
          <span className="icon-wrap">
            <Icon name="download" />
          </span>
          <div>
            <h2>Téléchargements</h2>
            <p>Dossier, concurrence et filtrage</p>
          </div>
        </div>
        <div className="card-body">
          <div className="form-grid">
            <div className="field field-full">
              <label>Dossier par défaut</label>
              <input value={path} onChange={(e) => setPath(e.target.value)} />
              <p className="help">
                Utilisé quand aucune catégorie ne définit de dossier.
              </p>
            </div>
            <div className="field">
              <label>Torrents simultanés</label>
              <input
                type="number"
                min="1"
                max="32"
                value={max}
                onChange={(e) => setMax(e.target.valueAsNumber || 1)}
              />
              <p className="help">Téléchargements actifs en même temps.</p>
            </div>
            <div className="field">
              <label>Fichiers en parallèle</label>
              <input
                type="number"
                min="1"
                max="32"
                value={parallel}
                onChange={(e) => setParallel(e.target.valueAsNumber || 1)}
              />
              <p className="help">Fichiers déverrouillés par torrent.</p>
            </div>
            <div className="field">
              <label>Polling AllDebrid (s)</label>
              <input
                type="number"
                min="1"
                max="60"
                value={poll}
                onChange={(e) => setPoll(e.target.valueAsNumber || 1)}
              />
            </div>
            <div className="field field-full">
              <label>Extensions autorisées</label>
              <input
                value={extensions}
                onChange={(e) => setExtensions(e.target.value)}
                placeholder="mkv, mp4, avi"
              />
            </div>
          </div>
          <div className="toggle-list">
            <label className="check">
              <input
                type="checkbox"
                checked={samples}
                onChange={(e) => setSamples(e.target.checked)}
              />{" "}
              Exclure les fichiers sample
            </label>
            <label className="check">
              <input
                type="checkbox"
                checked={paused}
                onChange={(e) => setPaused(e.target.checked)}
              />{" "}
              Ajouter les nouveaux torrents en pause
            </label>
            <label className="check">
              <input
                type="checkbox"
                checked={retry}
                onChange={(e) => setRetry(e.target.checked)}
              />{" "}
              Relancer automatiquement les indisponibles
            </label>
          </div>
          <div className="form-actions">
            <button className="btn btn-primary" disabled={busy}>
              {busy ? "Enregistrement…" : "Enregistrer les réglages"}
            </button>
          </div>
        </div>
      </section>
      <p className="settings-footer">
        AllDebrid Downloader v{settings.version || "—"} · Données :{" "}
        <code>{settings.data_dir || "—"}</code>
      </p>
    </form>
  );
}
