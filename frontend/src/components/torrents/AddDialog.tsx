import { AnimatePresence, motion } from "motion/react";
import { useEffect, useRef, useState, type FormEvent } from "react";
import type { Category, Notify } from "../../types";
import { api, plural, postJson } from "../../lib";
import { Icon } from "../Icon";
import { Dialog, Segmented, Switch } from "../ui";

type AddMode = "torrent" | "direct";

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
  const [mode, setMode] = useState<AddMode>("torrent");
  const [viaAllDebrid, setViaAllDebrid] = useState(false);
  const [advanced, setAdvanced] = useState(false);
  const [busy, setBusy] = useState(false);
  const [over, setOver] = useState(false);
  const fileRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (!open) return;
    // Chaque ouverture repart des valeurs par défaut (pas d’options héritées
    // d’un ajout précédent).
    setLinks(initialMagnet || "");
    setFiles(initialFiles || []);
    setCategory("");
    setSavePath("");
    setTags("");
    setAdvanced(false);
    setPaused(addPausedDefault);
    setMode("torrent");
    setViaAllDebrid(false);
    setBusy(false);
  }, [open]);

  const linkLines = links.split("\n").map((l) => l.trim()).filter(Boolean);
  const linkCount = linkLines.length;
  const total = linkCount + (mode === "torrent" ? files.length : 0);

  async function submit(e: FormEvent) {
    e.preventDefault();
    if (!total)
      return onToast(
        mode === "direct" ? "Ajoutez au moins une URL de fichier" : "Ajoutez un lien magnet ou un fichier .torrent",
        "error",
      );
    setBusy(true);
    let added = 0;
    const errors: string[] = [];
    try {
      if (mode === "direct") {
        const via = viaAllDebrid ? "alldebrid" : "direct";
        for (const url of linkLines) {
          try {
            await postJson<{ ok: boolean; hash: string }>("/api/ui/direct/add", {
              url,
              via,
              category,
              save_path: savePath,
              tags,
              paused,
            });
            added++;
          } catch (err: any) {
            if (err?.message === "SESSION") throw err;
            const label = url.length > 56 ? `${url.slice(0, 53)}…` : url;
            errors.push(`${label} : ${err.message || "ajout impossible"}`);
          }
        }
        if (added) {
          onToast(
            viaAllDebrid
              ? plural(added, "lien ajouté", "liens ajoutés")
              : plural(added, "fichier direct ajouté", "fichiers directs ajoutés"),
          );
          if (errors.length) onToast(errors.join(" · "), "error");
          onDone();
        } else onToast(errors.join(" · ") || "Ajout refusé", "error");
        return;
      }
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
      // Un envoi par fichier : l’API qBittorrent répond « Ok. » dès qu’un
      // fichier passe, ce qui ne permet pas de compter les refus.
      for (const f of files) {
        const fd = new FormData();
        fd.append("torrents", f, f.name);
        fd.append("category", category);
        fd.append("savepath", savePath);
        fd.append("tags", tags);
        fd.append("paused", String(paused));
        try {
          const r = await api("/api/v2/torrents/add", { method: "POST", body: fd });
          const text = (await r.text()).trim();
          if (r.ok && text.startsWith("Ok")) added++;
          else errors.push(`${f.name} : ${text && text !== "Fails." && text.length < 200 ? text : "fichier refusé"}`);
        } catch (err: any) {
          if (err?.message === "SESSION") throw err;
          errors.push(`${f.name} : ${err.message || "envoi impossible"}`);
        }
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

  const title = mode === "direct" ? "Ajouter des fichiers directs" : "Ajouter des torrents";

  return (
    <Dialog open={open} onClose={onClose} title={title} wide>
      <form onSubmit={submit} className="add">
        <h2 className="dialog-title">{title}</h2>
        <Segmented<AddMode>
          label="Type d’ajout"
          value={mode}
          onChange={setMode}
          options={[
            { value: "torrent", label: "Torrent / magnet" },
            { value: "direct", label: "Fichier direct" },
          ]}
        />
        {mode === "torrent" ? (
          <>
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
          </>
        ) : (
          <div className="field">
            <label htmlFor="add-links">URLs de fichiers directs</label>
            <textarea
              id="add-links"
              rows={4}
              value={links}
              onChange={(e) => setLinks(e.target.value)}
              placeholder="https://exemple.com/fichier.mkv"
              spellCheck={false}
              autoFocus
            />
            <span className="hint">
              Un lien http(s) par ligne. Le fichier est téléchargé directement par le serveur.
              Pour un fichier .torrent, choisissez « Torrent / magnet ».
            </span>
          </div>
        )}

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
              {mode === "direct" && (
                <Switch
                  checked={viaAllDebrid}
                  onChange={setViaAllDebrid}
                  label="Déverrouiller via AllDebrid"
                  hint="Pour les liens d’hébergeurs (Mega, 1fichier…) nécessitant un débridage."
                />
              )}
              <Switch checked={paused} onChange={setPaused} label="Ajouter en pause" />
            </motion.div>
          )}
        </AnimatePresence>

        <div className="dialog-actions">
          <button type="button" className="btn btn-ghost" onClick={onClose}>
            Annuler
          </button>
          <button className="btn btn-primary" disabled={busy || !total}>
            {busy ? (
              <span className="spinner" />
            ) : mode === "direct" ? (
              total > 1 ? `Ajouter ${total} fichiers` : "Ajouter le fichier"
            ) : total > 1 ? (
              `Envoyer ${total} torrents`
            ) : (
              "Envoyer à AllDebrid"
            )}
          </button>
        </div>
      </form>
    </Dialog>
  );
}
