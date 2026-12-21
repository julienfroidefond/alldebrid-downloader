use crate::alldebrid::{AllDebrid, is_retryable_unlock_error};
use crate::model::{Availability, FileStatus, TorrentFile, TorrentState, now};
use crate::state::AppState;
use futures_util::StreamExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub const CANCELLED_ERR: &str = "__cancelled__";
const MAX_DIRECT_REDIRECTS: usize = 5;
const MAX_DOWNLOAD_RETRIES: u32 = 3;

#[cfg(test)]
const UNLOCK_RETRY_DELAY: Duration = Duration::from_millis(1);
#[cfg(not(test))]
const UNLOCK_RETRY_DELAY: Duration = Duration::from_secs(3);

#[cfg(test)]
const DOWNLOAD_RETRY_DELAY: Duration = Duration::from_millis(1);
#[cfg(not(test))]
const DOWNLOAD_RETRY_DELAY: Duration = Duration::from_secs(2);

pub fn spawn_download(
    state: Arc<AppState>,
    hash: String,
    uid: String,
    token: String,
    control_id: Uuid,
    cancel: CancellationToken,
) {
    tokio::spawn(async move {
        run_download(state.clone(), hash.clone(), uid, token, cancel).await;
        {
            let mut controls = state.controls.lock().unwrap();
            if let Some(c) = controls.get(&hash)
                && c.id == control_id
            {
                controls.remove(&hash);
            }
        }
        state.notify_worker();
    });
}

async fn run_download(
    state: Arc<AppState>,
    hash: String,
    uid: String,
    token: String,
    cancel: CancellationToken,
) {
    let Some(t) = state.snapshot(&hash).await else {
        return;
    };
    if t.uid != uid {
        return;
    }
    let cfg = state.config.read().await.clone();
    let ad = state.alldebrid(token);
    let base_dir = PathBuf::from(if t.base_dir.is_empty() {
        &t.save_path
    } else {
        &t.base_dir
    });
    if let Err(e) = tokio::fs::create_dir_all(&base_dir).await {
        fail_torrent(
            &state,
            &hash,
            &uid,
            format!("Création du dossier de destination impossible : {e}"),
        )
        .await;
        return;
    }

    let selected_indices: Vec<usize> = t
        .files
        .iter()
        .enumerate()
        .filter(|(_, f)| f.selected)
        .map(|(i, _)| i)
        .collect();
    if selected_indices.is_empty() {
        fail_torrent(&state, &hash, &uid, "Aucun fichier sélectionné".to_string()).await;
        return;
    }

    let parallelism = cfg.download_parallelism.clamp(1, 8);
    let mut queue = selected_indices.into_iter();
    let mut set: tokio::task::JoinSet<(usize, Result<(), String>)> = tokio::task::JoinSet::new();
    let mut first_error: Option<String> = None;

    loop {
        while first_error.is_none() && !cancel.is_cancelled() && set.len() < parallelism {
            let Some(idx) = queue.next() else { break };
            let Some(tsnap) = state.snapshot(&hash).await else {
                cancel.cancel();
                break;
            };
            if tsnap.uid != uid {
                cancel.cancel();
                break;
            }
            let Some(file) = tsnap.files.get(idx).cloned() else {
                continue;
            };
            let state_c = state.clone();
            let hash_c = hash.clone();
            let uid_c = uid.clone();
            let ad_c = ad.clone();
            let cancel_c = cancel.clone();
            let base_c = base_dir.clone();
            set.spawn(async move {
                let res = download_file_with_retry(
                    &state_c, &hash_c, &uid_c, &ad_c, &file, idx, &base_c, &cancel_c,
                )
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

    let name = t.name.clone();

    if cancel.is_cancelled() && first_error.is_none() {
        // Pause ou suppression : on conserve les fichiers .part pour reprendre plus tard.
        let mut map = state.torrents.write().await;
        if let Some(t) = map.get_mut(&hash)
            && t.uid == uid
        {
            t.dlspeed = 0;
            t.recompute_downloaded();
            for f in t.files.iter_mut() {
                if f.status == FileStatus::Downloading {
                    f.status = FileStatus::Pending;
                }
            }
        }
        drop(map);
        state.save().await;
        return;
    }

    if let Some(err) = first_error {
        {
            let mut map = state.torrents.write().await;
            if let Some(t) = map.get_mut(&hash)
                && t.uid == uid
            {
                t.state = TorrentState::Error;
                t.error = Some(err.clone());
                t.dlspeed = 0;
                t.recompute_downloaded();
                for f in t.files.iter_mut() {
                    if f.status == FileStatus::Downloading {
                        f.status = FileStatus::Pending;
                    }
                }
            }
        }
        state.log(
            "ERROR",
            format!("Téléchargement en erreur pour « {name} » : {err}"),
        );
        state.save().await;
        return;
    }

    if t.extract {
        let archives: Vec<PathBuf> = t
            .files
            .iter()
            .filter(|file| file.selected)
            .filter_map(|file| crate::config::safe_join(&base_dir, &file.rel_path))
            .filter(|path| crate::extract::is_archive(path))
            .collect();
        if !archives.is_empty() {
            {
                let mut map = state.torrents.write().await;
                if let Some(current) = map.get_mut(&hash)
                    && current.uid == uid
                {
                    current.ad_status = "Extraction des archives…".to_string();
                    current.state = TorrentState::Downloading;
                }
            }
            state.save().await;
            match crate::extract::extract_archives(&base_dir, &archives, &t.extract_extensions)
                .await
            {
                Ok(extracted) => {
                    let mut map = state.torrents.write().await;
                    if let Some(current) = map.get_mut(&hash)
                        && current.uid == uid
                    {
                        current.files = extracted
                            .iter()
                            .filter_map(|file| {
                                file.path
                                    .strip_prefix(&base_dir)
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
                        current.size = extracted.iter().map(|file| file.size).sum();
                        current.total_size = current.size;
                        current.content_path = base_dir.to_string_lossy().to_string();
                    }
                }
                Err(error) => {
                    fail_torrent(&state, &hash, &uid, error).await;
                    return;
                }
            }
        }
    }

    let Some(t) = state.snapshot(&hash).await else {
        return;
    };
    if t.uid != uid {
        return;
    }
    let name = t.name.clone();
    let mut all_done = false;
    let mut finished: Option<crate::model::Torrent> = None;
    {
        let mut map = state.torrents.write().await;
        if let Some(t) = map.get_mut(&hash)
            && t.uid == uid
        {
            t.recompute_downloaded();
            all_done = t
                .files
                .iter()
                .filter(|f| f.selected)
                .all(|f| f.status == FileStatus::Done);
            if all_done {
                let selected_size: u64 =
                    t.files.iter().filter(|f| f.selected).map(|f| f.size).sum();
                if selected_size > 0 {
                    t.size = selected_size;
                    t.downloaded = selected_size;
                }
                t.state = TorrentState::Completed;
                t.availability = Availability::Available;
                t.completion_on = Some(now());
                t.error = None;
                t.dlspeed = 0;
                t.last_activity = now();
                finished = Some(t.clone());
            } else if !t.paused {
                t.state = TorrentState::Queued;
            }
        }
    }
    state.rid.fetch_add(1, Ordering::Relaxed);
    if let Some(t) = &finished {
        state.stats.record_completion(t).await;
    }
    if all_done {
        state.log("INFO", format!("Téléchargement terminé : {name}"));
    }
    state.notify_worker();
    state.save().await;
}

async fn fail_torrent(state: &Arc<AppState>, hash: &str, uid: &str, msg: String) {
    let name;
    {
        let mut map = state.torrents.write().await;
        if let Some(t) = map.get_mut(hash) {
            if t.uid != uid {
                return;
            }
            t.state = TorrentState::Error;
            t.error = Some(msg.clone());
            t.dlspeed = 0;
            name = t.name.clone();
        } else {
            return;
        }
    }
    state.log(
        "ERROR",
        format!("Téléchargement impossible pour « {name} » : {msg}"),
    );
    state.save().await;
}

async fn report_file_progress(
    state: &Arc<AppState>,
    hash: &str,
    uid: &str,
    idx: usize,
    written: u64,
) {
    let mut map = state.torrents.write().await;
    if let Some(t) = map.get_mut(hash) {
        if t.uid != uid {
            return;
        }
        if let Some(f) = t.files.get_mut(idx) {
            f.downloaded = written;
            let _ = f;
        }
        t.recompute_downloaded();
        t.last_activity = now();
    }
}

async fn set_file_state(
    state: &Arc<AppState>,
    hash: &str,
    uid: &str,
    idx: usize,
    status: FileStatus,
    downloaded: u64,
) {
    let mut map = state.torrents.write().await;
    if let Some(t) = map.get_mut(hash) {
        if t.uid != uid {
            return;
        }
        if let Some(f) = t.files.get_mut(idx) {
            f.status = status;
            if downloaded > 0 || status == FileStatus::Done {
                f.downloaded = downloaded;
            }
            f.error = None;
        }
        t.recompute_downloaded();
        t.last_activity = now();
    }
}

async fn set_file_size(state: &Arc<AppState>, hash: &str, uid: &str, idx: usize, size: u64) {
    let mut map = state.torrents.write().await;
    let Some(t) = map.get_mut(hash) else {
        return;
    };
    if t.uid != uid {
        return;
    }
    let Some(file) = t.files.get_mut(idx) else {
        return;
    };
    if file.size == 0 {
        file.size = size;
        t.total_size = t.files.iter().map(|item| item.size).sum();
        t.size = t
            .files
            .iter()
            .filter(|item| item.selected)
            .map(|item| item.size)
            .sum();
    }
}

async fn unlock_with_retry(
    ad: &AllDebrid,
    link: &str,
    cancel: &CancellationToken,
) -> Result<String, String> {
    let mut attempt = 0u32;
    loop {
        let res = tokio::select! {
            _ = cancel.cancelled() => return Err(CANCELLED_ERR.to_string()),
            r = ad.unlock(link) => r,
        };
        match res {
            Ok(url) => return Ok(url),
            Err(e) => {
                attempt += 1;
                if attempt < 4 && is_retryable_unlock_error(&e.code) {
                    tokio::select! {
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
    let allow_private = state.allow_private_url_fetch.load(Ordering::Relaxed);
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
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30));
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
    hash: &str,
    uid: &str,
    ad: &AllDebrid,
    file: &TorrentFile,
    idx: usize,
    base_dir: &Path,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let mut attempt = 0;
    loop {
        match download_file(state, hash, uid, ad, file, idx, base_dir, cancel).await {
            Ok(()) => return Ok(()),
            Err(error) if error != CANCELLED_ERR && is_retryable_download_error(&error) => {
                attempt += 1;
                if attempt >= MAX_DOWNLOAD_RETRIES {
                    return Err(error);
                }
                tokio::select! {
                    _ = cancel.cancelled() => return Err(CANCELLED_ERR.to_string()),
                    _ = tokio::time::sleep(DOWNLOAD_RETRY_DELAY * attempt) => {}
                }
            }
            Err(error) => return Err(error),
        }
    }
}

fn is_retryable_download_error(error: &str) -> bool {
    error.starts_with("Requête impossible")
        || error.starts_with("Erreur réseau pendant le téléchargement")
        || error.starts_with("HTTP 5")
        || error.starts_with("HTTP 408 ")
        || error.starts_with("HTTP 429 ")
}

#[allow(clippy::too_many_arguments)]
async fn download_file(
    state: &Arc<AppState>,
    hash: &str,
    uid: &str,
    ad: &AllDebrid,
    file: &TorrentFile,
    idx: usize,
    base_dir: &Path,
    cancel: &CancellationToken,
) -> Result<(), String> {
    if cancel.is_cancelled() {
        return Err(CANCELLED_ERR.to_string());
    }
    let dest = crate::config::safe_join(base_dir, &file.rel_path)
        .ok_or_else(|| format!("Chemin de fichier invalide : {}", file.rel_path))?;
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("Création du dossier impossible pour {} : {e}", file.name))?;
    }
    let part = PathBuf::from(format!("{}.part", dest.to_string_lossy()));

    if file.size > 0
        && let Ok(meta) = tokio::fs::metadata(&dest).await
        && meta.len() == file.size
    {
        set_file_state(state, hash, uid, idx, FileStatus::Done, file.size).await;
        return Ok(());
    }

    let mut offset = tokio::fs::metadata(&part)
        .await
        .map(|m| m.len())
        .unwrap_or(0);
    if file.size > 0 && offset > file.size {
        let _ = tokio::fs::remove_file(&part).await;
        offset = 0;
    }
    if file.size > 0 && offset == file.size {
        let _ = tokio::fs::rename(&part, &dest).await;
        set_file_state(state, hash, uid, idx, FileStatus::Done, file.size).await;
        return Ok(());
    }

    set_file_state(state, hash, uid, idx, FileStatus::Downloading, offset).await;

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
            _ = cancel.cancelled() => return Err(CANCELLED_ERR.to_string()),
            r = req.send() => r.map_err(|e| format!("Requête impossible pour {} : {e}", file.name))?,
        }
    };
    let status = resp.status();

    let (append, start) = if offset > 0 && status == reqwest::StatusCode::PARTIAL_CONTENT {
        (true, offset)
    } else if status.is_success() {
        (false, 0)
    } else if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE
        && offset > 0
        && file.size > 0
        && offset >= file.size
    {
        let _ = tokio::fs::rename(&part, &dest).await;
        set_file_state(state, hash, uid, idx, FileStatus::Done, file.size).await;
        return Ok(());
    } else {
        return Err(format!(
            "HTTP {} lors du téléchargement de {}",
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
        set_file_size(state, hash, uid, idx, expected).await;
    }

    let mut out = if append {
        tokio::fs::OpenOptions::new()
            .append(true)
            .open(&part)
            .await
            .map_err(|e| format!("Ouverture de {} impossible : {e}", part.display()))?
    } else {
        tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&part)
            .await
            .map_err(|e| format!("Ouverture de {} impossible : {e}", part.display()))?
    };

    let mut stream = resp.bytes_stream();
    let mut written = start;
    let mut last_report = Instant::now();
    loop {
        let next = tokio::select! {
            _ = cancel.cancelled() => {
                let _ = out.flush().await;
                report_file_progress(state, hash, uid, idx, written).await;
                return Err(CANCELLED_ERR.to_string());
            }
            c = stream.next() => c,
        };
        match next {
            Some(Ok(chunk)) => {
                out.write_all(&chunk)
                    .await
                    .map_err(|e| format!("Écriture impossible pour {} : {e}", file.name))?;
                written += chunk.len() as u64;
                if last_report.elapsed() >= Duration::from_millis(250) {
                    let _ = out.flush().await;
                    report_file_progress(state, hash, uid, idx, written).await;
                    last_report = Instant::now();
                }
            }
            Some(Err(e)) => {
                let _ = out.flush().await;
                report_file_progress(state, hash, uid, idx, written).await;
                return Err(format!(
                    "Erreur réseau pendant le téléchargement de {} à l'octet {} : {e}",
                    file.name, written
                ));
            }
            None => break,
        }
    }
    out.flush()
        .await
        .map_err(|e| format!("Finition d'écriture impossible pour {} : {e}", file.name))?;
    drop(out);

    let final_size = tokio::fs::metadata(&part)
        .await
        .map(|m| m.len())
        .unwrap_or(written);
    if expected > 0 && final_size < expected {
        report_file_progress(state, hash, uid, idx, final_size).await;
        return Err(format!(
            "Téléchargement incomplet pour {} ({}/{} octets)",
            file.name, final_size, expected
        ));
    }
    tokio::fs::rename(&part, &dest)
        .await
        .map_err(|e| format!("Renommage impossible pour {} : {e}", file.name))?;
    set_file_state(state, hash, uid, idx, FileStatus::Done, final_size).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::model::Torrent;
    use crate::state::DownloadControl;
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
        app.state.torrents.write().await.insert(hash.clone(), t);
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
            hash.clone(),
            u,
            "test-token".into(),
            CancellationToken::new(),
        )
        .await;

        let t = app.state.snapshot(&hash).await.unwrap();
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
            hash.clone(),
            u,
            "test-token".into(),
            CancellationToken::new(),
        )
        .await;

        let t = app.state.snapshot(&hash).await.unwrap();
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
            h1.clone(),
            u1,
            "test-token".into(),
            CancellationToken::new(),
        )
        .await;
        let s1 = app.state.snapshot(&h1).await.unwrap();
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
            h2.clone(),
            u2,
            "test-token".into(),
            CancellationToken::new(),
        )
        .await;
        let s2 = app.state.snapshot(&h2).await.unwrap();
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
            h3.clone(),
            u3,
            "test-token".into(),
            CancellationToken::new(),
        )
        .await;
        let s3 = app.state.snapshot(&h3).await.unwrap();
        assert_eq!(s3.state, TorrentState::Error);
        assert!(s3.error.unwrap().contains("incomplet"));
        assert_eq!(s3.downloaded, 100000);
        assert_eq!(s3.files[0].downloaded, 100000);
        let part_data = tokio::fs::read(save.join("trunc.mkv.part")).await.unwrap();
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
            hash.clone(),
            u,
            "test-token".into(),
            CancellationToken::new(),
        )
        .await;

        let s = app.state.snapshot(&hash).await.unwrap();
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
            h1.clone(),
            u1,
            "test-token".into(),
            CancellationToken::new(),
        )
        .await;
        let s1 = app.state.snapshot(&h1).await.unwrap();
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
            h2.clone(),
            u2,
            "test-token".into(),
            CancellationToken::new(),
        )
        .await;
        let s2 = app.state.snapshot(&h2).await.unwrap();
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
            hash.clone(),
            u,
            "test-token".into(),
            CancellationToken::new(),
        )
        .await;
        let s = app.state.snapshot(&hash).await.unwrap();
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
            hash.clone(),
            u,
            "test-token".into(),
            cancel,
        )
        .await;
        let s = app.state.snapshot(&hash).await.unwrap();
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
        let mut cfg = Config::default();
        cfg.default_save_path = "/tmp/ignored-by-test".into();
        let app = TestApp::with_config(&mock, Some(cfg)).await;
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
        let control_id = Uuid::new_v4();
        let cancel = CancellationToken::new();
        app.state.controls.lock().unwrap().insert(
            hash.clone(),
            DownloadControl {
                id: control_id,
                cancel: cancel.clone(),
            },
        );
        spawn_download(
            app.state.clone(),
            hash.clone(),
            u,
            "test-token".into(),
            control_id,
            cancel,
        );
        let mut done = false;
        for _ in 0..200 {
            let snapshot = app.state.snapshot(&hash).await.unwrap();
            let finished = snapshot.state == TorrentState::Completed;
            let control_gone = !app.state.controls.lock().unwrap().contains_key(&hash);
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
mod security_tests {
    use super::*;
    use crate::model::Torrent;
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
        app.state.torrents.write().await.insert(hash.clone(), t);
        run_download(
            app.state.clone(),
            hash.clone(),
            uid,
            "test-token".into(),
            CancellationToken::new(),
        )
        .await;
        app.state.snapshot(&hash).await.unwrap()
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
