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
mod tests;

#[cfg(test)]
mod robustness_tests;

#[cfg(test)]
mod security_tests;
