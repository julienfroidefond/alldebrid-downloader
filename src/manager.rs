use crate::alldebrid::{AdMagnetStatus, magnet_error_message};
use crate::downloader::spawn_download;
use crate::files_plan::{apply_file_selection, flatten_ad_files, plan_paths};
use crate::model::{Availability, Torrent, TorrentState, now};
use crate::ops::retry_torrent;
use crate::state::{AppState, DownloadControl};
use crate::torrent_store::TorrentHandle;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub async fn refresh_alldebrid_user(state: &Arc<AppState>) {
    let token = state
        .config
        .read(|c| c.alldebrid_token.trim().to_string())
        .await;
    if token.is_empty() {
        state.ad_account.clear_user();
        return;
    }
    let ad = state.alldebrid(token);
    match ad.user().await {
        Ok(user) => {
            state.log(
                "INFO",
                format!(
                    "Connecté à AllDebrid : {}{}",
                    user.username,
                    if user.is_premium {
                        " (premium)"
                    } else {
                        " (non premium)"
                    }
                ),
            );
            state.ad_account.set_user(Ok(user));
        }
        Err(e) => {
            let msg = e.to_string();
            state.log("WARN", format!("Connexion AllDebrid impossible : {msg}"));
            state.ad_account.set_user(Err(msg));
        }
    }
}

pub async fn manager_loop(state: Arc<AppState>) {
    let mut last_tick = Instant::now();
    let mut last_ad_poll = Instant::now() - Duration::from_secs(3600);
    let mut last_save = Instant::now();
    let mut last_retry_scan = Instant::now() - Duration::from_secs(3600);
    let mut last_stats_sample = Instant::now() - Duration::from_secs(60);
    let mut last_downloaded: HashMap<String, u64> = HashMap::new();

    loop {
        let poll_interval = state.config.read(|c| c.ad_poll_interval_secs).await;
        if last_ad_poll.elapsed() >= Duration::from_secs(poll_interval) {
            poll_ad(&state).await;
            fetch_pending_files(&state).await;
            last_ad_poll = Instant::now();
        }
        if last_retry_scan.elapsed() >= Duration::from_secs(30) {
            auto_retry(&state).await;
            last_retry_scan = Instant::now();
        }
        schedule(&state).await;
        let now_inst = Instant::now();
        let dt = now_inst.duration_since(last_tick).as_secs_f64().max(0.1);
        last_tick = now_inst;
        update_speeds(&state, dt, &mut last_downloaded).await;
        if last_save.elapsed() >= Duration::from_secs(2) {
            state.torrents.flush().await;
            last_save = Instant::now();
        }
        if last_stats_sample.elapsed() >= Duration::from_secs(10) {
            state.record_stats_sample().await;
            last_stats_sample = Instant::now();
        }
        tokio::select! {
            _ = state.notify.notified() => {}
            _ = tokio::time::sleep(Duration::from_millis(1000)) => {}
        }
    }
}

async fn poll_ad(state: &Arc<AppState>) {
    let token = state
        .config
        .read(|c| c.alldebrid_token.trim().to_string())
        .await;
    if token.is_empty() {
        return;
    }
    let targets: Vec<Torrent> = state
        .torrents
        .read(|ts| {
            ts.filter(|t| {
                t.alldebrid_id.is_some()
                    && !t.ad_ready
                    && matches!(
                        t.state,
                        TorrentState::Fetching
                            | TorrentState::Queued
                            | TorrentState::Paused
                            | TorrentState::Downloading
                    )
            })
            .cloned()
            .collect()
        })
        .await;
    if targets.is_empty() {
        return;
    }
    let ad = state.alldebrid(token);
    let statuses = match ad.magnet_status_all().await {
        Ok(list) => {
            state.ad_account.clear_error();
            list
        }
        Err(e) => {
            state.log_once_ad_error(&e.to_string());
            return;
        }
    };
    let by_id: HashMap<u64, AdMagnetStatus> = statuses.into_iter().map(|s| (s.id, s)).collect();
    for target in targets {
        let Some(id) = target.alldebrid_id else {
            continue;
        };
        let h = TorrentHandle::of(&target);
        if let Some(st) = by_id.get(&id) {
            apply_status(state, &h, st).await;
            continue;
        }
        // Fallback : requête individuelle pour éviter un faux négatif.
        match ad.magnet_status(id).await {
            Ok(Some(st)) => {
                apply_status(state, &h, &st).await;
                state.ad_account.clear_error();
            }
            Ok(None) => {
                mark_missing_tick(state, &h).await;
            }
            Err(e) => {
                if e.code == "MAGNET_INVALID_ID" {
                    mark_missing_tick(state, &h).await;
                } else {
                    state.log_once_ad_error(&e.to_string());
                }
            }
        }
    }
}

async fn mark_missing_tick(state: &Arc<AppState>, h: &TorrentHandle) {
    let became_unavailable = state
        .torrents
        .update(h, |t| t.missing_tick().then(|| t.name.clone()))
        .await
        .flatten();
    if let Some(name) = became_unavailable {
        state.log(
            "WARN",
            format!("Torrent introuvable chez AllDebrid : « {name} » (expiré ou supprimé)"),
        );
        state.notify_worker();
    }
}

async fn apply_status(state: &Arc<AppState>, h: &TorrentHandle, st: &AdMagnetStatus) {
    let cfg = state.config.get().await;
    let code = st.status_code.unwrap_or(0);
    let status_str = st.status.clone().unwrap_or_default();

    let outcome = state
        .torrents
        .update_deferred(h, |t| {
            t.missing_ticks = 0;
            if let Some(fname) = st.filename.as_deref() {
                let fname = fname.trim();
                if !fname.is_empty() && !fname.eq_ignore_ascii_case("noname") {
                    t.name = fname.to_string();
                }
            }
            if let Some(sz) = st.size
                && sz > 0
                && t.files.is_empty()
            {
                t.total_size = sz;
            }
            if let Some(d) = st.downloaded {
                t.ad_downloaded = d;
            }
            if let Some(sp) = st.download_speed {
                t.ad_speed = sp;
            }
            if let Some(seed) = st.seeders {
                t.seeders = Some(seed);
            }
            t.ad_status = if status_str.trim().is_empty() {
                format!("Code {code}")
            } else {
                status_str.clone()
            };
            t.ad_status_code = code;

            match code {
                4 => {
                    let log_ready = t.debrid_ready().then(|| t.name.clone());
                    (log_ready, None)
                }
                0..=3 => {
                    t.debrid_downloading();
                    (None, None)
                }
                _ => {
                    let unavailable = matches!(code, 7 | 11 | 14 | 15);
                    let msg = magnet_error_message(code, status_str.trim());
                    let retry_at = cfg
                        .auto_retry_unavailable
                        .then(|| now() + cfg.auto_retry_interval_secs as i64);
                    t.debrid_failed(msg.clone(), unavailable, retry_at);
                    (None, Some((t.name.clone(), msg)))
                }
            }
        })
        .await;
    let Some((log_ready, log_error)) = outcome else {
        return;
    };

    if let Some(name) = log_ready {
        state.log(
            "INFO",
            format!("Torrent prêt sur AllDebrid (cloud/cache) : {name}"),
        );
    }
    if let Some((name, msg)) = log_error {
        state.log(
            "WARN",
            format!("Torrent indisponible ou en erreur « {name} » : {msg}"),
        );
    }
    state.rid.fetch_add(1, Ordering::Relaxed);
    state.notify_worker();
}

async fn fetch_pending_files(state: &Arc<AppState>) {
    let cfg = state.config.get().await;
    let token = cfg.alldebrid_token.trim().to_string();
    if token.is_empty() {
        return;
    }
    let targets: Vec<Torrent> = state
        .torrents
        .read(|ts| {
            ts.filter(|t| {
                t.ad_ready
                    && !t.files_fetched
                    && matches!(
                        t.state,
                        TorrentState::Fetching
                            | TorrentState::Paused
                            | TorrentState::Queued
                            | TorrentState::Downloading
                    )
            })
            .cloned()
            .collect()
        })
        .await;
    if targets.is_empty() {
        return;
    }
    let ad = state.alldebrid(token);
    for t in targets {
        let Some(id) = t.alldebrid_id else { continue };
        match ad.magnet_files(id).await {
            Ok(nodes) => {
                let mut files = Vec::new();
                flatten_ad_files(nodes, "", &mut files);
                if files.is_empty() {
                    fail_files_fetch(
                        state,
                        &t,
                        "Aucun fichier retourné par AllDebrid".to_string(),
                    )
                    .await;
                    continue;
                }
                apply_file_selection(&mut files, &cfg.allowed_extensions, cfg.exclude_samples);
                let file_count = files.len();
                let selected_count = files.iter().filter(|f| f.selected).count();
                let (base_dir, content_path) = plan_paths(&t.save_path, &t.name, &t.hash, &files);
                // Tailles totale et sélectionnée recalculées par le registre.
                let applied = state
                    .torrents
                    .update_deferred(&TorrentHandle::of(&t), |cur| {
                        cur.files_ready(files, base_dir, content_path)
                    })
                    .await
                    .is_some();
                if applied {
                    state.log(
                        "INFO",
                        format!(
                            "Fichiers prêts pour « {} » : {} fichier(s), {} sélectionné(s)",
                            t.name, file_count, selected_count
                        ),
                    );
                    state.rid.fetch_add(1, Ordering::Relaxed);
                    state.notify_worker();
                }
            }
            Err(e) => {
                if e.code == "MAGNET_INVALID_ID" {
                    fail_files_fetch(
                        state,
                        &t,
                        "Torrent introuvable chez AllDebrid (expiré ou supprimé)".to_string(),
                    )
                    .await;
                } else {
                    state.log_once_ad_error(&format!("Récupération des fichiers : {e}"));
                }
            }
        }
    }
}

async fn fail_files_fetch(state: &Arc<AppState>, t: &Torrent, msg: String) {
    state
        .torrents
        .update_deferred(&TorrentHandle::of(t), |cur| {
            cur.mark_unavailable(msg.clone())
        })
        .await;
    state.log(
        "WARN",
        format!("Torrent indisponible « {} » : {msg}", t.name),
    );
    state.notify_worker();
}

async fn schedule(state: &Arc<AppState>) {
    let cfg = state.config.get().await;
    let max = cfg.max_concurrent_downloads;
    let token = cfg.alldebrid_token.trim().to_string();
    if token.is_empty() {
        let has_direct_job = state
            .torrents
            .read(|mut ts| {
                ts.any(|t| {
                    t.state == TorrentState::Queued
                        && !t.paused
                        && t.ad_ready
                        && t.files_fetched
                        && !t.files.is_empty()
                        && t.files.iter().all(|file| file.link_via == "direct")
                })
            })
            .await;
        if !has_direct_job {
            return;
        }
    }
    let mut candidates: Vec<(i64, TorrentHandle, String)> = state
        .torrents
        .read(|ts| {
            ts.filter(|t| t.can_start())
                .map(|t| (t.added_on, TorrentHandle::of(t), t.name.clone()))
                .collect()
        })
        .await;
    candidates.sort_by_key(|c| c.0);

    for (_, h, name) in candidates {
        if state.controls.lock().unwrap().len() >= max {
            break;
        }
        if state.controls.lock().unwrap().contains_key(h.hash()) {
            continue;
        }
        let started = state
            .torrents
            .update_deferred(&h, Torrent::start_downloading)
            .await
            .unwrap_or(false);
        if !started {
            continue;
        }
        let cancel = CancellationToken::new();
        let control_id = Uuid::new_v4();
        state.controls.lock().unwrap().insert(
            h.hash().to_string(),
            DownloadControl {
                id: control_id,
                cancel: cancel.clone(),
            },
        );
        spawn_download(state.clone(), h, token.clone(), control_id, cancel);
        state.log("INFO", format!("Démarrage du téléchargement : {name}"));
        state.rid.fetch_add(1, Ordering::Relaxed);
    }
}

async fn update_speeds(state: &Arc<AppState>, dt: f64, last: &mut HashMap<String, u64>) {
    let mut active_hashes: HashSet<String> = HashSet::new();
    state
        .torrents
        .update_all(|t| {
            if t.state == TorrentState::Downloading && !t.paused {
                active_hashes.insert(t.hash.clone());
                let prev = last.get(&t.hash).copied().unwrap_or(t.downloaded);
                let delta = t.downloaded.saturating_sub(prev);
                t.dlspeed = ((delta as f64) / dt).round() as u64;
                if delta > 0 {
                    t.last_activity = now();
                }
                last.insert(t.hash.clone(), t.downloaded);
                true
            } else if t.dlspeed != 0 {
                t.dlspeed = 0;
                true
            } else {
                false
            }
        })
        .await;
    last.retain(|h, _| active_hashes.contains(h));
}

async fn auto_retry(state: &Arc<AppState>) {
    let cfg = state.config.get().await;
    if !cfg.auto_retry_unavailable {
        return;
    }
    let now_ts = now();
    let due: Vec<(String, String)> = state
        .torrents
        .read(|ts| {
            ts.filter(|t| {
                t.availability == Availability::Unavailable
                    && !t.paused
                    && t.state == TorrentState::Error
                    && t.next_retry_at.map(|ts| ts <= now_ts).unwrap_or(false)
            })
            .map(|t| (t.hash.clone(), t.name.clone()))
            .collect()
        })
        .await;
    for (hash, name) in due {
        match retry_torrent(state, &hash).await {
            Ok(()) => state.log("INFO", format!("Nouvelle tentative automatique : {name}")),
            Err(e) => {
                if let Some(h) = state.torrents.handle(&hash).await {
                    let retry_at = now() + cfg.auto_retry_interval_secs as i64;
                    state
                        .torrents
                        .update_deferred(&h, |t| t.next_retry_at = Some(retry_at))
                        .await;
                }
                state.log(
                    "WARN",
                    format!("Nouvelle tentative automatique impossible pour « {name} » : {e}"),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alldebrid::AdMagnetStatus;
    use crate::model::{FileStatus, TorrentFile};
    use crate::test_support::{MockAd, TestApp};
    use uuid::Uuid;

    fn status(id: u64, code: i32) -> AdMagnetStatus {
        AdMagnetStatus {
            id,
            filename: Some("new-name".into()),
            size: Some(999),
            status: Some(format!("S{code}")),
            status_code: Some(code),
            downloaded: Some(123),
            uploaded: Some(0),
            seeders: Some(9),
            download_speed: Some(45),
            upload_speed: Some(0),
            upload_date: None,
            completion_date: Some(0),
        }
    }

    fn torrent(hash: &str, name: &str) -> Torrent {
        Torrent {
            uid: Uuid::new_v4().to_string(),
            hash: hash.to_string(),
            name: name.to_string(),
            ..Default::default()
        }
    }

    async fn insert(app: &TestApp, t: Torrent) {
        app.state.torrents.insert(t).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn refresh_alldebrid_user_success_error_and_clear() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;

        refresh_alldebrid_user(&app.state).await;
        let (user, err) = app.state.ad_account.user_status();
        let user = user.unwrap();
        assert_eq!(user.username, "mockuser");
        assert!(user.is_premium);
        assert!(err.is_none());

        mock.with_inner(|s| {
            s.user_error = Some(("AUTH_BLOCKED".into(), "email verification".into()));
        });
        refresh_alldebrid_user(&app.state).await;
        let (user, err) = app.state.ad_account.user_status();
        assert!(err.unwrap().contains("email verification"));
        assert_eq!(user.unwrap().username, "mockuser");

        crate::test_support::clear_ad_token(&app.state).await;
        refresh_alldebrid_user(&app.state).await;
        assert!(matches!(app.state.ad_account.user_status(), (None, None)));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn apply_status_updates_fields_and_availability() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let mut t = torrent(&"1".repeat(40), "old-name");
        t.uid = "uid-1".into();
        t.alldebrid_id = Some(100);
        t.state = TorrentState::Fetching;
        insert(&app, t).await;

        // Code 1 : téléchargement côté AllDebrid
        apply_status(
            &app.state,
            &TorrentHandle::new("1".repeat(40), "uid-1"),
            &status(100, 1),
        )
        .await;
        let cur = app.state.torrents.get(&"1".repeat(40)).await.unwrap();
        assert_eq!(cur.name, "new-name");
        assert_eq!(cur.total_size, 999);
        assert_eq!(cur.ad_downloaded, 123);
        assert_eq!(cur.ad_speed, 45);
        assert_eq!(cur.seeders, Some(9));
        assert_eq!(cur.ad_status, "S1");
        assert_eq!(cur.ad_status_code, 1);
        assert_eq!(cur.availability, Availability::DebridDownloading);
        assert_eq!(cur.state, TorrentState::Fetching);
        assert!(!cur.ad_ready);

        // UID obsolète : aucune modification
        apply_status(
            &app.state,
            &TorrentHandle::new("1".repeat(40), "autre-uid"),
            &status(100, 4),
        )
        .await;
        assert!(
            !app.state
                .torrents
                .get(&"1".repeat(40))
                .await
                .unwrap()
                .ad_ready
        );

        // Code 4 : prêt, mais en pause on reste en pause
        app.state
            .torrents
            .edit(&"1".repeat(40), |t| {
                t.paused = true;
                t.state = TorrentState::Paused;
            })
            .await;
        apply_status(
            &app.state,
            &TorrentHandle::new("1".repeat(40), "uid-1"),
            &status(100, 4),
        )
        .await;
        let cur = app.state.torrents.get(&"1".repeat(40)).await.unwrap();
        assert!(cur.ad_ready);
        assert_eq!(cur.availability, Availability::Available);
        assert_eq!(cur.state, TorrentState::Paused);
        assert!(cur.error.is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn apply_status_error_codes_and_auto_retry_scheduling() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        crate::test_support::patch_config(
            &app.state,
            crate::config::ConfigPatch {
                auto_retry_unavailable: Some(true),
                auto_retry_interval_secs: Some(120),
                ..Default::default()
            },
        )
        .await;

        let mut t = torrent(&"2".repeat(40), "dead");
        t.uid = "uid-2".into();
        t.alldebrid_id = Some(200);
        t.state = TorrentState::Fetching;
        insert(&app, t).await;
        apply_status(
            &app.state,
            &TorrentHandle::new("2".repeat(40), "uid-2"),
            &status(200, 15),
        )
        .await;
        let cur = app.state.torrents.get(&"2".repeat(40)).await.unwrap();
        assert_eq!(cur.state, TorrentState::Error);
        assert_eq!(cur.availability, Availability::Unavailable);
        assert!(cur.error.as_deref().unwrap().contains("aucun pair"));
        assert!(cur.next_retry_at.unwrap() > now() + 100);

        let mut t3 = torrent(&"3".repeat(40), "internal");
        t3.uid = "uid-3".into();
        t3.alldebrid_id = Some(300);
        t3.state = TorrentState::Fetching;
        insert(&app, t3).await;
        apply_status(
            &app.state,
            &TorrentHandle::new("3".repeat(40), "uid-3"),
            &status(300, 9),
        )
        .await;
        let cur = app.state.torrents.get(&"3".repeat(40)).await.unwrap();
        assert_eq!(cur.state, TorrentState::Error);
        assert_eq!(cur.availability, Availability::Error);
        assert!(cur.error.is_some());
        assert!(cur.next_retry_at.is_none());

        // Code 0..3 remet l'erreur à zéro et repasse en préparation.
        apply_status(
            &app.state,
            &TorrentHandle::new("3".repeat(40), "uid-3"),
            &status(300, 2),
        )
        .await;
        let cur = app.state.torrents.get(&"3".repeat(40)).await.unwrap();
        assert_eq!(cur.state, TorrentState::Fetching);
        assert_eq!(cur.availability, Availability::DebridDownloading);
        assert!(cur.error.is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn missing_ticks_mark_torrent_unavailable() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let mut t = torrent(&"4".repeat(40), "gone");
        t.uid = "uid-4".into();
        t.alldebrid_id = Some(400);
        t.state = TorrentState::Fetching;
        insert(&app, t).await;

        mark_missing_tick(&app.state, &TorrentHandle::new("4".repeat(40), "uid-4")).await;
        mark_missing_tick(&app.state, &TorrentHandle::new("4".repeat(40), "uid-4")).await;
        let cur = app.state.torrents.get(&"4".repeat(40)).await.unwrap();
        assert_eq!(cur.state, TorrentState::Fetching);
        assert_eq!(cur.missing_ticks, 2);

        mark_missing_tick(&app.state, &TorrentHandle::new("4".repeat(40), "uid-4")).await;
        let cur = app.state.torrents.get(&"4".repeat(40)).await.unwrap();
        assert_eq!(cur.state, TorrentState::Error);
        assert_eq!(cur.availability, Availability::Unavailable);
        assert!(cur.error.as_deref().unwrap().contains("introuvable"));

        // UID différent : ignoré.
        mark_missing_tick(&app.state, &TorrentHandle::new("4".repeat(40), "other")).await;
        assert_eq!(
            app.state
                .torrents
                .get(&"4".repeat(40))
                .await
                .unwrap()
                .missing_ticks,
            3
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fetch_pending_files_applies_filters_paths_and_failures() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        crate::test_support::patch_config(
            &app.state,
            crate::config::ConfigPatch {
                allowed_extensions: Some(vec!["mkv".into()]),
                exclude_samples: Some(true),
                ..Default::default()
            },
        )
        .await;
        let save = app.dir.child("downloads").to_string_lossy().to_string();
        mock.with_inner(|s| {
            s.insert_magnet(600, &"5".repeat(40), "multi-show", 4, vec![]);
        });

        let mut t = torrent(&"5".repeat(40), "multi-show");
        t.uid = "uid-5".into();
        t.alldebrid_id = Some(600);
        t.ad_ready = true;
        t.files_fetched = false;
        t.save_path = save.clone();
        t.base_dir = save.clone();
        t.content_path = save.clone();
        t.state = TorrentState::Fetching;
        insert(&app, t).await;

        let mut paused = torrent(&"6".repeat(40), "multi-paused");
        paused.uid = "uid-6".into();
        paused.alldebrid_id = Some(600);
        paused.ad_ready = true;
        paused.files_fetched = false;
        paused.save_path = save.clone();
        paused.state = TorrentState::Paused;
        paused.paused = true;
        insert(&app, paused).await;

        fetch_pending_files(&app.state).await;
        let cur = app.state.torrents.get(&"5".repeat(40)).await.unwrap();
        assert!(cur.files_fetched);
        assert_eq!(cur.files.len(), 3);
        assert_eq!(cur.files.iter().filter(|f| f.selected).count(), 2);
        assert!(
            cur.files
                .iter()
                .any(|f| f.rel_path.ends_with("sample.txt") && !f.selected)
        );
        assert_eq!(cur.size, 300000);
        assert_eq!(cur.total_size, 305000);
        assert_eq!(cur.base_dir, save);
        assert_eq!(cur.content_path, format!("{save}/Season 01"));
        assert_eq!(cur.state, TorrentState::Queued);
        assert_eq!(cur.availability, Availability::Available);

        let cur_paused = app.state.torrents.get(&"6".repeat(40)).await.unwrap();
        assert!(cur_paused.files_fetched);
        assert_eq!(cur_paused.state, TorrentState::Paused);

        // ID inconnu -> erreur indisponible.
        let mut bad = torrent(&"7".repeat(40), "bad-id");
        bad.uid = "uid-7".into();
        bad.alldebrid_id = Some(999_999);
        bad.ad_ready = true;
        bad.files_fetched = false;
        bad.state = TorrentState::Fetching;
        insert(&app, bad).await;
        fetch_pending_files(&app.state).await;
        let cur = app.state.torrents.get(&"7".repeat(40)).await.unwrap();
        assert_eq!(cur.state, TorrentState::Error);
        assert_eq!(cur.availability, Availability::Unavailable);
        assert!(cur.error.as_deref().unwrap().contains("introuvable"));

        // Sans jeton : aucun traitement.
        crate::test_support::clear_ad_token(&app.state).await;
        let mut waiting = torrent(&"8".repeat(40), "no-token");
        waiting.uid = "uid-8".into();
        waiting.alldebrid_id = Some(600);
        waiting.ad_ready = true;
        waiting.files_fetched = false;
        waiting.state = TorrentState::Fetching;
        insert(&app, waiting).await;
        fetch_pending_files(&app.state).await;
        assert!(
            !app.state
                .torrents
                .get(&"8".repeat(40))
                .await
                .unwrap()
                .files_fetched
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn schedule_respects_concurrency_order_and_completed_slots() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        crate::test_support::patch_config(
            &app.state,
            crate::config::ConfigPatch {
                max_concurrent_downloads: Some(1),
                ..Default::default()
            },
        )
        .await;
        mock.with_inner(|s| {
            s.register_link("https://alldebrid.com/f/s1", "s1.mkv", 1000, b'1');
            s.register_link("https://alldebrid.com/f/s2", "s2.mkv", 1000, b'2');
            s.register_link("https://alldebrid.com/f/s3", "s3.mkv", 1000, b'3');
        });
        let save = app.dir.child("downloads");
        let save_str = save.to_string_lossy().to_string();

        let make = |hash: &str, name: &str, link: &str, added_on: i64| {
            let mut t = torrent(hash, name);
            t.uid = format!("uid-{name}");
            t.state = TorrentState::Queued;
            t.ad_ready = true;
            t.files_fetched = true;
            t.added_on = added_on;
            t.save_path = save_str.clone();
            t.base_dir = save_str.clone();
            t.content_path = save
                .join(format!("{name}.mkv"))
                .to_string_lossy()
                .to_string();
            t.size = 1000;
            t.files = vec![TorrentFile {
                name: format!("{name}.mkv"),
                rel_path: format!("{name}.mkv"),
                size: 1000,
                link: link.to_string(),
                link_via: "alldebrid".to_string(),
                selected: true,
                status: FileStatus::Pending,
                ..Default::default()
            }];
            t
        };

        insert(
            &app,
            make(&"a".repeat(40), "first", "https://alldebrid.com/f/s1", 100),
        )
        .await;
        insert(
            &app,
            make(&"b".repeat(40), "second", "https://alldebrid.com/f/s2", 200),
        )
        .await;
        let mut paused = make(&"c".repeat(40), "paused", "https://alldebrid.com/f/s3", 50);
        paused.paused = true;
        paused.state = TorrentState::Paused;
        insert(&app, paused).await;
        let mut not_ready = make(
            &"d".repeat(40),
            "notready",
            "https://alldebrid.com/f/s3",
            10,
        );
        not_ready.ad_ready = false;
        not_ready.files_fetched = false;
        insert(&app, not_ready).await;

        schedule(&app.state).await;
        assert_eq!(app.state.controls.lock().unwrap().len(), 1);
        assert!(
            app.state
                .controls
                .lock()
                .unwrap()
                .contains_key(&"a".repeat(40))
        );
        // The small mock file can complete before this assertion runs on a
        // fast CI worker. Both states prove that the oldest queued torrent
        // was selected and started; the completion path is checked below.
        assert!(matches!(
            app.state.torrents.get(&"a".repeat(40)).await.unwrap().state,
            TorrentState::Downloading | TorrentState::Completed
        ));
        assert_eq!(
            app.state.torrents.get(&"b".repeat(40)).await.unwrap().state,
            TorrentState::Queued
        );
        assert_eq!(
            app.state.torrents.get(&"c".repeat(40)).await.unwrap().state,
            TorrentState::Paused
        );
        assert_eq!(
            app.state.torrents.get(&"d".repeat(40)).await.unwrap().state,
            TorrentState::Queued
        );

        // Attendre la fin du premier téléchargement.
        let mut first_done = false;
        for _ in 0..300 {
            let st = app.state.torrents.get(&"a".repeat(40)).await.unwrap();
            if st.state == TorrentState::Completed && app.state.controls.lock().unwrap().is_empty()
            {
                first_done = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(first_done);

        // Le créneau libéré lance le deuxième torrent.
        schedule(&app.state).await;
        // As above, a fast worker may finish the second download before the
        // scheduler call returns. Its completed state is equally valid here.
        let second = app.state.torrents.get(&"b".repeat(40)).await.unwrap();
        assert!(
            second.state == TorrentState::Downloading || second.state == TorrentState::Completed
        );
        let mut second_done = false;
        for _ in 0..300 {
            let st = app.state.torrents.get(&"b".repeat(40)).await.unwrap();
            if st.state == TorrentState::Completed && app.state.controls.lock().unwrap().is_empty()
            {
                second_done = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(second_done);
        assert_eq!(
            app.state.torrents.get(&"c".repeat(40)).await.unwrap().state,
            TorrentState::Paused
        );
        assert_eq!(
            app.state.torrents.get(&"d".repeat(40)).await.unwrap().state,
            TorrentState::Queued
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn schedule_does_nothing_without_token() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        crate::test_support::clear_ad_token(&app.state).await;
        let mut t = torrent(&"e".repeat(40), "queued");
        t.state = TorrentState::Queued;
        t.ad_ready = true;
        t.files_fetched = true;
        insert(&app, t).await;
        schedule(&app.state).await;
        assert!(app.state.controls.lock().unwrap().is_empty());
        assert_eq!(
            app.state.torrents.get(&"e".repeat(40)).await.unwrap().state,
            TorrentState::Queued
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn update_speeds_computes_deltas_and_clears_inactive() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let mut t = torrent(&"f".repeat(40), "speedy");
        t.state = TorrentState::Downloading;
        t.downloaded = 1000;
        insert(&app, t).await;
        let mut last = HashMap::new();

        update_speeds(&app.state, 2.0, &mut last).await;
        assert_eq!(
            app.state
                .torrents
                .get(&"f".repeat(40))
                .await
                .unwrap()
                .dlspeed,
            0
        );
        assert_eq!(last.get(&"f".repeat(40)), Some(&1000));

        app.state
            .torrents
            .edit(&"f".repeat(40), |t| {
                t.downloaded = 3000;
                t.last_activity = 0;
            })
            .await;
        update_speeds(&app.state, 2.0, &mut last).await;
        let cur = app.state.torrents.get(&"f".repeat(40)).await.unwrap();
        assert_eq!(cur.dlspeed, 1000);
        assert!(cur.last_activity > 0);
        assert_eq!(last.get(&"f".repeat(40)), Some(&3000));

        update_speeds(&app.state, 1.0, &mut last).await;
        assert_eq!(
            app.state
                .torrents
                .get(&"f".repeat(40))
                .await
                .unwrap()
                .dlspeed,
            0
        );

        app.state
            .torrents
            .edit(&"f".repeat(40), |t| {
                t.state = TorrentState::Paused;
                t.downloaded = 4000;
            })
            .await;
        update_speeds(&app.state, 1.0, &mut last).await;
        assert!(!last.contains_key(&"f".repeat(40)));

        let mut done = torrent(&"0".repeat(40), "done");
        done.state = TorrentState::Completed;
        done.dlspeed = 50;
        insert(&app, done).await;
        update_speeds(&app.state, 1.0, &mut last).await;
        assert_eq!(
            app.state
                .torrents
                .get(&"0".repeat(40))
                .await
                .unwrap()
                .dlspeed,
            0
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn poll_ad_updates_grouped_and_fallback_statuses() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        mock.with_inner(|s| {
            s.insert_magnet(700, &"a".repeat(40), "ready-grouped", 1, vec![])
                .ready_after_calls = 1;
        });
        let mut t = torrent(&"a".repeat(40), "ready-grouped");
        t.uid = "uid-a".into();
        t.alldebrid_id = Some(700);
        t.state = TorrentState::Fetching;
        insert(&app, t).await;
        poll_ad(&app.state).await;
        let cur = app.state.torrents.get(&"a".repeat(40)).await.unwrap();
        assert!(cur.ad_ready);
        assert_eq!(cur.availability, Availability::Available);

        // Réponse groupée vide -> repli sur la requête individuelle.
        mock.with_inner(|s| {
            s.status_all_returns_empty = true;
            s.insert_magnet(701, &"b".repeat(40), "ready-single", 4, vec![]);
        });
        let mut t = torrent(&"b".repeat(40), "ready-single");
        t.uid = "uid-b".into();
        t.alldebrid_id = Some(701);
        t.state = TorrentState::Fetching;
        insert(&app, t).await;
        poll_ad(&app.state).await;
        assert!(
            app.state
                .torrents
                .get(&"b".repeat(40))
                .await
                .unwrap()
                .ad_ready
        );

        // Erreur d'API journalisée une seule fois, puis effacée au retour à la normale.
        mock.with_inner(|s| {
            s.status_error = Some(("RATE_LIMITED".into(), "slow down".into()));
        });
        let mut t = torrent(&"c".repeat(40), "waiting");
        t.uid = "uid-c".into();
        t.alldebrid_id = Some(702);
        t.state = TorrentState::Fetching;
        insert(&app, t).await;
        poll_ad(&app.state).await;
        poll_ad(&app.state).await;
        let warns: Vec<String> = app
            .state
            .logs
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.message.contains("slow down"))
            .map(|l| l.message.clone())
            .collect();
        assert_eq!(warns.len(), 1);
        // L'erreur est mémorisée : elle ne serait pas journalisée à nouveau.
        let last_err = warns[0].strip_prefix("AllDebrid: ").unwrap().to_string();
        assert!(!app.state.ad_account.should_log_error(&last_err));

        mock.with_inner(|s| {
            s.status_error = None;
            s.insert_magnet(702, &"c".repeat(40), "waiting", 4, vec![]);
        });
        poll_ad(&app.state).await;
        // Retour à la normale : la même erreur serait de nouveau journalisée.
        assert!(app.state.ad_account.should_log_error(&last_err));
        assert!(
            app.state
                .torrents
                .get(&"c".repeat(40))
                .await
                .unwrap()
                .ad_ready
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn poll_ad_marks_missing_magnets_after_three_ticks() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let mut t = torrent(&"d".repeat(40), "missing");
        t.uid = "uid-d".into();
        t.alldebrid_id = Some(999_000);
        t.state = TorrentState::Fetching;
        insert(&app, t).await;
        poll_ad(&app.state).await;
        poll_ad(&app.state).await;
        assert_eq!(
            app.state.torrents.get(&"d".repeat(40)).await.unwrap().state,
            TorrentState::Fetching
        );
        poll_ad(&app.state).await;
        let cur = app.state.torrents.get(&"d".repeat(40)).await.unwrap();
        assert_eq!(cur.state, TorrentState::Error);
        assert_eq!(cur.availability, Availability::Unavailable);
        assert!(cur.error.as_deref().unwrap().contains("introuvable"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn auto_retry_restarts_due_torrents_and_handles_failures() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        crate::test_support::patch_config(
            &app.state,
            crate::config::ConfigPatch {
                auto_retry_unavailable: Some(true),
                auto_retry_interval_secs: Some(60),
                ..Default::default()
            },
        )
        .await;
        mock.with_inner(|s| {
            s.insert_magnet(800, &"1".repeat(40), "dead-auto", 15, vec![]);
        });
        let mut t = torrent(&"1".repeat(40), "dead-auto");
        t.uid = "uid-1".into();
        t.alldebrid_id = Some(800);
        t.state = TorrentState::Error;
        t.availability = Availability::Unavailable;
        t.next_retry_at = Some(now() - 1);
        insert(&app, t).await;

        auto_retry(&app.state).await;
        let cur = app.state.torrents.get(&"1".repeat(40)).await.unwrap();
        assert_eq!(cur.state, TorrentState::Fetching);
        assert_eq!(cur.availability, Availability::DebridDownloading);
        assert_eq!(cur.retry_count, 1);
        assert!(mock.with_inner(|s| s.restarted_ids.contains(&800)));

        // Option désactivée : rien ne se passe.
        crate::test_support::patch_config(
            &app.state,
            crate::config::ConfigPatch {
                auto_retry_unavailable: Some(false),
                ..Default::default()
            },
        )
        .await;
        app.state
            .torrents
            .edit(&"1".repeat(40), |t| {
                t.state = TorrentState::Error;
                t.availability = Availability::Unavailable;
                t.next_retry_at = Some(now() - 1);
            })
            .await;
        auto_retry(&app.state).await;
        assert_eq!(
            app.state
                .torrents
                .get(&"1".repeat(40))
                .await
                .unwrap()
                .retry_count,
            1
        );

        // Échec de relance : prochaine tentative repoussée.
        crate::test_support::patch_config(
            &app.state,
            crate::config::ConfigPatch {
                auto_retry_unavailable: Some(true),
                ..Default::default()
            },
        )
        .await;
        mock.with_inner(|s| {
            s.restart_error = Some(("MAGNET_BOOM".into(), "boom".into()));
        });
        auto_retry(&app.state).await;
        let cur = app.state.torrents.get(&"1".repeat(40)).await.unwrap();
        assert_eq!(cur.retry_count, 1);
        assert!(cur.next_retry_at.unwrap() > now() + 30);
    }
}
