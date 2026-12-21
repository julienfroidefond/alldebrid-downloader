import { useEffect, useState } from "react";
import type { Notify, Torrent } from "../../types";
import { plural, postForm } from "../../lib";
import { Dialog, Switch } from "../ui";

export type Confirm = { kind: "delete"; torrent: Torrent } | { kind: "clear"; hashes: string[] } | null;

export function ConfirmDialog({
  confirm,
  onClose,
  onDone,
  onToast,
}: {
  confirm: Confirm;
  onClose: () => void;
  onDone: () => void;
  onToast: Notify;
}) {
  const [files, setFiles] = useState(false);
  const [busy, setBusy] = useState(false);
  useEffect(() => setFiles(false), [confirm]);
  async function run() {
    if (!confirm) return;
    setBusy(true);
    try {
      const hashes = confirm.kind === "delete" ? [confirm.torrent.hash] : confirm.hashes;
      await postForm("/api/v2/torrents/delete", {
        hashes: hashes.join("|"),
        deleteFiles: String(confirm.kind === "delete" && files),
      });
      onToast(
        confirm.kind === "delete"
          ? files
            ? "Supprimé avec ses fichiers"
            : "Supprimé de la liste"
          : `${plural(hashes.length, "téléchargement retiré", "téléchargements retirés")} de la liste`,
      );
      onDone();
    } catch (e: any) {
      onToast(e.message || "Suppression impossible", "error");
    } finally {
      setBusy(false);
    }
  }
  return (
    <Dialog open={!!confirm} onClose={onClose} title="Confirmer la suppression">
      {confirm?.kind === "delete" && (
        <>
          <h2 className="dialog-title">Supprimer ce téléchargement ?</h2>
          <p className="dialog-text">
            <strong className="break">{confirm.torrent.name}</strong> sera retiré de la liste et d’AllDebrid.
          </p>
          {confirm.torrent.state !== "fetching" && (
            <Switch checked={files} onChange={setFiles} label="Supprimer aussi les fichiers sur le disque" hint="Action définitive." />
          )}
        </>
      )}
      {confirm?.kind === "clear" && (
        <>
          <h2 className="dialog-title">Retirer {plural(confirm.hashes.length, "téléchargement terminé", "téléchargements terminés")} ?</h2>
          <p className="dialog-text">Les fichiers restent sur le disque et l’historique des statistiques est conservé.</p>
        </>
      )}
      <div className="dialog-actions">
        <button className="btn btn-ghost" onClick={onClose}>
          Annuler
        </button>
        <button className={`btn ${files ? "btn-danger" : "btn-primary"}`} onClick={run} disabled={busy}>
          {busy ? <span className="spinner" /> : confirm?.kind === "clear" ? "Retirer" : files ? "Supprimer avec les fichiers" : "Supprimer"}
        </button>
      </div>
    </Dialog>
  );
}
