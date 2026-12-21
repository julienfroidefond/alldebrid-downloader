use super::add::{apply_upload_success, magnet_from_hash, upload_error_message};
use crate::model::Torrent;
use crate::state::AppState;
use crate::torrent_store::TorrentHandle;
use std::path::PathBuf;
use std::sync::Arc;

/// Supprime du disque les fichiers d'un torrent : uniquement les fichiers
/// listés (et leurs `.part`), les dossiers de staging d'extraction propres au
/// torrent, puis les dossiers devenus vides en remontant jusqu'au
/// `save_path` (exclu). Un dossier partagé avec d'autres torrents (ou
/// contenant des fichiers étrangers) n'est jamais supprimé.
pub(crate) async fn delete_torrent_files(t: &Torrent) {
    if t.save_path.trim().is_empty() {
        return;
    }
    let save = crate::config::clean_path(&PathBuf::from(&t.save_path));
    let base = crate::config::clean_path(&PathBuf::from(if t.base_dir.is_empty() {
        &t.save_path
    } else {
        &t.base_dir
    }));
    // Sécurité : ne supprimer que sous le dossier de destination du torrent.
    let inside = |p: &std::path::Path| p != save && p.starts_with(&save);
    let mut dirs: std::collections::BTreeSet<PathBuf> = std::collections::BTreeSet::new();
    for f in &t.files {
        if f.rel_path.is_empty() {
            continue;
        }
        let Some(joined) = crate::config::safe_join(&base, &f.rel_path) else {
            continue;
        };
        let p = crate::config::clean_path(&joined);
        if !inside(&p) {
            continue;
        }
        let _ = tokio::fs::remove_file(&p).await;
        let _ = tokio::fs::remove_file(crate::downloader::part_path(&p, &t.uid)).await;
        let _ = tokio::fs::remove_file(crate::downloader::legacy_part_path(&p)).await;
        if let Some(parent) = p.parent() {
            dirs.insert(parent.to_path_buf());
        }
    }
    if inside(&base) {
        dirs.insert(base.clone());
    }
    if base.starts_with(&save) {
        crate::extract::remove_stale_staging(&base, &t.uid).await;
    }
    let content = crate::config::clean_path(&PathBuf::from(&t.content_path));
    if inside(&content) {
        if content.is_file() {
            let _ = tokio::fs::remove_file(&content).await;
            if let Some(parent) = content.parent() {
                dirs.insert(parent.to_path_buf());
            }
        } else if content.is_dir() {
            dirs.insert(content);
        }
    }
    // Les plus profonds d'abord ; `remove_dir` échoue sur un dossier non vide.
    let mut ordered: Vec<PathBuf> = dirs.into_iter().collect();
    ordered.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for dir in ordered {
        let mut current = dir;
        while inside(&current) {
            if tokio::fs::remove_dir(&current).await.is_err() {
                break;
            }
            if !current.pop() {
                break;
            }
        }
    }
}

/// Délai maximal d'attente de la fin des tâches annulées avant de supprimer
/// leurs fichiers.
const CANCEL_WAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

pub async fn delete_torrents(state: &Arc<AppState>, hashes: &[String], delete_files: bool) {
    let targets = resolve_hashes(state, hashes).await;
    let removed = state.torrents.remove_many(&targets).await;
    let removed_hashes: Vec<String> = removed.iter().map(|t| t.hash.clone()).collect();
    let freed_ad_slot = removed.iter().any(|t| t.alldebrid_id.is_some());
    // Attendre la fin réelle des tâches annulées : sinon elles pourraient
    // encore écrire (ou déplacer un extrait) après la suppression des fichiers.
    if !state
        .downloads
        .cancel_and_wait(&removed_hashes, CANCEL_WAIT_TIMEOUT)
        .await
    {
        state.log(
            "WARN",
            "Un téléchargement annulé ne s'est pas arrêté à temps ; suppression des fichiers quand même",
        );
    }
    let token = state
        .config
        .read(|c| c.alldebrid_token.trim().to_string())
        .await;
    for t in removed {
        if let Some(id) = t.alldebrid_id
            && !token.is_empty()
        {
            let ad = state.alldebrid(token.clone());
            let state2 = state.clone();
            let hash = t.hash.clone();
            tokio::spawn(async move {
                if let Err(e) = ad.magnet_delete(id).await {
                    state2.log(
                        "WARN",
                        format!("Suppression AllDebrid impossible pour {hash} : {e}"),
                    );
                }
            });
        }
        if delete_files {
            delete_torrent_files(&t).await;
        }
        state.log(
            "INFO",
            format!(
                "Torrent supprimé : {} ({})",
                t.name,
                if delete_files {
                    "fichiers supprimés"
                } else {
                    "fichiers conservés"
                }
            ),
        );
    }
    if freed_ad_slot {
        let pending: Vec<String> = state
            .torrents
            .read(|ts| {
                ts.filter(|t| {
                    t.ad_upload_pending && t.alldebrid_id.is_none() && t.next_retry_at.is_some()
                })
                .map(|t| t.hash.clone())
                .collect()
            })
            .await;
        if !pending.is_empty() {
            state
                .torrents
                .update_many(&pending, |t| {
                    t.next_retry_at = None;
                    true
                })
                .await;
        }
    }
}

/// Hashes visés par une opération groupée (`all` désigne tous les torrents).
pub async fn resolve_hashes(state: &Arc<AppState>, hashes: &[String]) -> Vec<String> {
    if hashes.iter().any(|h| h.trim().eq_ignore_ascii_case("all")) {
        state.torrents.hashes().await
    } else {
        hashes
            .iter()
            .map(|h| h.trim().to_lowercase())
            .filter(|h| !h.is_empty())
            .collect()
    }
}

/// Catégorie inconnue passée à [`set_category`].
#[derive(Debug, PartialEq, Eq)]
pub struct UnknownCategory;

/// Affecte une catégorie aux torrents désignés (`all` accepté). Comme
/// qBittorrent, la catégorie doit exister ; la chaîne vide retire la catégorie.
pub async fn set_category(
    state: &Arc<AppState>,
    hashes: &[String],
    category: &str,
) -> Result<(), UnknownCategory> {
    let category = category.trim();
    if !category.is_empty()
        && !state
            .config
            .read(|cfg| cfg.categories.contains_key(category))
            .await
    {
        return Err(UnknownCategory);
    }
    let list = resolve_hashes(state, hashes).await;
    state
        .torrents
        .update_many(&list, |t| {
            if t.category == category {
                return false;
            }
            t.category = category.to_string();
            true
        })
        .await;
    Ok(())
}

pub async fn pause_torrents(state: &Arc<AppState>, hashes: &[String]) {
    let list = resolve_hashes(state, hashes).await;
    // La pause est appliquée d'abord : le planificateur (`can_start` exige
    // `!paused`) ne peut plus redémarrer le torrent entre l'interruption et la
    // mise en pause. La tâche interrompue libère elle-même son créneau.
    let changed = state.torrents.update_many(&list, Torrent::pause).await;
    state.downloads.interrupt_many(&list);
    if changed {
        state.log("INFO", "Torrent(s) mis en pause");
    }
}

pub async fn resume_torrents(state: &Arc<AppState>, hashes: &[String]) {
    let list = resolve_hashes(state, hashes).await;
    if state.torrents.update_many(&list, Torrent::resume).await {
        state.log("INFO", "Torrent(s) repris");
    }
}

/// Relance manuelle (bouton « Réessayer ») d'un torrent en erreur.
pub async fn retry_torrent(state: &Arc<AppState>, raw_hash: &str) -> Result<(), String> {
    retry(state, raw_hash, false).await
}

/// Relance automatique d'un torrent indisponible (compte dans le plafond d'auto-retry).
pub async fn auto_retry_torrent(state: &Arc<AppState>, raw_hash: &str) -> Result<(), String> {
    retry(state, raw_hash, true).await
}

async fn retry(state: &Arc<AppState>, raw_hash: &str, auto: bool) -> Result<(), String> {
    let hash = raw_hash.trim().to_lowercase();
    let not_found = || "Torrent introuvable".to_string();
    let handle = state.torrents.handle(&hash).await.ok_or_else(not_found)?;
    // Réservation atomique : l'état Error et l'absence d'autre relance sont
    // vérifiés sous le verrou du registre (bouton et auto-retry concurrents).
    let t = state
        .torrents
        .update_deferred(&handle, |t| t.begin_retry(auto).map(|()| t.clone()))
        .await
        .ok_or_else(not_found)??;
    let result = run_retry(state, &handle, &t).await;
    // Un nouvel envoi peut changer le hash : la libération suit l'instance (uid).
    let current_hash = result.as_deref().unwrap_or(&hash).to_string();
    if let Some(h) = state.torrents.handle(&current_hash).await
        && h.uid() == handle.uid()
    {
        state.torrents.update_deferred(&h, Torrent::end_retry).await;
    }
    result.map(|_| ())
}

/// Relance par escalade : téléchargement local, puis listage des fichiers,
/// puis relance du magnet chez AllDebrid, puis nouvel envoi du magnet.
/// Renvoie le hash courant du torrent.
async fn run_retry(
    state: &Arc<AppState>,
    handle: &TorrentHandle,
    t: &Torrent,
) -> Result<String, String> {
    // Liens AllDebrid morts : relancer le téléchargement local réutiliserait
    // les mêmes liens ; on remonte vers le magnet quand il est connu.
    let debrid_links_dead =
        t.failed_on_debrid_links() && (t.alldebrid_id.is_some() || t.magnet.is_some());

    // Erreur côté téléchargement local : on relance simplement la file.
    if t.ad_ready && t.files_fetched && !debrid_links_dead {
        state.torrents.update(handle, Torrent::retry_download).await;
        state.log(
            "INFO",
            format!("Nouvelle tentative de téléchargement : {}", t.name),
        );
        return Ok(t.hash.clone());
    }

    if t.ad_ready && !t.files_fetched {
        state
            .torrents
            .update(handle, Torrent::retry_file_listing)
            .await;
        return Ok(t.hash.clone());
    }

    let token = state
        .config
        .read(|c| c.alldebrid_token.trim().to_string())
        .await;
    if token.is_empty() {
        return Err("Clé API AllDebrid non configurée".to_string());
    }
    let ad = state.alldebrid(token);
    if debrid_links_dead {
        state.log(
            "WARN",
            format!(
                "Liens AllDebrid refusés pour « {} » : relance du magnet",
                t.name
            ),
        );
    }

    if let Some(id) = t.alldebrid_id {
        let restart_result = ad.magnet_restart(id).await;
        let restart_ok = match &restart_result {
            Ok(()) => true,
            // Déjà prêt ou en cours : on laisse le poller retrouver l'état.
            Err(e) if e.code == "MAGNET_PROCESSING" => true,
            // Magnet expiré/supprimé côté AllDebrid : on tentera un nouvel upload.
            Err(e) if e.code == "MAGNET_INVALID_ID" => false,
            Err(e) => return Err(format!("AllDebrid : {e}")),
        };
        if restart_ok {
            state
                .torrents
                .update(handle, Torrent::restart_on_debrid)
                .await;
            state.log(
                "INFO",
                format!("Relance du magnet sur AllDebrid : {}", t.name),
            );
            return Ok(t.hash.clone());
        }
        state.log(
            "WARN",
            format!(
                "Magnet expiré ou supprimé chez AllDebrid, nouvel envoi : {}",
                t.name
            ),
        );
    }

    // Pas d'ID AllDebrid valide : nouvel envoi du magnet (reconstruit depuis
    // l'info-hash pour un torrent ajouté par fichier .torrent).
    let Some(magnet) = t
        .magnet
        .clone()
        .or_else(|| magnet_from_hash(&t.hash, &t.name))
    else {
        return Err("Impossible de relancer : lien magnet absent".to_string());
    };
    reupload(state, handle, &ad, &magnet).await
}

/// Nouvel envoi du magnet en mettant à jour l'entrée existante : la date
/// d'ajout, le compteur de relances et la disponibilité sont conservés. En cas
/// d'échec (même transitoire, ex. trop de magnets actifs), le torrent reste en
/// erreur avec sa disponibilité : un torrent indisponible reste éligible à
/// l'auto-retry.
async fn reupload(
    state: &Arc<AppState>,
    handle: &TorrentHandle,
    ad: &crate::alldebrid::AllDebrid,
    magnet: &str,
) -> Result<String, String> {
    match ad.upload_magnet(magnet).await {
        Ok(uploaded) => {
            let applied = state
                .torrents
                .update(handle, |t| {
                    t.restart_on_debrid();
                    apply_upload_success(t, &uploaded);
                    (t.hash.clone(), t.name.clone())
                })
                .await;
            let Some((hash, name)) = applied else {
                // Supprimé pendant l'envoi : on retire le magnet orphelin.
                let _ = ad.magnet_delete(uploaded.id).await;
                return Err("Torrent introuvable".to_string());
            };
            state.log(
                "INFO",
                format!("Torrent renvoyé à AllDebrid : {name} (id {})", uploaded.id),
            );
            Ok(hash)
        }
        Err(e) => {
            let msg = upload_error_message(&e);
            state
                .torrents
                .update(handle, |t| t.error = Some(msg.clone()))
                .await;
            state.log("ERROR", format!("Nouvel envoi impossible : {msg}"));
            Err(msg)
        }
    }
}
