import { motion } from "motion/react";
import { useState, type CSSProperties, type FormEvent } from "react";
import { softSpring } from "./ui";

export function Login({ onLogin }: { onLogin: (username: string, password: string) => Promise<string | null> }) {
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [shake, setShake] = useState(0);

  async function submit(e: FormEvent) {
    e.preventDefault();
    if (!username || !password) {
      setShake((s) => s + 1);
      return setError("Renseignez l’identifiant et le mot de passe.");
    }
    setBusy(true);
    setError("");
    const err = await onLogin(username, password);
    setBusy(false);
    if (err) {
      setError(err);
      setPassword("");
      setShake((s) => s + 1);
    }
  }

  return (
    <section className="login" aria-labelledby="login-title">
      <div className="login-flow" aria-hidden="true">
        {Array.from({ length: 7 }).map((_, i) => (
          <span key={i} style={{ "--i": i } as CSSProperties} />
        ))}
      </div>
      <motion.div
        className="login-card"
        initial={{ opacity: 0, y: 18 }}
        animate={{ opacity: 1, y: 0 }}
        transition={softSpring}
      >
        <span className="brand-mark brand-mark-lg" aria-hidden="true">
          <svg viewBox="0 0 32 32">
            <path d="M6 10a6 6 0 0 1 11.3-2.8A5 5 0 1 1 22 17H9.5A4.5 4.5 0 0 1 6 10z" className="brand-cloud" />
            <path d="M16 15v12m0 0 4-4m-4 4-4-4" className="brand-arrow" />
          </svg>
        </span>
        <h1 id="login-title">AllDebrid Downloader</h1>
        <p className="login-sub">Du cloud AllDebrid à votre disque, pour Sonarr, Radarr et Lidarr.</p>
        <motion.form
          className="stack"
          onSubmit={submit}
          key={shake}
          animate={shake ? { x: [0, -8, 7, -4, 2, 0] } : undefined}
          transition={{ duration: 0.38 }}
        >
          <div className="field">
            <label htmlFor="login-user">Identifiant</label>
            <input id="login-user" value={username} onChange={(e) => setUsername(e.target.value)} autoComplete="username" autoFocus />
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
          <button className="btn btn-primary btn-block btn-lg" disabled={busy}>
            {busy ? <span className="spinner" aria-label="Connexion en cours" /> : "Se connecter"}
          </button>
        </motion.form>
      </motion.div>
    </section>
  );
}
