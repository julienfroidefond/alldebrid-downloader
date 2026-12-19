import { useState, type FormEvent } from "react";
import { Icon } from "./Icon";

export function Login({
  onLogin,
}: {
  onLogin: (username: string, password: string) => Promise<string | null>;
}) {
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  async function submit(e: FormEvent) {
    e.preventDefault();
    if (!username || !password)
      return setError("Renseignez l'identifiant et le mot de passe.");
    setBusy(true);
    setError("");
    const err = await onLogin(username, password);
    setBusy(false);
    if (err) {
      setError(err);
      setPassword("");
    }
  }
  return (
    <section className="login-screen" aria-labelledby="login-title">
      <div className="login-card">
        <div className="brand-mark brand-mark-lg">
          <Icon name="bolt" />
        </div>
        <h1 id="login-title">AllDebrid Downloader</h1>
        <p className="login-sub">
          Vos torrents téléchargés par AllDebrid, exposés comme un client
          qBittorrent à Sonarr, Radarr et Lidarr.
        </p>
        <form className="stack" onSubmit={submit}>
          <div className="field">
            <label htmlFor="login-user">Identifiant</label>
            <input
              id="login-user"
              value={username}
              onChange={(e) => setUsername(e.target.value)}
              autoComplete="username"
              autoFocus
            />
          </div>
          <div className="field">
            <label htmlFor="login-pass">Mot de passe</label>
            <input
              id="login-pass"
              type="password"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              autoComplete="current-password"
            />
          </div>
          {error && (
            <p className="form-error" role="alert">
              {error}
            </p>
          )}
          <button className="btn btn-primary btn-block" disabled={busy}>
            {busy ? "Connexion…" : "Se connecter"}
          </button>
        </form>
      </div>
    </section>
  );
}
