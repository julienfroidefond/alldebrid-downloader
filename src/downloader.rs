use crate::alldebrid::{AllDebrid, is_retryable_unlock_error};
use crate::downloads::Slot;
use crate::model::{FileStatus, Torrent, TorrentFile};
use crate::state::AppState;
use crate::torrent_store::TorrentHandle;
use futures_util::StreamExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

pub const CANCELLED_ERR: &str = "__cancelled__";
const MAX_DIRECT_REDIRECTS: usize = 5;
/// Nombre de tentatives consécutives *sans progression* avant abandon : le
/// compteur repart de zéro dès qu'une tentative a fait avancer le fichier.
const MAX_DOWNLOAD_RETRIES: u32 = 3;

#[cfg(test)]
const UNLOCK_RETRY_DELAY: Duration = Duration::from_millis(1);
#[cfg(not(test))]
const UNLOCK_RETRY_DELAY: Duration = Duration::from_secs(3);

#[cfg(test)]
const DOWNLOAD_RETRY_DELAY: Duration = Duration::from_millis(1);
#[cfg(not(test))]
const DOWNLOAD_RETRY_DELAY: Duration = Duration::from_secs(2);

/// Inactivité maximale du flux de données (aucun octet reçu) avant de
/// considérer la connexion figée : elle est alors coupée puis reprise.
#[cfg(test)]
const STALL_TIMEOUT: Duration = Duration::from_millis(500);
#[cfg(not(test))]
const STALL_TIMEOUT: Duration = Duration::from_secs(60);

/// Identifiant court d'un torrent, utilisé dans les noms de fichiers
/// temporaires (`.part`, staging d'extraction) pour qu'ils lui soient propres.
pub fn uid_tag(uid: &str) -> String {
    let tag: String = uid
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect::<String>()
        .to_ascii_lowercase();
    if tag.is_empty() { "0".to_string() } else { tag }
}

/// Fichier partiel propre au torrent : `<dest>.<uid court>.part`. Deux
/// torrents écrivant le même chemin relatif dans le même dossier n'écrivent
/// donc jamais dans le même fichier partiel.
pub fn part_path(dest: &Path, uid: &str) -> PathBuf {
    PathBuf::from(format!("{}.{}.part", dest.to_string_lossy(), uid_tag(uid)))
}

/// Ancien nom du fichier partiel (`<dest>.part`), repris s'il existe.
pub fn legacy_part_path(dest: &Path) -> PathBuf {
    PathBuf::from(format!("{}.part", dest.to_string_lossy()))
}

/// Message d'erreur d'entrée/sortie, explicite en cas de disque plein.
fn io_error_message(context: String, e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::StorageFull || e.raw_os_error() == Some(28) {
        format!("Espace disque insuffisant : {context} ({e})")
    } else {
        format!("{context} : {e}")
    }
}

fn existing_dest_message(file: &TorrentFile, dest: &Path, actual: u64) -> String {
    format!(
        "Le fichier {} existe déjà ({actual} octets, {} attendus) et n'a pas été écrasé : supprimez-le ou choisissez un autre dossier",
        dest.display(),
        if file.size > 0 {
            file.size.to_string()
        } else {
            "taille inconnue".to_string()
        }
    )
}

/// Déplace `part` vers `dest` sans jamais écraser un fichier existant : le
/// lien physique échoue si `dest` existe (opération atomique). Repli sur un
/// contrôle puis un renommage si le système de fichiers ne gère pas les liens.
async fn finalize_part(part: &Path, dest: &Path, file: &TorrentFile) -> Result<(), String> {
    match tokio::fs::hard_link(part, dest).await {
        Ok(()) => {
            tokio::fs::remove_file(part)
                .await
                .map_err(|e| io_error_message(format!("Nettoyage de {}", part.display()), &e))?;
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let actual = tokio::fs::metadata(dest)
                .await
                .map(|m| m.len())
                .unwrap_or(0);
            Err(existing_dest_message(file, dest, actual))
        }
        Err(_) => {
            if let Ok(meta) = tokio::fs::metadata(dest).await {
                return Err(existing_dest_message(file, dest, meta.len()));
            }
            tokio::fs::rename(part, dest).await.map_err(|e| {
                io_error_message(format!("Renommage impossible pour {}", file.name), &e)
            })
        }
    }
}

/// Lance le téléchargement dans le créneau réservé : le créneau est libéré
/// et le worker réveillé à la fin de la tâche (voir `Downloads`).
pub fn spawn_download(state: Arc<AppState>, slot: Slot<'_>, handle: TorrentHandle, token: String) {
    slot.start(move |cancel| run_download(state, handle, token, cancel));
}

/// Arrêt sur pause/suppression : les fichiers partiels sont conservés pour une
/// reprise ultérieure ; une extraction interrompue sera refaite.
async fn interrupt_torrent(state: &Arc<AppState>, h: &TorrentHandle) {
    state
        .torrents
        .update(h, |t| {
            t.interrupt();
            t.suspend_extraction();
        })
        .await;
}

async fn run_download(
    state: Arc<AppState>,
    h: TorrentHandle,
    token: String,
    cancel: CancellationToken,
) {
    let Some(t) = state.torrents.get(h.hash()).await else {
        return;
    };
    if t.uid != h.uid() {
        return;
    }
    let cfg = state.config.get().await;
    // Confinement des écritures : un torrent dont le dossier sort des racines
    // autorisées (configuration modifiée depuis l'ajout…) n'écrit rien.
    if !cfg.is_save_path_allowed(&t.save_path) {
        fail_torrent(
            &state,
            &h,
            crate::config::save_path_refused_message(&t.save_path),
        )
        .await;
        return;
    }
    let ad = state.alldebrid(token);
    let base_dir = PathBuf::from(if t.base_dir.is_empty() {
        &t.save_path
    } else {
        &t.base_dir
    });
    if let Err(e) = tokio::fs::create_dir_all(&base_dir).await {
        fail_torrent(
            &state,
            &h,
            io_error_message("Création du dossier de destination impossible".into(), &e),
        )
        .await;
        return;
    }
    // Staging d'une extraction interrompue (arrêt du serveur) : jamais réutilisé.
    crate::extract::remove_stale_staging(&base_dir, &t.uid).await;

    let selected_indices: Vec<usize> = t
        .files
        .iter()
        .enumerate()
        .filter(|(_, f)| f.selected)
        .map(|(i, _)| i)
        .collect();
    if selected_indices.is_empty() {
        fail_torrent(&state, &h, "Aucun fichier sélectionné".to_string()).await;
        return;
    }

    let parallelism = cfg.download_parallelism;
    let mut queue = selected_indices.into_iter();
    let mut set: tokio::task::JoinSet<(usize, Result<(), String>)> = tokio::task::JoinSet::new();
    let mut first_error: Option<String> = None;

    loop {
        while first_error.is_none() && !cancel.is_cancelled() && set.len() < parallelism {
            let Some(idx) = queue.next() else { break };
            let Some(tsnap) = state.torrents.get(h.hash()).await else {
                cancel.cancel();
                break;
            };
            if tsnap.uid != h.uid() {
                cancel.cancel();
                break;
            }
            let Some(file) = tsnap.files.get(idx).cloned() else {
                continue;
            };
            let state_c = state.clone();
            let h_c = h.clone();
            let ad_c = ad.clone();
            let cancel_c = cancel.clone();
            let base_c = base_dir.clone();
            set.spawn(async move {
                let res =
                    download_file_with_retry(&state_c, &h_c, &ad_c, &file, idx, &base_c, &cancel_c)
                        .await;
                (idx, res)
            });
        }
        if set.is_empty() {
            break;
        }
        match set.join_next().await {
            Some(Ok((_idx, Ok(())))) => {}
            Some(Ok((_idx, Err(e)))) => {
                if e != CANCELLED_ERR && first_error.is_none() {
                    first_error = Some(e);
                    cancel.cancel();
                }
            }
            Some(Err(join_err)) => {
                if first_error.is_none() {
                    first_error = Some(format!("Tâche de téléchargement interrompue : {join_err}"));
                    cancel.cancel();
                }
            }
            None => break,
        }
    }

    if cancel.is_cancelled() && first_error.is_none() {
        // Pause ou suppression : on conserve les fichiers .part pour reprendre plus tard.
        interrupt_torrent(&state, &h).await;
        return;
    }

    if let Some(err) = first_error {
        state.torrents.update(&h, |t| t.fail(err.clone())).await;
        state.log(
            "ERROR",
            format!("Téléchargement en erreur pour « {} » : {err}", t.name),
        );
        return;
    }

    // Tous les fichiers sélectionnés sont téléchargés : étapes post-téléchargement.
    match extract_downloaded_archives(&state, &h, &base_dir, &cancel).await {
        Ok(()) => {}
        Err(e) if e == CANCELLED_ERR => {
            interrupt_torrent(&state, &h).await;
            return;
        }
        Err(e) => {
            fail_torrent(&state, &h, e).await;
            return;
        }
    }
    if cancel.is_cancelled() {
        interrupt_torrent(&state, &h).await;
        return;
    }
    finish_download(&state, &h).await;
}

/// Étape post-téléchargement : extrait les archives téléchargées si le job le
/// demande, dans un sous-dossier dédié au job qui devient le `content_path`,
/// et remplace la liste des fichiers par le contenu extrait.
///
/// Ordre garantissant l'idempotence après une interruption : extraction,
/// persistance immédiate de la nouvelle liste de fichiers, puis seulement
/// suppression des archives.
async fn extract_downloaded_archives(
    state: &Arc<AppState>,
    h: &TorrentHandle,
    base_dir: &Path,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let Some(t) = state.torrents.get(h.hash()).await else {
        return Err(CANCELLED_ERR.to_string());
    };
    if t.uid != h.uid() {
        return Err(CANCELLED_ERR.to_string());
    }
    if !t.extract {
        return Ok(());
    }
    let archives: Vec<PathBuf> = t
        .files
        .iter()
        .filter(|file| file.selected)
        .filter_map(|file| crate::config::safe_join(base_dir, &file.rel_path))
        .filter(|path| crate::extract::is_archive(path))
        .collect();
    if archives.is_empty() {
        return Ok(());
    }
    if cancel.is_cancelled() {
        return Err(CANCELLED_ERR.to_string());
    }
    let mut job_dir = base_dir.join(crate::extract::job_dir_name(&t.name, &t.uid));
    if tokio::fs::metadata(&job_dir)
        .await
        .is_ok_and(|m| !m.is_dir())
    {
        // Un fichier porte déjà ce nom : sous-dossier suffixé par le torrent.
        let name = format!(
            "{}-{}",
            crate::extract::job_dir_name(&t.name, &t.uid),
            uid_tag(&t.uid)
        );
        job_dir = base_dir.join(name);
    }
    state.torrents.update(h, Torrent::start_extraction).await;
    let extracted = crate::extract::extract_archives(crate::extract::ExtractJob {
        base_dir,
        job_dir: &job_dir,
        archives: &archives,
        extensions: &t.extract_extensions,
        uid: &t.uid,
        cancel,
    })
    .await?;
    let files: Vec<TorrentFile> = extracted
        .iter()
        .filter_map(|file| {
            file.path
                .strip_prefix(base_dir)
                .ok()
                .map(|rel| TorrentFile {
                    name: rel.to_string_lossy().to_string(),
                    rel_path: rel.to_string_lossy().to_string(),
                    size: file.size,
                    selected: true,
                    downloaded: file.size,
                    status: FileStatus::Done,
                    ..Default::default()
                })
        })
        .collect();
    let content_path = job_dir.to_string_lossy().to_string();
    // Persistance immédiate : après un redémarrage, le torrent ne référence
    // plus des archives sur le point d'être supprimées.
    let applied = state
        .torrents
        .update(h, |cur| cur.replace_with_extracted(files, content_path))
        .await;
    if applied.is_none() {
        // Torrent supprimé pendant l'extraction : ne rien laisser derrière.
        for file in &extracted {
            let _ = tokio::fs::remove_file(&file.path).await;
        }
        let _ = tokio::fs::remove_dir(&job_dir).await;
        return Err(CANCELLED_ERR.to_string());
    }
    crate::extract::remove_archives(&archives).await
}

/// Clôture du job : terminé si tous les fichiers sélectionnés sont prêts,
/// sinon remis en file. Un torrent mis en pause entre-temps reste en pause
/// (il sera terminé à la reprise, sans retélécharger).
async fn finish_download(state: &Arc<AppState>, h: &TorrentHandle) {
    let Some(finished) = state
        .torrents
        .update(h, |t| {
            if !t.paused && t.all_selected_done() {
                t.complete();
                Some(t.clone())
            } else {
                t.interrupt();
                t.suspend_extraction();
                t.queue();
                None
            }
        })
        .await
    else {
        return;
    };
    if let Some(t) = &finished {
        state.stats.record_completion(t).await;
        state.log("INFO", format!("Téléchargement terminé : {}", t.name));
    }
}

async fn fail_torrent(state: &Arc<AppState>, h: &TorrentHandle, msg: String) {
    let Some(name) = state
        .torrents
        .update(h, |t| {
            t.fail(msg.clone());
            t.name.clone()
        })
        .await
    else {
        return;
    };
    state.log(
        "ERROR",
        format!("Téléchargement impossible pour « {name} » : {msg}"),
    );
}

/// Progression d'un fichier : mise à jour fréquente, persistée au prochain flush.
async fn report_file_progress(state: &Arc<AppState>, h: &TorrentHandle, idx: usize, written: u64) {
    state
        .torrents
        .update_deferred(h, |t| t.record_file_progress(idx, written))
        .await;
}

async fn set_file_state(
    state: &Arc<AppState>,
    h: &TorrentHandle,
    idx: usize,
    status: FileStatus,
    downloaded: u64,
) {
    state
        .torrents
        .update_deferred(h, |t| t.set_file_status(idx, status, downloaded))
        .await;
}

async fn unlock_with_retry(
    ad: &AllDebrid,
    link: &str,
    cancel: &CancellationToken,
) -> Result<String, String> {
    let mut attempt = 0u32;
    loop {
        let res = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(CANCELLED_ERR.to_string()),
            r = ad.unlock(link) => r,
        };
        match res {
            Ok(url) => return Ok(url),
            Err(e) => {
                attempt += 1;
                if attempt < 4 && is_retryable_unlock_error(&e.code) {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(CANCELLED_ERR.to_string()),
                        _ = tokio::time::sleep(UNLOCK_RETRY_DELAY * attempt) => {}
                    }
                } else {
                    return Err(e.to_string());
                }
            }
        }
    }
}

async fn send_direct_request(
    state: &Arc<AppState>,
    raw_url: &str,
    offset: u64,
    cancel: &CancellationToken,
) -> Result<reqwest::Response, String> {
    let mut current = url::Url::parse(raw_url).map_err(|e| format!("URL invalide : {e}"))?;
    let allow_private = state.private_url_fetch_allowed();
    for attempt in 0..=MAX_DIRECT_REDIRECTS {
        let (host, addrs) =
            crate::net_guard::resolve_public_target(&current, allow_private).await?;
        let mut builder = reqwest::Client::builder()
            .user_agent(format!(
                "alldebrid-downloader/{}",
                env!("CARGO_PKG_VERSION")
            ))
            // Certains hébergeurs annoncent une compression ou un flux HTTP/2
            // qu'ils interrompent avant la fin d'une grosse archive. Pour un
            // fichier binaire, on préfère un flux HTTP/1.1 brut et reprenable.
            .http1_only()
            .redirect(reqwest::redirect::Policy::none())
            // Pas de proxy système : il résoudrait l'hôte lui-même et
            // contournerait l'épinglage DNS anti-SSRF ci-dessous.
            .no_proxy()
            .connect_timeout(Duration::from_secs(10))
            // Délai d'inactivité par lecture (et non durée totale) : un gros
            // fichier peut prendre des heures tant que les octets arrivent.
            .read_timeout(STALL_TIMEOUT);
        if host.parse::<std::net::IpAddr>().is_err() {
            builder = builder.resolve_to_addrs(&host, &addrs);
        }
        let client = builder
            .build()
            .map_err(|e| format!("Client HTTP impossible : {e}"))?;
        let mut req = client
            .get(current.clone())
            .header(reqwest::header::ACCEPT, "*/*")
            .header(reqwest::header::ACCEPT_ENCODING, "identity");
        if offset > 0 {
            req = req.header(reqwest::header::RANGE, format!("bytes={offset}-"));
        }
        let resp = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(CANCELLED_ERR.to_string()),
            r = req.send() => r.map_err(|e| format!("Requête impossible : {e}"))?,
        };
        if resp.status().is_redirection() {
            if attempt == MAX_DIRECT_REDIRECTS {
                return Err("Trop de redirections".to_string());
            }
            let location = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| "Redirection sans en-tête Location".to_string())?;
            current = current
                .join(location)
                .map_err(|e| format!("Redirection invalide : {e}"))?;
            continue;
        }
        return Ok(resp);
    }
    Err("Trop de redirections".to_string())
}

#[allow(clippy::too_many_arguments)]
async fn download_file_with_retry(
    state: &Arc<AppState>,
    h: &TorrentHandle,
    ad: &AllDebrid,
    file: &TorrentFile,
    idx: usize,
    base_dir: &Path,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let mut attempt = 0;
    // Position la plus avancée atteinte : seule une avancée au-delà remet le
    // compteur de tentatives à zéro (un serveur qui ignore `Range` et repart
    // de zéro à chaque fois ne boucle donc pas indéfiniment).
    let mut best: u64 = 0;
    loop {
        let mut reached: u64 = 0;
        match download_file(state, h, ad, file, idx, base_dir, cancel, &mut reached).await {
            Ok(()) => return Ok(()),
            Err(error)
                if error != CANCELLED_ERR
                    && is_retryable_download_error(&error, &file.link_via) =>
            {
                if reached > best {
                    best = reached;
                    attempt = 0;
                }
                attempt += 1;
                if attempt >= MAX_DOWNLOAD_RETRIES {
                    return Err(error);
                }
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(CANCELLED_ERR.to_string()),
                    _ = tokio::time::sleep(DOWNLOAD_RETRY_DELAY * attempt) => {}
                }
            }
            Err(error) => return Err(error),
        }
    }
}

fn is_retryable_download_error(error: &str, link_via: &str) -> bool {
    error.starts_with("Requête impossible")
        || error.starts_with("Erreur réseau pendant le téléchargement")
        || error.starts_with("Réponse partielle incohérente")
        || error.starts_with("Taille inattendue")
        || error.starts_with("HTTP 5")
        || error.starts_with("HTTP 408 ")
        || error.starts_with("HTTP 429 ")
        // Lien AllDebrid expiré : un nouveau déverrouillage donne un lien neuf.
        || (link_via != "direct"
            && (error.starts_with("HTTP 403 ")
                || error.starts_with("HTTP 404 ")
                || error.starts_with("HTTP 410 ")))
}

/// Début de plage annoncé par `Content-Range: bytes <début>-<fin>/<total>`.
fn content_range_start(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let value = headers.get(reqwest::header::CONTENT_RANGE)?.to_str().ok()?;
    let range = value.trim().strip_prefix("bytes")?.trim_start();
    let (start, _) = range.split_once('-')?;
    start.trim().parse().ok()
}

#[allow(clippy::too_many_arguments)]
async fn download_file(
    state: &Arc<AppState>,
    h: &TorrentHandle,
    ad: &AllDebrid,
    file: &TorrentFile,
    idx: usize,
    base_dir: &Path,
    cancel: &CancellationToken,
    reached: &mut u64,
) -> Result<(), String> {
    if cancel.is_cancelled() {
        return Err(CANCELLED_ERR.to_string());
    }
    let dest = crate::config::safe_join(base_dir, &file.rel_path)
        .ok_or_else(|| format!("Chemin de fichier invalide : {}", file.rel_path))?;
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(|e| {
            io_error_message(
                format!("Création du dossier impossible pour {}", file.name),
                &e,
            )
        })?;
    }
    let part = part_path(&dest, h.uid());

    // Fichier final déjà présent : complet (même taille) il est repris tel
    // quel ; sinon il appartient à autre chose et n'est jamais écrasé.
    if let Ok(meta) = tokio::fs::metadata(&dest).await {
        if file.size > 0 && meta.is_file() && meta.len() == file.size {
            set_file_state(state, h, idx, FileStatus::Done, file.size).await;
            return Ok(());
        }
        return Err(existing_dest_message(file, &dest, meta.len()));
    }

    // Reprise d'un fichier partiel à l'ancien nom (versions précédentes).
    let legacy = legacy_part_path(&dest);
    if tokio::fs::metadata(&part).await.is_err() && tokio::fs::metadata(&legacy).await.is_ok() {
        let _ = tokio::fs::rename(&legacy, &part).await;
    }

    let mut offset = tokio::fs::metadata(&part)
        .await
        .map(|m| m.len())
        .unwrap_or(0);
    if file.size > 0 && offset > file.size {
        let _ = tokio::fs::remove_file(&part).await;
        offset = 0;
    }
    *reached = offset;
    if file.size > 0 && offset == file.size {
        finalize_part(&part, &dest, file).await?;
        set_file_state(state, h, idx, FileStatus::Done, file.size).await;
        return Ok(());
    }

    set_file_state(state, h, idx, FileStatus::Downloading, offset).await;

    let direct_url = if file.link_via == "direct" {
        file.link.clone()
    } else {
        unlock_with_retry(ad, &file.link, cancel)
            .await
            .map_err(|e| {
                if e == CANCELLED_ERR {
                    e
                } else {
                    format!("Déverrouillage impossible pour {} : {e}", file.name)
                }
            })?
    };

    let resp = if file.link_via == "direct" {
        send_direct_request(state, &direct_url, offset, cancel).await?
    } else {
        let mut req = state
            .http
            .get(&direct_url)
            .header(reqwest::header::ACCEPT, "*/*");
        if offset > 0 {
            req = req.header(reqwest::header::RANGE, format!("bytes={offset}-"));
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(CANCELLED_ERR.to_string()),
            r = req.send() => r.map_err(|e| format!("Requête impossible pour {} : {e}", file.name))?,
        }
    };
    let status = resp.status();

    let (append, start) = if offset > 0 && status == reqwest::StatusCode::PARTIAL_CONTENT {
        // La plage renvoyée doit commencer exactement où le fichier partiel
        // s'arrête ; sinon on repart de zéro plutôt que de corrompre le fichier.
        if content_range_start(resp.headers()) != Some(offset) {
            drop(resp);
            let _ = tokio::fs::remove_file(&part).await;
            return Err(format!(
                "Réponse partielle incohérente pour {} (Content-Range ne commence pas à l'octet {offset}) : reprise depuis le début",
                file.name
            ));
        }
        (true, offset)
    } else if status.is_success() {
        (false, 0)
    } else if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE
        && offset > 0
        && file.size > 0
        && offset >= file.size
    {
        finalize_part(&part, &dest, file).await?;
        set_file_state(state, h, idx, FileStatus::Done, file.size).await;
        return Ok(());
    } else {
        let hint = if file.link_via != "direct" && matches!(status.as_u16(), 403 | 404 | 410) {
            " (lien expiré ? nouveau déverrouillage)"
        } else {
            ""
        };
        return Err(format!(
            "HTTP {} lors du téléchargement de {}{hint}",
            status.as_u16(),
            file.name
        ));
    };

    let content_len = resp.content_length();
    let expected = if file.size > 0 {
        file.size
    } else if let Some(cl) = content_len {
        start + cl
    } else {
        0
    };
    if file.size == 0 && expected > 0 {
        state
            .torrents
            .update_deferred(h, |t| t.discover_file_size(idx, expected))
            .await;
    }

    let open_err = |e: std::io::Error| {
        io_error_message(format!("Ouverture de {} impossible", part.display()), &e)
    };
    let mut out = if append {
        tokio::fs::OpenOptions::new()
            .append(true)
            .open(&part)
            .await
            .map_err(open_err)?
    } else {
        tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&part)
            .await
            .map_err(open_err)?
    };

    let mut stream = resp.bytes_stream();
    let mut written = start;
    *reached = start;
    let mut last_report = Instant::now();
    loop {
        let next = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = out.flush().await;
                report_file_progress(state, h, idx, written).await;
                return Err(CANCELLED_ERR.to_string());
            }
            c = tokio::time::timeout(STALL_TIMEOUT, stream.next()) => match c {
                Ok(c) => c,
                Err(_) => {
                    // Connexion figée : on coupe et on reprendra avec Range.
                    let _ = out.flush().await;
                    report_file_progress(state, h, idx, written).await;
                    return Err(format!(
                        "Erreur réseau pendant le téléchargement de {} à l'octet {} : aucune donnée reçue depuis {} s",
                        file.name,
                        written,
                        STALL_TIMEOUT.as_secs_f32()
                    ));
                }
            },
        };
        match next {
            Some(Ok(chunk)) => {
                out.write_all(&chunk).await.map_err(|e| {
                    io_error_message(format!("Écriture impossible pour {}", file.name), &e)
                })?;
                written += chunk.len() as u64;
                *reached = written;
                if last_report.elapsed() >= Duration::from_millis(250) {
                    let _ = out.flush().await;
                    report_file_progress(state, h, idx, written).await;
                    last_report = Instant::now();
                }
            }
            Some(Err(e)) => {
                let _ = out.flush().await;
                report_file_progress(state, h, idx, written).await;
                return Err(format!(
                    "Erreur réseau pendant le téléchargement de {} à l'octet {} : {e}",
                    file.name, written
                ));
            }
            None => break,
        }
    }
    out.flush().await.map_err(|e| {
        io_error_message(
            format!("Finition d'écriture impossible pour {}", file.name),
            &e,
        )
    })?;
    drop(out);

    let final_size = tokio::fs::metadata(&part)
        .await
        .map(|m| m.len())
        .unwrap_or(written);
    if expected > 0 && final_size < expected {
        report_file_progress(state, h, idx, final_size).await;
        return Err(format!(
            "Téléchargement incomplet pour {} ({}/{} octets)",
            file.name, final_size, expected
        ));
    }
    if expected > 0 && final_size > expected {
        // Plus d'octets qu'annoncé : contenu douteux, on recommence de zéro.
        let _ = tokio::fs::remove_file(&part).await;
        report_file_progress(state, h, idx, 0).await;
        return Err(format!(
            "Taille inattendue pour {} ({final_size} octets reçus, {expected} attendus) : fichier recommencé",
            file.name
        ));
    }
    if expected == 0 {
        // Ni taille connue ni Content-Length : impossible de vérifier que le
        // flux s'est terminé proprement. Un fichier vide est refusé.
        if final_size == 0 {
            return Err(format!(
                "Téléchargement vide pour {} : taille inconnue et aucune donnée reçue",
                file.name
            ));
        }
        state.log(
            "WARN",
            format!(
                "Taille de {} inconnue (ni AllDebrid ni Content-Length) : {final_size} octets acceptés sans vérification de complétude",
                file.name
            ),
        );
    }
    finalize_part(&part, &dest, file).await?;
    set_file_state(state, h, idx, FileStatus::Done, final_size).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::model::{Availability, TorrentState};
    use crate::test_support::{MockAd, TestApp};
    use std::path::Path as StdPath;
    use uuid::Uuid;

    fn file(rel: &str, link: &str, size: u64, selected: bool) -> TorrentFile {
        TorrentFile {
            name: rel.to_string(),
            rel_path: rel.to_string(),
            size,
            link: link.to_string(),
            link_via: "alldebrid".to_string(),
            selected,
            downloaded: 0,
            status: if selected {
                FileStatus::Pending
            } else {
                FileStatus::Skipped
            },
            error: None,
        }
    }

    fn make_torrent(
        hash: &str,
        uid: &str,
        save_path: &StdPath,
        base_dir: &StdPath,
        content_path: &StdPath,
        files: Vec<TorrentFile>,
    ) -> Torrent {
        let total: u64 = files.iter().map(|f| f.size).sum();
        let selected: u64 = files.iter().filter(|f| f.selected).map(|f| f.size).sum();
        Torrent {
            uid: uid.to_string(),
            hash: hash.to_string(),
            name: "test-torrent".to_string(),
            ad_ready: true,
            files_fetched: true,
            save_path: save_path.to_string_lossy().to_string(),
            base_dir: base_dir.to_string_lossy().to_string(),
            content_path: content_path.to_string_lossy().to_string(),
            files,
            state: TorrentState::Downloading,
            availability: Availability::Available,
            size: selected,
            total_size: total,
            ..Default::default()
        }
    }

    async fn insert(app: &TestApp, t: Torrent) -> String {
        let hash = t.hash.clone();
        app.state.torrents.insert(t).await;
        hash
    }

    fn uid() -> String {
        Uuid::new_v4().to_string()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_download_single_file_completes() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        mock.with_inner(|s| {
            s.register_link("https://alldebrid.com/f/single", "single.mkv", 200000, b'S');
        });
        let save = app.dir.child("downloads");
        let u = uid();
        let t = make_torrent(
            &"1".repeat(40),
            &u,
            &save,
            &save,
            &save.join("single.mkv"),
            vec![file(
                "single.mkv",
                "https://alldebrid.com/f/single",
                200000,
                true,
            )],
        );
        let hash = insert(&app, t).await;
        run_download(
            app.state.clone(),
            TorrentHandle::new(hash.clone(), u),
            "test-token".into(),
            CancellationToken::new(),
        )
        .await;

        let t = app.state.torrents.get(&hash).await.unwrap();
        assert_eq!(t.state, TorrentState::Completed);
        assert_eq!(t.availability, Availability::Available);
        assert_eq!(t.downloaded, 200000);
        assert_eq!(t.size, 200000);
        assert!(t.completion_on.is_some());
        assert!(t.error.is_none());
        assert_eq!(t.dlspeed, 0);
        assert_eq!(t.files[0].status, FileStatus::Done);
        assert_eq!(t.files[0].downloaded, 200000);

        let dest = save.join("single.mkv");
        let data = tokio::fs::read(&dest).await.unwrap();
        assert_eq!(data.len(), 200000);
        assert!(data.iter().all(|b| *b == b'S'));
        assert!(!save.join("single.mkv.part").exists());
        assert!(!part_path(&dest, &t.uid).exists());
        let reqs = mock.with_inner(|s| s.download_requests.clone());
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].0, "single.mkv");
        assert_eq!(reqs[0].1, None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_download_multi_file_parallel_skips_unselected() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        mock.with_inner(|s| {
            s.register_link("https://alldebrid.com/f/ep1", "episode1.mkv", 150000, b'1');
            s.register_link("https://alldebrid.com/f/ep2", "episode2.mkv", 150000, b'2');
        });
        let save = app.dir.child("downloads");
        let show = save.join("Show");
        let u = uid();
        let t = make_torrent(
            &"2".repeat(40),
            &u,
            &save,
            &show,
            &show,
            vec![
                file("episode1.mkv", "https://alldebrid.com/f/ep1", 150000, true),
                file("episode2.mkv", "https://alldebrid.com/f/ep2", 150000, true),
                file("sample.txt", "https://alldebrid.com/f/sample", 5000, false),
            ],
        );
        let hash = insert(&app, t).await;
        run_download(
            app.state.clone(),
            TorrentHandle::new(hash.clone(), u),
            "test-token".into(),
            CancellationToken::new(),
        )
        .await;

        let t = app.state.torrents.get(&hash).await.unwrap();
        assert_eq!(t.state, TorrentState::Completed);
        assert_eq!(t.downloaded, 300000);
        assert_eq!(t.files[0].status, FileStatus::Done);
        assert_eq!(t.files[1].status, FileStatus::Done);
        assert_eq!(t.files[2].status, FileStatus::Skipped);
        let d1 = tokio::fs::read(show.join("episode1.mkv")).await.unwrap();
        let d2 = tokio::fs::read(show.join("episode2.mkv")).await.unwrap();
        assert!(d1.iter().all(|b| *b == b'1'));
        assert!(d2.iter().all(|b| *b == b'2'));
        assert!(!show.join("sample.txt").exists());
        assert_eq!(mock.with_inner(|s| s.download_requests.len()), 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_download_errors_unlock_http_and_incomplete() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let save = app.dir.child("downloads");

        // 1) Lien inconnu -> échec de déverrouillage
        let u1 = uid();
        let t1 = make_torrent(
            &"3".repeat(40),
            &u1,
            &save,
            &save,
            &save.join("missing.mkv"),
            vec![file(
                "missing.mkv",
                "https://alldebrid.com/f/unknown",
                1000,
                true,
            )],
        );
        let h1 = insert(&app, t1).await;
        run_download(
            app.state.clone(),
            TorrentHandle::new(h1.clone(), u1),
            "test-token".into(),
            CancellationToken::new(),
        )
        .await;
        let s1 = app.state.torrents.get(&h1).await.unwrap();
        assert_eq!(s1.state, TorrentState::Error);
        assert!(s1.error.unwrap().contains("Déverrouillage impossible"));
        assert_eq!(s1.availability, Availability::Available);
        assert_eq!(s1.files[0].status, FileStatus::Pending);
        assert!(!save.join("missing.mkv").exists());

        // 2) Erreur HTTP 500
        mock.with_inner(|s| {
            s.register_link("https://alldebrid.com/f/fail", "fail.mkv", 1000, b'F');
            s.links
                .get_mut("https://alldebrid.com/f/fail")
                .unwrap()
                .fail = true;
        });
        let u2 = uid();
        let t2 = make_torrent(
            &"4".repeat(40),
            &u2,
            &save,
            &save,
            &save.join("fail.mkv"),
            vec![file("fail.mkv", "https://alldebrid.com/f/fail", 1000, true)],
        );
        let h2 = insert(&app, t2).await;
        run_download(
            app.state.clone(),
            TorrentHandle::new(h2.clone(), u2),
            "test-token".into(),
            CancellationToken::new(),
        )
        .await;
        let s2 = app.state.torrents.get(&h2).await.unwrap();
        assert_eq!(s2.state, TorrentState::Error);
        assert!(s2.error.unwrap().contains("HTTP 500"));
        assert!(!save.join("fail.mkv.part").exists());

        // 3) Flux tronqué -> incomplete, le .part est conservé pour reprise
        mock.with_inner(|s| {
            s.register_link("https://alldebrid.com/f/trunc", "trunc.mkv", 200000, b'T');
            s.links
                .get_mut("https://alldebrid.com/f/trunc")
                .unwrap()
                .truncate = Some(100000);
        });
        let u3 = uid();
        let t3 = make_torrent(
            &"5".repeat(40),
            &u3,
            &save,
            &save,
            &save.join("trunc.mkv"),
            vec![file(
                "trunc.mkv",
                "https://alldebrid.com/f/trunc",
                200000,
                true,
            )],
        );
        let h3 = insert(&app, t3).await;
        run_download(
            app.state.clone(),
            TorrentHandle::new(h3.clone(), u3.clone()),
            "test-token".into(),
            CancellationToken::new(),
        )
        .await;
        let s3 = app.state.torrents.get(&h3).await.unwrap();
        assert_eq!(s3.state, TorrentState::Error);
        assert!(s3.error.unwrap().contains("incomplet"));
        assert_eq!(s3.downloaded, 100000);
        assert_eq!(s3.files[0].downloaded, 100000);
        // Le fichier partiel est propre au torrent (suffixe d'uid).
        let part_data = tokio::fs::read(part_path(&save.join("trunc.mkv"), &u3))
            .await
            .unwrap();
        assert_eq!(part_data.len(), 100000);
        assert!(!save.join("trunc.mkv").exists());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_download_resumes_from_part_with_range() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        mock.with_inner(|s| {
            s.register_link("https://alldebrid.com/f/resume", "resume.mkv", 200000, b'R');
        });
        let save = app.dir.child("downloads");
        tokio::fs::create_dir_all(&save).await.unwrap();
        tokio::fs::write(save.join("resume.mkv.part"), vec![b'R'; 100000])
            .await
            .unwrap();
        let u = uid();
        let t = make_torrent(
            &"6".repeat(40),
            &u,
            &save,
            &save,
            &save.join("resume.mkv"),
            vec![file(
                "resume.mkv",
                "https://alldebrid.com/f/resume",
                200000,
                true,
            )],
        );
        let hash = insert(&app, t).await;
        run_download(
            app.state.clone(),
            TorrentHandle::new(hash.clone(), u),
            "test-token".into(),
            CancellationToken::new(),
        )
        .await;

        let s = app.state.torrents.get(&hash).await.unwrap();
        assert_eq!(s.state, TorrentState::Completed);
        assert_eq!(s.files[0].downloaded, 200000);
        let reqs = mock.with_inner(|s| s.download_requests.clone());
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].1.as_deref(), Some("bytes=100000-"));
        let data = tokio::fs::read(save.join("resume.mkv")).await.unwrap();
        assert_eq!(data.len(), 200000);
        assert!(data.iter().all(|b| *b == b'R'));
        assert!(!save.join("resume.mkv.part").exists());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_download_skips_complete_file_and_renames_full_part() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let save = app.dir.child("downloads");
        tokio::fs::create_dir_all(&save).await.unwrap();
        tokio::fs::write(save.join("complete.mkv"), vec![b'C'; 1000])
            .await
            .unwrap();
        tokio::fs::write(save.join("fullpart.mkv.part"), vec![b'P'; 1000])
            .await
            .unwrap();

        let u1 = uid();
        let t1 = make_torrent(
            &"7".repeat(40),
            &u1,
            &save,
            &save,
            &save.join("complete.mkv"),
            vec![file(
                "complete.mkv",
                "https://alldebrid.com/f/not-registered",
                1000,
                true,
            )],
        );
        let h1 = insert(&app, t1).await;
        run_download(
            app.state.clone(),
            TorrentHandle::new(h1.clone(), u1),
            "test-token".into(),
            CancellationToken::new(),
        )
        .await;
        let s1 = app.state.torrents.get(&h1).await.unwrap();
        assert_eq!(s1.state, TorrentState::Completed);
        assert_eq!(s1.files[0].status, FileStatus::Done);

        let u2 = uid();
        let t2 = make_torrent(
            &"8".repeat(40),
            &u2,
            &save,
            &save,
            &save.join("fullpart.mkv"),
            vec![file(
                "fullpart.mkv",
                "https://alldebrid.com/f/not-registered",
                1000,
                true,
            )],
        );
        let h2 = insert(&app, t2).await;
        run_download(
            app.state.clone(),
            TorrentHandle::new(h2.clone(), u2),
            "test-token".into(),
            CancellationToken::new(),
        )
        .await;
        let s2 = app.state.torrents.get(&h2).await.unwrap();
        assert_eq!(s2.state, TorrentState::Completed);
        let data = tokio::fs::read(save.join("fullpart.mkv")).await.unwrap();
        assert_eq!(data, vec![b'P'; 1000]);
        assert!(!save.join("fullpart.mkv.part").exists());
        // Aucun appel de déverrouillage ni de téléchargement nécessaire.
        assert_eq!(mock.with_inner(|s| s.download_requests.len()), 0);
        assert_eq!(mock.with_inner(|s| s.unlock_calls), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_download_zero_size_file_uses_content_length() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        mock.with_inner(|s| {
            s.register_link("https://alldebrid.com/f/zero", "zero.mkv", 1234, b'Q');
        });
        let save = app.dir.child("downloads");
        let u = uid();
        let t = make_torrent(
            &"9".repeat(40),
            &u,
            &save,
            &save,
            &save.join("zero.mkv"),
            vec![file("zero.mkv", "https://alldebrid.com/f/zero", 0, true)],
        );
        let hash = insert(&app, t).await;
        run_download(
            app.state.clone(),
            TorrentHandle::new(hash.clone(), u),
            "test-token".into(),
            CancellationToken::new(),
        )
        .await;
        let s = app.state.torrents.get(&hash).await.unwrap();
        assert_eq!(s.state, TorrentState::Completed);
        assert_eq!(s.files[0].status, FileStatus::Done);
        assert_eq!(s.files[0].downloaded, 1234);
        assert_eq!(s.downloaded, 1234);
        assert_eq!(
            tokio::fs::metadata(save.join("zero.mkv"))
                .await
                .unwrap()
                .len(),
            1234
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn post_download_extraction_runs_only_for_archives() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        mock.with_inner(|s| {
            s.register_link("https://alldebrid.com/f/plain", "plain.mkv", 1000, b'M');
            s.register_link("https://alldebrid.com/f/pack", "pack.zip", 1000, b'Z');
        });
        let save = app.dir.child("downloads");

        // Extraction demandée mais aucune archive : le job se termine normalement.
        let u1 = uid();
        let mut t1 = make_torrent(
            &"c".repeat(40),
            &u1,
            &save,
            &save,
            &save.join("plain.mkv"),
            vec![file(
                "plain.mkv",
                "https://alldebrid.com/f/plain",
                1000,
                true,
            )],
        );
        t1.extract = true;
        let h1 = insert(&app, t1).await;
        run_download(
            app.state.clone(),
            TorrentHandle::new(h1.clone(), u1),
            "test-token".into(),
            CancellationToken::new(),
        )
        .await;
        let s1 = app.state.torrents.get(&h1).await.unwrap();
        assert_eq!(s1.state, TorrentState::Completed);
        assert_eq!(s1.files.len(), 1);
        assert_eq!(s1.files[0].rel_path, "plain.mkv");

        // Archive illisible : l'étape d'extraction échoue après le téléchargement.
        let u2 = uid();
        let mut t2 = make_torrent(
            &"d".repeat(40),
            &u2,
            &save,
            &save,
            &save.join("pack.zip"),
            vec![file("pack.zip", "https://alldebrid.com/f/pack", 1000, true)],
        );
        t2.extract = true;
        t2.extract_extensions = vec!["mkv".into()];
        let h2 = insert(&app, t2).await;
        run_download(
            app.state.clone(),
            TorrentHandle::new(h2.clone(), u2),
            "test-token".into(),
            CancellationToken::new(),
        )
        .await;
        let s2 = app.state.torrents.get(&h2).await.unwrap();
        assert_eq!(s2.state, TorrentState::Error);
        // Le statut d'extraction est remis à zéro : plus « extracting » à vie.
        assert_eq!(s2.ad_status, crate::model::EXTRACTION_FAILED_STATUS);
        assert!(!s2.is_extracting());
        assert!(s2.error.unwrap().contains("Extraction impossible"));
        assert_eq!(s2.files[0].status, FileStatus::Done);
        assert!(save.join("pack.zip").exists());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unlock_retries_retryable_errors_and_handles_cancellation() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        mock.with_inner(|s| {
            s.unlock_error = Some(("LINK_TOO_MANY_DOWNLOADS".into(), "too many".into()));
        });
        let ad = app.state.alldebrid("test-token");
        let cancel = CancellationToken::new();
        let err = unlock_with_retry(&ad, "https://alldebrid.com/f/x", &cancel)
            .await
            .unwrap_err();
        assert!(err.contains("LINK_TOO_MANY_DOWNLOADS"));
        assert_eq!(mock.with_inner(|s| s.unlock_calls), 4);

        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let err = unlock_with_retry(&ad, "https://alldebrid.com/f/x", &cancelled)
            .await
            .unwrap_err();
        assert_eq!(err, CANCELLED_ERR);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_download_cancelled_before_start_preserves_pending_state() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let save = app.dir.child("downloads");
        let u = uid();
        let mut t = make_torrent(
            &"a".repeat(40),
            &u,
            &save,
            &save,
            &save.join("paused.mkv"),
            vec![file(
                "paused.mkv",
                "https://alldebrid.com/f/paused",
                1000,
                true,
            )],
        );
        t.state = TorrentState::Paused;
        t.paused = true;
        let hash = insert(&app, t).await;
        let cancel = CancellationToken::new();
        cancel.cancel();
        run_download(
            app.state.clone(),
            TorrentHandle::new(hash.clone(), u),
            "test-token".into(),
            cancel,
        )
        .await;
        let s = app.state.torrents.get(&hash).await.unwrap();
        assert_eq!(s.state, TorrentState::Paused);
        assert!(s.paused);
        assert_eq!(s.files[0].status, FileStatus::Pending);
        assert_eq!(s.downloaded, 0);
        assert!(!save.join("paused.mkv").exists());
        assert_eq!(mock.with_inner(|s| s.download_requests.len()), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn spawn_download_runs_and_cleans_control_entry() {
        let mock = MockAd::start().await;
        // Le dossier du torrent doit rester dans les racines autorisées
        // (ici le dossier par défaut de l'application de test).
        let app = TestApp::with_config(&mock, Some(Config::default())).await;
        mock.with_inner(|s| {
            s.register_link("https://alldebrid.com/f/spawn", "spawn.mkv", 5000, b'W');
        });
        let save = app.dir.child("downloads");
        let u = uid();
        let t = make_torrent(
            &"b".repeat(40),
            &u,
            &save,
            &save,
            &save.join("spawn.mkv"),
            vec![file(
                "spawn.mkv",
                "https://alldebrid.com/f/spawn",
                5000,
                true,
            )],
        );
        let hash = insert(&app, t).await;
        let slot = app.state.downloads.reserve(&hash, 1).unwrap();
        spawn_download(
            app.state.clone(),
            slot,
            TorrentHandle::new(hash.clone(), u),
            "test-token".into(),
        );
        let mut done = false;
        for _ in 0..200 {
            let snapshot = app.state.torrents.get(&hash).await.unwrap();
            let finished = snapshot.state == TorrentState::Completed;
            let control_gone = !app.state.downloads.is_running(&hash);
            if finished && control_gone {
                done = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            done,
            "le téléchargement spawné aurait dû se terminer et nettoyer le contrôle"
        );
        let data = tokio::fs::read(save.join("spawn.mkv")).await.unwrap();
        assert_eq!(data.len(), 5000);
    }
}

#[cfg(test)]
mod robustness_tests {
    //! Scénarios issus de l'audit : flux figés, liens expirés, fichiers
    //! partiels partagés, extraction interrompue, confinement.
    use super::*;
    use crate::model::{Availability, TorrentState};
    use crate::test_support::{MockAd, TestApp};
    use uuid::Uuid;

    fn ad_file(rel: &str, link: &str, size: u64) -> TorrentFile {
        TorrentFile {
            name: rel.to_string(),
            rel_path: rel.to_string(),
            size,
            link: link.to_string(),
            link_via: "alldebrid".to_string(),
            selected: true,
            status: FileStatus::Pending,
            ..Default::default()
        }
    }

    fn torrent(save: &Path, files: Vec<TorrentFile>) -> Torrent {
        let size: u64 = files.iter().map(|f| f.size).sum();
        Torrent {
            uid: Uuid::new_v4().to_string(),
            hash: Uuid::new_v4().simple().to_string(),
            name: "robust".into(),
            ad_ready: true,
            files_fetched: true,
            save_path: save.to_string_lossy().to_string(),
            base_dir: save.to_string_lossy().to_string(),
            content_path: save.to_string_lossy().to_string(),
            state: TorrentState::Downloading,
            availability: Availability::Available,
            size,
            total_size: size,
            files,
            ..Default::default()
        }
    }

    async fn run(app: &TestApp, t: Torrent) -> Torrent {
        let h = TorrentHandle::of(&t);
        app.state.torrents.insert(t).await;
        run_download(
            app.state.clone(),
            h.clone(),
            "test-token".into(),
            CancellationToken::new(),
        )
        .await;
        app.state.torrents.get(h.hash()).await.unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stalled_stream_is_cut_and_resumed_while_progressing() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        // Chaque requête sert 100 000 octets puis se fige : 4 coupures pour
        // 400 000 octets. Avec un compteur jamais remis à zéro (3 essais), le
        // téléchargement échouait ; sans délai d'inactivité, il restait figé.
        mock.with_inner(|s| {
            s.register_link("https://alldebrid.com/f/stall", "stall.mkv", 400_000, b'S');
            s.links
                .get_mut("https://alldebrid.com/f/stall")
                .unwrap()
                .stall_after = Some(100_000);
        });
        let save = app.dir.child("downloads");
        let t = run(
            &app,
            torrent(
                &save,
                vec![ad_file(
                    "stall.mkv",
                    "https://alldebrid.com/f/stall",
                    400_000,
                )],
            ),
        )
        .await;
        assert_eq!(t.state, TorrentState::Completed, "{:?}", t.error);
        let data = tokio::fs::read(save.join("stall.mkv")).await.unwrap();
        assert_eq!(data.len(), 400_000);
        let ranges: Vec<_> =
            mock.with_inner(|s| s.download_requests.iter().map(|(_, r)| r.clone()).collect());
        assert_eq!(
            ranges,
            vec![
                None,
                Some("bytes=100000-".to_string()),
                Some("bytes=200000-".to_string()),
                Some("bytes=300000-".to_string()),
            ]
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn slow_direct_link_is_not_cut_by_a_total_timeout() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        // 10 morceaux espacés de 150 ms : ~1,5 s au total, bien plus que le
        // délai d'inactivité (500 ms en test) mais jamais inactif aussi longtemps.
        mock.with_inner(|s| {
            s.register_link("https://alldebrid.com/f/slow", "slow.bin", 100_000, b'D');
            s.links
                .get_mut("https://alldebrid.com/f/slow")
                .unwrap()
                .chunk_delay_ms = 150;
        });
        let url = mock.file_url("https://alldebrid.com/f/slow");
        let save = app.dir.child("downloads");
        let mut f = ad_file("slow.bin", &url, 100_000);
        f.link_via = "direct".into();
        let t = run(&app, torrent(&save, vec![f])).await;
        assert_eq!(t.state, TorrentState::Completed, "{:?}", t.error);
        assert_eq!(mock.with_inner(|s| s.download_requests.len()), 1);
        assert_eq!(mock.with_inner(|s| s.unlock_calls), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn same_rel_path_torrents_have_distinct_parts_and_never_overwrite() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        mock.with_inner(|s| {
            s.register_link("https://alldebrid.com/f/a", "a.mkv", 1000, b'A');
            s.links
                .get_mut("https://alldebrid.com/f/a")
                .unwrap()
                .truncate = Some(500);
            s.register_link("https://alldebrid.com/f/b", "b.mkv", 1000, b'B');
            s.register_link("https://alldebrid.com/f/c", "c.mkv", 2000, b'C');
        });
        let save = app.dir.child("downloads");
        let dest = save.join("same.mkv");

        // A s'arrête à mi-chemin et garde son fichier partiel.
        let a = torrent(
            &save,
            vec![ad_file("same.mkv", "https://alldebrid.com/f/a", 1000)],
        );
        let a_uid = a.uid.clone();
        let a = run(&app, a).await;
        assert_eq!(a.state, TorrentState::Error);
        let part_a = part_path(&dest, &a_uid);
        assert_eq!(tokio::fs::read(&part_a).await.unwrap(), vec![b'A'; 500]);

        // B (même chemin relatif) ne reprend pas le .part de A : contenu pur.
        let b = run(
            &app,
            torrent(
                &save,
                vec![ad_file("same.mkv", "https://alldebrid.com/f/b", 1000)],
            ),
        )
        .await;
        assert_eq!(b.state, TorrentState::Completed, "{:?}", b.error);
        assert_eq!(tokio::fs::read(&dest).await.unwrap(), vec![b'B'; 1000]);
        assert_eq!(tokio::fs::read(&part_a).await.unwrap(), vec![b'A'; 500]);

        // C (taille différente) refuse d'écraser le fichier de B.
        let c = run(
            &app,
            torrent(
                &save,
                vec![ad_file("same.mkv", "https://alldebrid.com/f/c", 2000)],
            ),
        )
        .await;
        assert_eq!(c.state, TorrentState::Error);
        assert!(c.error.unwrap().contains("n'a pas été écrasé"));
        assert_eq!(tokio::fs::read(&dest).await.unwrap(), vec![b'B'; 1000]);
        // Aucune requête de téléchargement pour C.
        let requested: Vec<_> =
            mock.with_inner(|s| s.download_requests.iter().map(|(n, _)| n.clone()).collect());
        assert!(!requested.contains(&"c.mkv".to_string()));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn finalize_part_never_replaces_an_existing_file() {
        let dir = crate::test_support::TempDir::new();
        let part = dir.child("x.mkv.abc.part");
        let dest = dir.child("x.mkv");
        tokio::fs::write(&part, b"new").await.unwrap();
        tokio::fs::write(&dest, b"other").await.unwrap();
        let f = ad_file("x.mkv", "l", 3);
        let err = finalize_part(&part, &dest, &f).await.unwrap_err();
        assert!(err.contains("n'a pas été écrasé"));
        assert_eq!(tokio::fs::read(&dest).await.unwrap(), b"other");
        tokio::fs::remove_file(&dest).await.unwrap();
        finalize_part(&part, &dest, &f).await.unwrap();
        assert_eq!(tokio::fs::read(&dest).await.unwrap(), b"new");
        assert!(!part.exists());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn expired_alldebrid_link_is_unlocked_again_but_direct_404_is_final() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        mock.with_inner(|s| {
            s.register_link("https://alldebrid.com/f/exp", "exp.mkv", 1000, b'E');
            s.expired.insert("exp.mkv".into(), (410, 1));
            s.register_link("https://alldebrid.com/f/gone", "gone.mkv", 1000, b'G');
            s.expired.insert("gone.mkv".into(), (404, 1));
        });
        let save = app.dir.child("downloads");
        let t = run(
            &app,
            torrent(
                &save,
                vec![ad_file("exp.mkv", "https://alldebrid.com/f/exp", 1000)],
            ),
        )
        .await;
        assert_eq!(t.state, TorrentState::Completed, "{:?}", t.error);
        assert_eq!(mock.with_inner(|s| s.unlock_calls), 2);

        let mut f = ad_file(
            "gone.mkv",
            &mock.file_url("https://alldebrid.com/f/gone"),
            1000,
        );
        f.link_via = "direct".into();
        let t = run(&app, torrent(&save, vec![f])).await;
        assert_eq!(t.state, TorrentState::Error);
        assert!(t.error.unwrap().contains("HTTP 404"));
        let gone_requests = mock.with_inner(|s| {
            s.download_requests
                .iter()
                .filter(|(n, _)| n == "gone.mkv")
                .count()
        });
        assert_eq!(gone_requests, 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn incoherent_content_range_restarts_from_zero() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        mock.with_inner(|s| {
            s.register_link("https://alldebrid.com/f/cr", "cr.mkv", 200_000, b'R');
            s.links
                .get_mut("https://alldebrid.com/f/cr")
                .unwrap()
                .bad_range = true;
        });
        let save = app.dir.child("downloads");
        tokio::fs::create_dir_all(&save).await.unwrap();
        let t = torrent(
            &save,
            vec![ad_file("cr.mkv", "https://alldebrid.com/f/cr", 200_000)],
        );
        // Fichier partiel existant : la reprise reçoit un 206 qui commence à 0.
        tokio::fs::write(part_path(&save.join("cr.mkv"), &t.uid), vec![b'R'; 50_000])
            .await
            .unwrap();
        let t = run(&app, t).await;
        assert_eq!(t.state, TorrentState::Completed, "{:?}", t.error);
        let data = tokio::fs::read(save.join("cr.mkv")).await.unwrap();
        assert_eq!(data.len(), 200_000);
        let ranges: Vec<_> =
            mock.with_inner(|s| s.download_requests.iter().map(|(_, r)| r.clone()).collect());
        assert_eq!(ranges, vec![Some("bytes=50000-".to_string()), None]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn oversized_body_is_rejected_and_unknown_size_is_logged() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        mock.with_inner(|s| {
            s.register_link("https://alldebrid.com/f/big", "big.mkv", 1000, b'X');
            s.register_link("https://alldebrid.com/f/nolen", "nolen.mkv", 30_000, b'N');
            s.links
                .get_mut("https://alldebrid.com/f/nolen")
                .unwrap()
                .no_length = true;
        });
        let save = app.dir.child("downloads");
        // AllDebrid annonce 600 octets, le serveur en envoie 1000.
        let t = run(
            &app,
            torrent(
                &save,
                vec![ad_file("big.mkv", "https://alldebrid.com/f/big", 600)],
            ),
        )
        .await;
        assert_eq!(t.state, TorrentState::Error);
        assert!(t.error.unwrap().contains("Taille inattendue"));
        assert!(!save.join("big.mkv").exists());

        // Taille inconnue et pas de Content-Length : accepté mais journalisé.
        let t = run(
            &app,
            torrent(
                &save,
                vec![ad_file("nolen.mkv", "https://alldebrid.com/f/nolen", 0)],
            ),
        )
        .await;
        assert_eq!(t.state, TorrentState::Completed, "{:?}", t.error);
        let warned = app
            .state
            .logs
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.message.contains("sans vérification de complétude"));
        assert!(warned);
    }

    #[test]
    fn disk_full_errors_are_explicit() {
        let e = std::io::Error::from_raw_os_error(28);
        assert!(
            io_error_message("Écriture impossible".into(), &e)
                .starts_with("Espace disque insuffisant")
        );
        let e = std::io::Error::other("boom");
        assert_eq!(io_error_message("X".into(), &e), "X : boom");
    }

    #[test]
    fn content_range_start_parsing() {
        let mut h = reqwest::header::HeaderMap::new();
        assert_eq!(content_range_start(&h), None);
        h.insert(
            reqwest::header::CONTENT_RANGE,
            "bytes 100-199/200".parse().unwrap(),
        );
        assert_eq!(content_range_start(&h), Some(100));
        h.insert(
            reqwest::header::CONTENT_RANGE,
            "bytes */200".parse().unwrap(),
        );
        assert_eq!(content_range_start(&h), None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn save_path_outside_allowed_roots_writes_nothing() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let outside = app.dir.child("elsewhere");
        let t = run(
            &app,
            torrent(
                &outside,
                vec![ad_file("x.mkv", "https://alldebrid.com/f/x", 10)],
            ),
        )
        .await;
        assert_eq!(t.state, TorrentState::Error);
        assert!(t.error.unwrap().contains("refusé"));
        assert!(!outside.exists());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn paused_torrent_is_not_completed() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let save = app.dir.child("downloads");
        let mut f = ad_file("done.mkv", "l", 10);
        f.status = FileStatus::Done;
        let mut t = torrent(&save, vec![f]);
        t.paused = true;
        let h = TorrentHandle::of(&t);
        app.state.torrents.insert(t).await;
        finish_download(&app.state, &h).await;
        let t = app.state.torrents.get(h.hash()).await.unwrap();
        assert_eq!(t.state, TorrentState::Paused);
        assert!(t.completion_on.is_none());
    }

    /// Torrent dont l'unique fichier (une archive tar déjà téléchargée) doit
    /// être extrait. Renvoie le torrent et le chemin de l'archive.
    fn archive_torrent(app: &TestApp, archive_name: &str) -> (Torrent, PathBuf) {
        let save = app.dir.child("downloads");
        std::fs::create_dir_all(&save).unwrap();
        let archive = save.join(archive_name);
        crate::extract::tests::make_tar(app.dir.path(), &archive, &[("game.nsp", b"NSPDATA")]);
        let size = std::fs::metadata(&archive).unwrap().len();
        let mut t = torrent(
            &save,
            vec![ad_file(archive_name, "https://alldebrid.com/f/none", size)],
        );
        t.name = archive_name.into();
        t.content_path = archive.to_string_lossy().to_string();
        t.extract = true;
        t.extract_extensions = vec!["nsp".into()];
        (t, archive)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn extraction_goes_to_a_dedicated_job_folder_and_cleans_stale_staging() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let (t, archive) = archive_torrent(&app, "Jeu.tar");
        let save = app.dir.child("downloads");
        // Staging orphelin d'une extraction interrompue par un redémarrage.
        let stale = save.join(format!("{}old", crate::extract::staging_prefix(&t.uid)));
        std::fs::create_dir_all(stale.join("x")).unwrap();
        let t = run(&app, t).await;
        assert_eq!(t.state, TorrentState::Completed, "{:?}", t.error);
        let job = save.join("Jeu");
        assert_eq!(t.content_path, job.to_string_lossy());
        assert_ne!(t.content_path, t.save_path);
        assert_eq!(t.files.len(), 1);
        assert_eq!(t.files[0].rel_path, "Jeu/game.nsp");
        assert_eq!(std::fs::read(job.join("game.nsp")).unwrap(), b"NSPDATA");
        assert!(!archive.exists());
        assert!(!stale.exists());
        assert_eq!(t.ad_status, crate::model::EXTRACTION_DONE_STATUS);
        assert!(!t.is_extracting());
    }

    async fn wait_extracting(app: &TestApp, hash: &str) {
        for _ in 0..400 {
            if app
                .state
                .torrents
                .get(hash)
                .await
                .is_some_and(|t| t.is_extracting())
            {
                // Laisser l'extracteur démarrer.
                tokio::time::sleep(Duration::from_millis(100)).await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("l'extraction n'a jamais démarré");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pause_during_extraction_keeps_torrent_paused_and_resumable() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let (t, archive) = archive_torrent(&app, "Lent.slowtest.tar");
        let h = TorrentHandle::of(&t);
        app.state.torrents.insert(t).await;
        let cancel = CancellationToken::new();
        let task = tokio::spawn(run_download(
            app.state.clone(),
            h.clone(),
            "test-token".into(),
            cancel.clone(),
        ));
        wait_extracting(&app, h.hash()).await;
        // Pause : même séquence que `pause_torrents`.
        cancel.cancel();
        app.state.torrents.update(&h, Torrent::pause).await;
        tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("l'extracteur aurait dû être interrompu")
            .unwrap();
        let t = app.state.torrents.get(h.hash()).await.unwrap();
        assert_eq!(t.state, TorrentState::Paused);
        assert!(t.paused);
        assert!(t.completion_on.is_none());
        assert!(!t.is_extracting());
        assert_eq!(t.ad_status, crate::model::EXTRACTION_PENDING_STATUS);
        // Rien n'a été déplacé ni supprimé : la reprise refera l'extraction.
        assert!(archive.exists());
        assert!(!app.dir.child("downloads/Lent").exists());
        assert_eq!(t.files[0].rel_path, "Lent.slowtest.tar");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn delete_during_extraction_waits_for_the_task_and_leaves_nothing() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let (t, archive) = archive_torrent(&app, "Suppr.slowtest.tar");
        let h = TorrentHandle::of(&t);
        app.state.torrents.insert(t).await;
        let slot = app.state.downloads.reserve(h.hash(), 1).unwrap();
        spawn_download(app.state.clone(), slot, h.clone(), "test-token".into());
        wait_extracting(&app, h.hash()).await;
        crate::ops::delete_torrents(&app.state, &[h.hash().to_string()], true).await;
        // La suppression a attendu la fin réelle de la tâche.
        assert!(!app.state.downloads.is_running(h.hash()));
        assert!(!archive.exists());
        let save = app.dir.child("downloads");
        assert!(!save.join("Suppr").exists());
        let leftovers: Vec<_> = std::fs::read_dir(&save)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }
}

#[cfg(test)]
mod security_tests {
    use super::*;
    use crate::model::{Availability, TorrentState};
    use crate::test_support::{MockAd, TestApp};
    use uuid::Uuid;

    async fn try_path(app: &TestApp, rel_path: &str) -> Torrent {
        let save = app.dir.child("downloads");
        let uid = Uuid::new_v4().to_string();
        let hash = Uuid::new_v4().simple().to_string();
        let t = Torrent {
            uid: uid.clone(),
            hash: hash.clone(),
            name: "evil".into(),
            ad_ready: true,
            files_fetched: true,
            save_path: save.to_string_lossy().to_string(),
            base_dir: save.to_string_lossy().to_string(),
            content_path: save.to_string_lossy().to_string(),
            size: 10,
            total_size: 10,
            state: TorrentState::Downloading,
            availability: Availability::Available,
            files: vec![TorrentFile {
                name: rel_path.to_string(),
                rel_path: rel_path.to_string(),
                size: 10,
                link: "https://alldebrid.com/f/evil".to_string(),
                link_via: "alldebrid".to_string(),
                selected: true,
                downloaded: 0,
                status: FileStatus::Pending,
                error: None,
            }],
            ..Default::default()
        };
        app.state.torrents.insert(t).await;
        run_download(
            app.state.clone(),
            TorrentHandle::new(hash.clone(), uid),
            "test-token".into(),
            CancellationToken::new(),
        )
        .await;
        app.state.torrents.get(&hash).await.unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_download_rejects_path_traversal_and_absolute_paths() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let outside = app.dir.child("escape.mkv");

        let t = try_path(&app, "../escape.mkv").await;
        assert_eq!(t.state, TorrentState::Error);
        assert!(t.error.unwrap().contains("Chemin de fichier invalide"));
        assert!(!outside.exists());

        let abs = app
            .dir
            .child("abs-escape.mkv")
            .to_string_lossy()
            .to_string();
        let t = try_path(&app, &abs).await;
        assert_eq!(t.state, TorrentState::Error);
        assert!(t.error.unwrap().contains("Chemin de fichier invalide"));
        assert!(!app.dir.child("abs-escape.mkv").exists());
        // Aucun déverrouillage/téléchargement n'a été tenté.
        assert_eq!(mock.with_inner(|s| s.download_requests.len()), 0);
        assert_eq!(mock.with_inner(|s| s.unlock_calls), 0);
    }
}
