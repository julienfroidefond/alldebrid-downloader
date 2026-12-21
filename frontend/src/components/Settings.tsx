import { AnimatePresence, motion } from "motion/react";
import { useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import type { AdUser, Category, Notify, Settings } from "../types";
import { api, copyText, fmtDuration, fmtNumber, json, postJson, useInterval } from "../lib";
import { Icon } from "./Icon";
import { Switch, Stepper, softSpring, spring } from "./ui";

type Form = {
  default_save_path: string;
  categories: Category[];
  max_concurrent_downloads: number;
  download_parallelism: number;
  ad_poll_interval_secs: number;
  allowed_extensions: string[];
  exclude_samples: boolean;
  add_paused_default: boolean;
  auto_retry_unavailable: boolean;
  auto_retry_interval_secs: number;
  report_failures_to_arr: boolean;
  report_failure_after: number;
  web_username: string;
};

const fromSettings = (s: Settings): Form => ({
  default_save_path: s.default_save_path,
  categories: s.categories.map((c) => ({ ...c })),
  max_concurrent_downloads: s.max_concurrent_downloads,
  download_parallelism: s.download_parallelism,
  ad_poll_interval_secs: s.ad_poll_interval_secs,
  allowed_extensions: [...s.allowed_extensions],
  exclude_samples: s.exclude_samples,
  add_paused_default: s.add_paused_default,
  auto_retry_unavailable: s.auto_retry_unavailable,
  auto_retry_interval_secs: s.auto_retry_interval_secs,
  report_failures_to_arr: s.report_failures_to_arr,
  report_failure_after: s.report_failure_after,
  web_username: s.web_username,
});

const RETRY_STEPS = [900, 1800, 3600, 6 * 3600, 24 * 3600];

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
const formKeys = (f: Form) => Object.keys(f) as (keyof Form)[];
const cleanCategories = (cats: Category[]) => cats.filter((c) => c.name.trim());

/**
 * Applique les modifications de catégories faites dans le formulaire (par
 * rapport à `initial`) sur la liste la plus récente du serveur (`fresh`) : les
 * catégories créées entre-temps (Sonarr, Radarr…) sont conservées.
 */
function mergeCategories(initial: Category[], edited: Category[], fresh: Category[]): Category[] {
  const kept = cleanCategories(edited);
  const editedNames = new Set(kept.map((c) => c.name.trim()));
  // Supprimées (ou renommées) dans le formulaire.
  const removed = new Set(initial.map((c) => c.name).filter((n) => !editedNames.has(n)));
  // Ajoutées ou modifiées dans le formulaire.
  const changed = kept.filter((c) => !initial.some((i) => i.name === c.name.trim() && i.save_path === c.save_path));
  const out = fresh.filter((c) => !removed.has(c.name) && !changed.some((x) => x.name.trim() === c.name));
  return [...out, ...changed];
}

export function SettingsView({
  settings,
  onSaved,
  reload,
  onToast,
}: {
  settings: Settings;
  onSaved: (s: Settings) => void;
  reload: () => void;
  onToast: Notify;
}) {
  const [initial, setInitial] = useState<Form>(() => fromSettings(settings));
  const [form, setForm] = useState<Form>(initial);
  const [password, setPassword] = useState("");
  const [currentPassword, setCurrentPassword] = useState("");
  const credentialsLocked = settings.credentials_managed_by_env;
  const [busy, setBusy] = useState(false);
  // Valeurs envoyées lors du dernier enregistrement réussi : elles prennent la
  // valeur normalisée renvoyée par le serveur.
  const sent = useRef<Partial<Form>>({});

  // Nouveaux réglages (rechargement, « Tester », liaison PIN, enregistrement) :
  // seuls les champs que l’utilisateur n’a pas modifiés prennent la nouvelle
  // valeur ; la saisie en cours est conservée.
  const lastInitial = useRef(initial);
  useEffect(() => {
    const next = fromSettings(settings);
    const prev = lastInitial.current;
    lastInitial.current = next;
    setInitial(next);
    setForm((f) => {
      const merged = { ...f };
      for (const k of formKeys(next)) {
        const wasSent = k in sent.current && same(f[k], sent.current[k]);
        if (same(f[k], prev[k]) || wasSent) (merged as any)[k] = next[k];
      }
      // Catégories en cours d’édition : on rejoue les modifications sur la
      // nouvelle liste, sinon une catégorie créée entre-temps (Sonarr…) serait
      // vue comme supprimée par l’utilisateur.
      if (!same(f.categories, prev.categories) && !("categories" in sent.current && same(f.categories, sent.current.categories))) {
        merged.categories = [
          ...mergeCategories(prev.categories, f.categories, next.categories),
          ...f.categories.filter((c) => !c.name.trim()),
        ];
      }
      return merged;
    });
    sent.current = {};
  }, [settings]);

  const changedKeys = formKeys(form).filter((k) => !same(form[k], initial[k]));
  const dirty = changedKeys.length > 0 || password.length > 0;
  const set = <K extends keyof Form>(k: K, v: Form[K]) => setForm((f) => ({ ...f, [k]: v }));

  /** Envoie un patch partiel (champ absent = inchangé côté serveur). */
  async function post(payload: Record<string, unknown>, message: string) {
    setBusy(true);
    try {
      const next = await postJson<Settings>("/api/ui/settings", payload);
      onSaved(next);
      onToast(message);
      return true;
    } catch (e: any) {
      // La saisie est conservée : l’utilisateur peut corriger et réessayer.
      onToast(e.message || "Enregistrement impossible", "error");
      return false;
    } finally {
      setBusy(false);
    }
  }

  /** N’envoie que les champs modifiés. */
  async function save() {
    const patch: Record<string, unknown> = {};
    for (const k of changedKeys) patch[k] = form[k];
    if (changedKeys.includes("categories")) {
      // Relecture juste avant l’envoi : la liste est remplacée en bloc côté
      // serveur, on fusionne donc nos modifications avec la version courante.
      try {
        const fresh = await json<Settings>("/api/ui/settings");
        patch.categories = mergeCategories(initial.categories, form.categories, fresh.categories);
      } catch (e: any) {
        onToast(e.message || "Enregistrement impossible", "error");
        return;
      }
    }
    // Identifiants gérés par l'environnement : jamais envoyés.
    if (credentialsLocked) delete patch.web_username;
    sent.current = Object.fromEntries(Object.keys(patch).map((k) => [k, form[k as keyof Form]])) as Partial<Form>;
    const ok = await post(
      {
        ...patch,
        ...(password && !credentialsLocked ? { web_password: password, current_password: currentPassword } : {}),
      },
      "Réglages enregistrés",
    );
    if (ok) {
      setPassword("");
      setCurrentPassword("");
    } else sent.current = {};
  }

  return (
    <>
      <header className="page-head">
        <h1>Réglages</h1>
      </header>

      <div className="settings">
        <Account settings={settings} onToast={onToast} reload={reload} onSaveToken={(token) => post({ alldebrid_token: token }, "Jeton enregistré")} onUnlink={() => post({ clear_alldebrid_token: true }, "Compte AllDebrid délié")} />

        <Section icon="download" title="Téléchargements" subtitle="Où et à quel rythme les fichiers arrivent sur le disque.">
          <div className="field">
            <label htmlFor="s-path">Dossier par défaut</label>
            <input id="s-path" className="mono-input" value={form.default_save_path} onChange={(e) => set("default_save_path", e.target.value)} />
            <span className="hint">Les catégories sans dossier dédié utilisent un sous-dossier portant leur nom.</span>
          </div>
          <Categories value={form.categories} onChange={(v) => set("categories", v)} />
          <div className="tuning">
            <Tuning label="Torrents simultanés" hint="Téléchargés en même temps.">
              <Stepper label="Torrents simultanés" min={1} max={20} value={form.max_concurrent_downloads} onChange={(v) => set("max_concurrent_downloads", v)} />
            </Tuning>
            <Tuning label="Fichiers en parallèle" hint="Par torrent.">
              <Stepper label="Fichiers en parallèle" min={1} max={8} value={form.download_parallelism} onChange={(v) => set("download_parallelism", v)} />
            </Tuning>
            <Tuning label="Suivi AllDebrid" hint="Secondes entre deux vérifications.">
              <Stepper label="Intervalle de suivi" min={1} max={60} value={form.ad_poll_interval_secs} onChange={(v) => set("ad_poll_interval_secs", v)} />
            </Tuning>
          </div>
        </Section>

        <Section icon="file" title="Fichiers récupérés" subtitle="Ce qui est gardé dans chaque torrent.">
          <Extensions value={form.allowed_extensions} onChange={(v) => set("allowed_extensions", v)} />
          <Switch checked={form.exclude_samples} onChange={(v) => set("exclude_samples", v)} label="Ignorer les fichiers sample" hint="Extraits vidéo fournis avec certains torrents." />
        </Section>

        <Section icon="retry" title="Comportement" subtitle="Ce qui se passe automatiquement.">
          <Switch checked={form.add_paused_default} onChange={(v) => set("add_paused_default", v)} label="Ajouter les nouveaux torrents en pause" hint="Vous les lancez ensuite à la main." />
          <Switch
            checked={form.auto_retry_unavailable}
            onChange={(v) => set("auto_retry_unavailable", v)}
            label="Relancer les torrents introuvables"
            hint="AllDebrid peut trouver des sources plus tard."
          />
          <AnimatePresence initial={false}>
            {form.auto_retry_unavailable && (
              <motion.div className="retry-every" initial={{ height: 0, opacity: 0 }} animate={{ height: "auto", opacity: 1 }} exit={{ height: 0, opacity: 0 }}>
                <span className="label">Toutes les</span>
                <div className="choice-row">
                  {RETRY_STEPS.map((s) => (
                    <button type="button" key={s} className={`choice ${form.auto_retry_interval_secs === s ? "is-on" : ""}`} onClick={() => set("auto_retry_interval_secs", s)}>
                      {fmtDuration(s)}
                    </button>
                  ))}
                  {!RETRY_STEPS.includes(form.auto_retry_interval_secs) && <span className="choice is-on">{fmtDuration(form.auto_retry_interval_secs)}</span>}
                </div>
              </motion.div>
            )}
          </AnimatePresence>
          <Switch
            checked={form.report_failures_to_arr}
            onChange={(v) => set("report_failures_to_arr", v)}
            label="Signaler l’échec à Sonarr/Radarr"
            hint={
              form.auto_retry_unavailable
                ? "Un torrent toujours introuvable après les relances est retiré de leur vue : Sonarr/Radarr marqueront le téléchargement en échec et lanceront une nouvelle recherche. Il reste visible ici ; « Réessayer » le fait réapparaître."
                : "Un torrent introuvable est aussitôt retiré de leur vue : Sonarr/Radarr marqueront le téléchargement en échec et lanceront une nouvelle recherche. Il reste visible ici ; « Réessayer » le fait réapparaître."
            }
          />
          <AnimatePresence initial={false}>
            {form.report_failures_to_arr && form.auto_retry_unavailable && (
              <motion.div className="retry-every" initial={{ height: 0, opacity: 0 }} animate={{ height: "auto", opacity: 1 }} exit={{ height: 0, opacity: 0 }}>
                <Tuning label="Relances avant signalement" hint="Relances automatiques infructueuses avant de déclarer l’échec ; elles cessent ensuite.">
                  <Stepper label="Relances avant signalement" min={1} max={10} value={form.report_failure_after} onChange={(v) => set("report_failure_after", v)} />
                </Tuning>
              </motion.div>
            )}
          </AnimatePresence>
        </Section>

        <Section icon="plug" title="Sonarr, Radarr, Lidarr" subtitle="Ajoutez un client de téléchargement « qBittorrent » avec ces valeurs.">
          <div className="connect">
            <Copyable label="Hôte" value={window.location.hostname} onToast={onToast} />
            <Copyable label="Port" value={String(window.location.port || settings.listen_port)} onToast={onToast} />
            <Copyable label="Identifiant" value={settings.web_username} onToast={onToast} />
            <div className="copyable-field">
              <span className="label">Mot de passe</span>
              <span className="muted">celui de cette interface</span>
            </div>
          </div>
          <div className="form-grid">
            <div className="field">
              <label htmlFor="s-user">Identifiant de connexion</label>
              <input id="s-user" value={form.web_username} onChange={(e) => set("web_username", e.target.value)} autoComplete="username" disabled={credentialsLocked} />
            </div>
            <div className="field">
              <label htmlFor="s-pass">Nouveau mot de passe</label>
              <input
                id="s-pass"
                type="password"
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                placeholder={credentialsLocked ? "Géré par l’environnement" : "Inchangé (8 caractères min.)"}
                autoComplete="new-password"
                minLength={8}
                disabled={credentialsLocked}
              />
            </div>
            {password && !credentialsLocked && (
              <div className="field">
                <label htmlFor="s-pass-current">Mot de passe actuel</label>
                <input id="s-pass-current" type="password" value={currentPassword} onChange={(e) => setCurrentPassword(e.target.value)} autoComplete="current-password" />
              </div>
            )}
          </div>
          <span className="hint">
            {credentialsLocked
              ? "Identifiants définis par AD_ADMIN_USERNAME et AD_ADMIN_PASSWORD (ou AD_ADMIN_PASSWORD_FILE) : modifiez-les dans l’environnement du serveur puis redémarrez. Toutes les sessions seront alors déconnectées."
              : "Changer les identifiants déconnecte les autres sessions : pensez à mettre à jour Sonarr et Radarr. Le mot de passe actuel est demandé pour en définir un nouveau."}
          </span>
        </Section>

        <p className="settings-foot">
          Version {settings.version} · données dans <code>{settings.data_dir}</code>
        </p>
      </div>

      <AnimatePresence>
        {dirty && (
          <motion.div className="savebar" initial={{ y: 80, opacity: 0 }} animate={{ y: 0, opacity: 1 }} exit={{ y: 80, opacity: 0 }} transition={spring}>
            <span>Modifications non enregistrées</span>
            <button
              className="btn btn-ghost btn-sm"
              onClick={() => {
                setForm(initial);
                setPassword("");
                setCurrentPassword("");
              }}
            >
              Annuler
            </button>
            <button className="btn btn-primary btn-sm" onClick={() => save()} disabled={busy}>
              {busy ? <span className="spinner" /> : "Enregistrer"}
            </button>
          </motion.div>
        )}
      </AnimatePresence>
    </>
  );
}

function Section({ icon, title, subtitle, children }: { icon: string; title: string; subtitle?: string; children: ReactNode }) {
  return (
    <section className="section">
      <header className="section-head">
        <span className="section-icon">
          <Icon name={icon} />
        </span>
        <div>
          <h2>{title}</h2>
          {subtitle && <p>{subtitle}</p>}
        </div>
      </header>
      <div className="section-body">{children}</div>
    </section>
  );
}

function Tuning({ label, hint, children }: { label: string; hint: string; children: ReactNode }) {
  return (
    <div className="tuning-item">
      <span className="label">{label}</span>
      {children}
      <span className="hint">{hint}</span>
    </div>
  );
}

function Copyable({ label, value, onToast }: { label: string; value: string; onToast: Notify }) {
  return (
    <div className="copyable-field">
      <span className="label">{label}</span>
      <button
        type="button"
        className="copy-value"
        onClick={async () => (await copyText(value)) && onToast(`${label} copié`, "info")}
        title="Copier"
      >
        <span className="mono">{value}</span>
        <Icon name="copy" />
      </button>
    </div>
  );
}

function Categories({ value, onChange }: { value: Category[]; onChange: (v: Category[]) => void }) {
  const update = (i: number, patch: Partial<Category>) => onChange(value.map((c, j) => (j === i ? { ...c, ...patch } : c)));
  return (
    <div className="field">
      <span className="label">Catégories</span>
      <span className="hint">Sonarr et Radarr envoient leur catégorie : chacune peut avoir son propre dossier.</span>
      <div className="cat-editor">
        <AnimatePresence initial={false}>
          {value.map((c, i) => (
            <motion.div key={i} className="cat-row" initial={{ opacity: 0, height: 0 }} animate={{ opacity: 1, height: "auto" }} exit={{ opacity: 0, height: 0 }} transition={softSpring}>
              <input aria-label="Nom de la catégorie" placeholder="tv" value={c.name} onChange={(e) => update(i, { name: e.target.value })} />
              <input aria-label="Dossier de la catégorie" className="mono-input" placeholder="Sous le dossier par défaut" value={c.save_path} onChange={(e) => update(i, { save_path: e.target.value })} />
              <button type="button" className="icon-btn icon-btn-danger" aria-label={`Supprimer la catégorie ${c.name}`} onClick={() => onChange(value.filter((_, j) => j !== i))}>
                <Icon name="trash" />
              </button>
            </motion.div>
          ))}
        </AnimatePresence>
        <button type="button" className="btn btn-ghost btn-sm add-cat" onClick={() => onChange([...value, { name: "", save_path: "" }])}>
          <Icon name="plus" /> Ajouter une catégorie
        </button>
      </div>
    </div>
  );
}

function Extensions({ value, onChange }: { value: string[]; onChange: (v: string[]) => void }) {
  const [draft, setDraft] = useState("");
  const commit = () => {
    const items = draft
      .split(/[,\s]+/)
      .map((x) => x.trim().replace(/^\./, "").toLowerCase())
      .filter((x) => x && !value.includes(x));
    if (items.length) onChange([...value, ...items]);
    setDraft("");
  };
  const onKey = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Enter" || e.key === "," || e.key === " ") {
      e.preventDefault();
      commit();
    } else if (e.key === "Backspace" && !draft && value.length) onChange(value.slice(0, -1));
  };
  return (
    <div className="field">
      <label htmlFor="s-ext">Extensions conservées</label>
      <div className="chips-input">
        <AnimatePresence initial={false}>
          {value.map((x) => (
            <motion.span key={x} className="chip" layout initial={{ opacity: 0, scale: 0.8 }} animate={{ opacity: 1, scale: 1 }} exit={{ opacity: 0, scale: 0.8 }} transition={spring}>
              .{x}
              <button type="button" aria-label={`Retirer .${x}`} onClick={() => onChange(value.filter((y) => y !== x))}>
                <Icon name="close" />
              </button>
            </motion.span>
          ))}
        </AnimatePresence>
        <input id="s-ext" value={draft} onChange={(e) => setDraft(e.target.value)} onKeyDown={onKey} onBlur={commit} placeholder={value.length ? "Ajouter…" : "mkv, mp4, srt…"} />
      </div>
      <span className="hint">{value.length ? "Les autres fichiers du torrent sont ignorés." : "Aucune restriction : tous les fichiers sont téléchargés."}</span>
    </div>
  );
}

/* -------------------------------------------------------------------------- */
/* AllDebrid account                                                           */
/* -------------------------------------------------------------------------- */

type Pin = { pin: string; user_url: string; expires_in: number; started: number };

/**
 * Tant que `pin` est défini, interroge AllDebrid toutes les 3 s (y compris
 * onglet masqué : le code est validé sur alldebrid.com, souvent dans un autre
 * onglet) et fait avancer une horloge chaque seconde. Le suivi s’arrête à la
 * liaison, sur une erreur définitive (`pending: false` : code expiré ou
 * refusé, jeton absent…), à l’expiration locale, à l’annulation ou au
 * démontage. Les erreurs passagères (réseau, maintenance) n’interrompent pas
 * le suivi. Retourne les secondes restantes.
 */
function usePinPolling(pin: Pin | null, clear: () => void, onToast: Notify, reload: () => void) {
  const [now, setNow] = useState(Date.now());
  const inFlight = useRef(false);
  const remaining = pin ? Math.max(0, pin.expires_in - (now - pin.started) / 1000) : 0;
  useInterval(() => setNow(Date.now()), pin ? 1000 : null, { background: true });
  useEffect(() => {
    if (pin && remaining <= 0) {
      clear();
      onToast("Code expiré : demandez-en un nouveau", "error");
    }
  }, [pin, remaining <= 0]);
  useInterval(
    async () => {
      if (inFlight.current) return;
      inFlight.current = true;
      try {
        const r = await api("/api/ui/alldebrid/pin/check", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: "{}",
        });
        const data: { ok?: boolean; activated?: boolean; pending?: boolean; error?: string } = await r
          .json()
          .catch(() => ({}));
        if (r.ok && data.ok) {
          if (data.activated) {
            clear();
            onToast("Compte AllDebrid lié");
            reload();
          }
          return;
        }
        // Échec définitif : code expiré/refusé, ou validé sans jeton enregistré.
        if (data.pending === false || data.activated) {
          clear();
          onToast(data.error || "Liaison impossible", "error");
          if (data.activated) reload();
        }
        // Sinon : erreur passagère, nouvel essai au prochain tick.
      } catch (e: any) {
        if (e?.message === "SESSION") {
          clear();
          onToast("Session expirée : reconnectez-vous", "error");
        }
        // Erreur réseau : passagère, on continue.
      } finally {
        inFlight.current = false;
      }
    },
    pin ? 3000 : null,
    { background: true },
  );
  return remaining;
}

function Account({
  settings,
  onToast,
  reload,
  onSaveToken,
  onUnlink,
}: {
  settings: Settings;
  onToast: Notify;
  reload: () => void;
  onSaveToken: (t: string) => Promise<boolean>;
  onUnlink: () => Promise<boolean>;
}) {
  const [testing, setTesting] = useState(false);
  const [pin, setPin] = useState<Pin | null>(null);
  const [manual, setManual] = useState(false);
  const [token, setToken] = useState("");
  const user = settings.alldebrid_user;
  const linked = settings.alldebrid_token_set;

  async function test() {
    setTesting(true);
    try {
      const r = await postJson<{ ok: boolean; user?: AdUser; error?: string }>("/api/ui/alldebrid/test", {});
      if (r.ok) onToast(`Connecté en tant que ${r.user?.username}`);
      else onToast(r.error || "Connexion refusée", "error");
      reload();
    } catch (e: any) {
      onToast(e.message, "error");
    } finally {
      setTesting(false);
    }
  }

  async function startPin() {
    try {
      const r = await postJson<{ ok: boolean; pin: string; user_url: string; expires_in: number; error?: string }>("/api/ui/alldebrid/pin/start", {});
      if (!r.ok) return onToast(r.error || "Impossible d’obtenir un code", "error");
      setPin({ pin: r.pin, user_url: r.user_url, expires_in: r.expires_in, started: Date.now() });
    } catch (e: any) {
      onToast(e.message, "error");
    }
  }

  const remaining = usePinPolling(pin, () => setPin(null), onToast, reload);
  const daysLeft = user?.premium_until ? Math.max(0, Math.ceil((user.premium_until - Date.now() / 1000) / 86400)) : null;
  const state = !linked ? "missing" : settings.alldebrid_user_error ? "error" : user ? (user.is_premium ? "ok" : "warn") : "idle";

  return (
    <section className={`section account-section account-${state}`}>
      <div className="account-hero">
        <span className="account-avatar account-avatar-lg">{user?.username?.slice(0, 1).toUpperCase() || <Icon name="key" />}</span>
        <div className="account-id">
          <h2>{!linked ? "Liez votre compte AllDebrid" : user?.username || "Compte AllDebrid"}</h2>
          <p>
            {!linked
              ? "Le plus simple : un code à valider sur alldebrid.com, sans copier de jeton."
              : settings.alldebrid_user_error
                ? settings.alldebrid_user_error
                : user
                  ? user.is_premium
                    ? `Premium${daysLeft !== null ? ` · expire dans ${daysLeft} jours` : ""}${user.fidelity_points ? ` · ${fmtNumber(user.fidelity_points)} points fidélité` : ""}`
                    : "Compte sans abonnement premium : les téléchargements seront refusés."
                  : `Jeton ${settings.alldebrid_token_hint}`}
          </p>
          {user?.is_premium && daysLeft !== null && (
            <div className={`premium-meter ${daysLeft < 7 ? "is-low" : ""}`} title={`${daysLeft} jours restants`}>
              <motion.span initial={{ scaleX: 0 }} animate={{ scaleX: Math.min(1, daysLeft / 90) }} transition={softSpring} />
            </div>
          )}
        </div>
        <div className="account-actions">
          {linked && (
            <button className="btn btn-ghost btn-sm" onClick={test} disabled={testing}>
              {testing ? <span className="spinner" /> : <Icon name="refresh" />}
              Tester
            </button>
          )}
          {!pin && (
            <button className={`btn btn-sm ${linked ? "btn-ghost" : "btn-primary"}`} onClick={startPin}>
              <Icon name="link" />
              {linked ? "Changer de compte" : "Lier avec un code"}
            </button>
          )}
        </div>
      </div>

      <AnimatePresence initial={false}>
        {pin && (
          <motion.div className="pin" initial={{ height: 0, opacity: 0 }} animate={{ height: "auto", opacity: 1 }} exit={{ height: 0, opacity: 0 }} transition={softSpring}>
            <div className="pin-inner">
              <ol className="pin-steps">
                <li>
                  Ouvrez{" "}
                  <a href={pin.user_url} target="_blank" rel="noreferrer">
                    {pin.user_url.replace(/^https?:\/\//, "")}
                  </a>
                </li>
                <li>Saisissez ce code</li>
                <li>La liaison se fait toute seule ici</li>
              </ol>
              <div className="pin-code" aria-label={`Code ${pin.pin}`}>
                {pin.pin.split("").map((c, i) => (
                  <motion.span key={i} initial={{ opacity: 0, y: 8 }} animate={{ opacity: 1, y: 0 }} transition={{ ...spring, delay: i * 0.04 }}>
                    {c}
                  </motion.span>
                ))}
              </div>
              <div className="pin-wait">
                <span className="spinner" /> En attente de validation · expire dans {fmtDuration(remaining)}
                <button className="btn btn-ghost btn-sm" onClick={() => setPin(null)}>
                  Annuler
                </button>
              </div>
            </div>
          </motion.div>
        )}
      </AnimatePresence>

      <div className="account-more">
        <button type="button" className="disclosure" aria-expanded={manual} onClick={() => setManual((m) => !m)}>
          <Icon name="chevron" /> {linked ? "Remplacer le jeton API à la main" : "J’ai déjà un jeton API"}
        </button>
        {linked && (
          <button type="button" className="link-danger" onClick={onUnlink}>
            Délier le compte
          </button>
        )}
      </div>
      <AnimatePresence initial={false}>
        {manual && (
          <motion.form
            className="token-form"
            initial={{ height: 0, opacity: 0 }}
            animate={{ height: "auto", opacity: 1 }}
            exit={{ height: 0, opacity: 0 }}
            onSubmit={async (e) => {
              e.preventDefault();
              if (!token.trim()) return;
              // En cas d’échec, le jeton saisi reste dans le champ.
              if (!(await onSaveToken(token.trim()))) return;
              setToken("");
              setManual(false);
            }}
          >
            <input type="password" className="mono-input" value={token} onChange={(e) => setToken(e.target.value)} placeholder="Collez le jeton depuis alldebrid.com/apikeys" aria-label="Jeton API AllDebrid" autoComplete="off" />
            <button className="btn btn-primary btn-sm" disabled={!token.trim()}>
              Enregistrer le jeton
            </button>
          </motion.form>
        )}
      </AnimatePresence>
    </section>
  );
}
