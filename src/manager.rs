use crate::alldebrid::{AdError, AdMagnetStatus, magnet_error_message};
use crate::downloader::spawn_download;
use crate::downloads::Refused;
use crate::files_plan::{apply_file_selection, flatten_ad_files, plan_paths};
use crate::model::{Availability, MAX_AUTO_RETRIES, Torrent, TorrentState, now};
use crate::ops::{auto_retry_torrent, resume_pending_ad_uploads};
use crate::state::AppState;
use crate::torrent_store::TorrentHandle;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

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
        sync_arr_failure_reports(&state).await;
        resume_pending_ad_uploads(&state).await;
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

/// Erreur d'authentification AllDebrid (clé révoquée, bloquée…).
fn is_auth_error(e: &AdError) -> bool {
    e.code.starts_with("AUTH_")
}

/// Torrent bloqué tant qu'AllDebrid ne répond pas (préparation ou listage).
fn waits_on_debrid(t: &Torrent) -> bool {
    matches!(
        t.state,
        TorrentState::Fetching | TorrentState::Queued | TorrentState::Paused
    ) && ((t.alldebrid_id.is_some() && !t.ad_ready) || (t.ad_ready && !t.files_fetched))
}

/// Clé API refusée en cours de route : les torrents en attente d'AllDebrid
/// affichent la raison du blocage (sans passer en erreur définitive).
async fn flag_auth_problem(state: &Arc<AppState>, e: &AdError) {
    let msg = format!(
        "Clé API AllDebrid refusée ({}) : vérifiez-la dans les paramètres",
        e.code
    );
    state
        .torrents
        .update_all(|t| {
            if waits_on_debrid(t) && t.ad_warning.as_deref() != Some(msg.as_str()) {
                t.ad_warning = Some(msg.clone());
                true
            } else {
                false
            }
        })
        .await;
}

/// AllDebrid répond de nouveau : les avertissements transitoires sont retirés.
async fn clear_ad_warnings(state: &Arc<AppState>) {
    state
        .torrents
        .update_all(|t| t.ad_warning.take().is_some())
        .await;
}

/// Échéance de la prochaine relance automatique, si l'option est active.
async fn next_auto_retry_at(state: &Arc<AppState>) -> Option<i64> {
    let (enabled, interval) = state
        .config
        .read(|c| (c.auto_retry_unavailable, c.auto_retry_interval_secs))
        .await;
    enabled.then(|| now() + interval as i64)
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
            clear_ad_warnings(state).await;
            list
        }
        Err(e) => {
            if is_auth_error(&e) {
                flag_auth_problem(state, &e).await;
            }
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
                    if is_auth_error(&e) {
                        flag_auth_problem(state, &e).await;
                    }
                    state.log_once_ad_error(&e.to_string());
                }
            }
        }
    }
}

async fn mark_missing_tick(state: &Arc<AppState>, h: &TorrentHandle) {
    let retry_at = next_auto_retry_at(state).await;
    let now_ts = now();
    let became_unavailable = state
        .torrents
        .update(h, |t| {
            t.missing_tick(now_ts, retry_at).then(|| t.name.clone())
        })
        .await
        .flatten();
    if let Some(name) = became_unavailable {
        state.log(
            "WARN",
            format!("Torrent introuvable chez AllDebrid : « {name} » (expiré ou supprimé)"),
        );
    }
}

async fn apply_status(state: &Arc<AppState>, h: &TorrentHandle, st: &AdMagnetStatus) {
    let cfg = state.config.get().await;
    let status_str = st.status.clone().unwrap_or_default();
    let now_ts = now();

    let outcome = state
        .torrents
        .update_deferred(h, |t| {
            t.found_on_debrid();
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
            // Sans `statusCode`, l'état est inconnu (et non « en préparation ») :
            // le torrent garde son état, puis passe en erreur après un délai.
            let Some(code) = st.status_code else {
                t.ad_status = if status_str.trim().is_empty() {
                    "Statut AllDebrid inconnu".to_string()
                } else {
                    status_str.clone()
                };
                let failed = t.unknown_debrid_status(now_ts);
                return (
                    None,
                    failed.then(|| (t.name.clone(), "statut AllDebrid inconnu".to_string())),
                );
            };
            t.status_unknown_since = None;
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
                        .then(|| now_ts + cfg.auto_retry_interval_secs as i64);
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
    // Pas de réveil explicite : appelé par la boucle, qui enchaîne sur
    // `fetch_pending_files` puis `schedule` dans la même itération.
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
                clear_ad_warnings(state).await;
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
                    if is_auth_error(&e) {
                        flag_auth_problem(state, &e).await;
                    }
                    state.log_once_ad_error(&format!("Récupération des fichiers : {e}"));
                }
            }
        }
    }
}

/// Listage impossible (magnet expiré, liste vide) : le torrent devient
/// indisponible et n'est plus considéré prêt, pour que la relance remonte au
/// magnet. La prochaine relance automatique est programmée si l'option est active.
async fn fail_files_fetch(state: &Arc<AppState>, t: &Torrent, msg: String) {
    let retry_at = next_auto_retry_at(state).await;
    state
        .torrents
        .update_deferred(&TorrentHandle::of(t), |cur| {
            cur.files_listing_failed(msg.clone(), retry_at)
        })
        .await;
    state.log(
        "WARN",
        format!("Torrent indisponible « {} » : {msg}", t.name),
    );
}

async fn schedule(state: &Arc<AppState>) {
    let cfg = state.config.get().await;
    let max = cfg.max_concurrent_downloads;
    let token = cfg.alldebrid_token.trim().to_string();
    // Sans jeton, seuls les jobs dont tous les fichiers sont des liens directs
    // peuvent démarrer (les autres doivent être déverrouillés par AllDebrid).
    let has_token = !token.is_empty();
    let mut candidates: Vec<(i64, TorrentHandle, String)> = state
        .torrents
        .read(|ts| {
            ts.filter(|t| {
                t.can_start()
                    && (has_token
                        || (!t.files.is_empty()
                            && t.files.iter().all(|file| file.link_via == "direct")))
            })
            .map(|t| (t.added_on, TorrentHandle::of(t), t.name.clone()))
            .collect()
        })
        .await;
    candidates.sort_by_key(|c| c.0);

    for (_, h, name) in candidates {
        // Le créneau est réservé avant la transition : s'il est lâché (transition
        // refusée), il est libéré automatiquement.
        let slot = match state.downloads.reserve(h.hash(), max) {
            Ok(slot) => slot,
            Err(Refused::Full) => break,
            Err(Refused::AlreadyRunning) => continue,
        };
        let started = state
            .torrents
            .update_deferred(&h, Torrent::start_downloading)
            .await
            .unwrap_or(false);
        if !started {
            continue;
        }
        spawn_download(state.clone(), slot, h, token.clone());
        state.log("INFO", format!("Démarrage du téléchargement : {name}"));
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

/// Signalement des échecs aux *arr : met à jour le drapeau
/// `arr_failure_reported` des torrents dont la visibilité côté API qBittorrent
/// a changé (nouvelle révision pour `sync/maindata`) et journalise une seule
/// fois chaque torrent qui devient masqué.
pub(crate) async fn sync_arr_failure_reports(state: &Arc<AppState>) {
    let policy = state.config.read(|c| c.arr_failure_policy()).await;
    let stale: Vec<(TorrentHandle, String)> = state
        .torrents
        .read(|ts| {
            ts.filter(|t| t.hidden_from_arr(policy) != t.arr_failure_reported)
                .map(|t| (TorrentHandle::of(t), t.name.clone()))
                .collect()
        })
        .await;
    for (h, name) in stale {
        let newly_hidden = state
            .torrents
            .update_deferred(&h, |t| {
                let hidden = t.hidden_from_arr(policy);
                let was = std::mem::replace(&mut t.arr_failure_reported, hidden);
                hidden && !was
            })
            .await
            .unwrap_or(false);
        if newly_hidden {
            state.log(
                "INFO",
                format!(
                    "Échec définitif de « {name} » signalé aux *arr : torrent retiré de l'API qBittorrent (toujours visible ici)"
                ),
            );
        }
    }
}

/// Relance automatique des torrents indisponibles. Une échéance absente
/// (échec pendant une pause, antérieur à l'activation de l'option, listage
/// impossible…) vaut « due maintenant ». Au-delà de [`MAX_AUTO_RETRIES`]
/// relances consécutives, plus aucune relance n'est programmée.
///
/// Un torrent déjà signalé en échec aux *arr (masqué de l'API qBittorrent)
/// n'est plus relancé automatiquement : Sonarr/Radarr cherchent une autre
/// version, et une relance réussie ferait réapparaître un téléchargement
/// qu'ils ont abandonné. Seule une relance manuelle le remet en circuit.
async fn auto_retry(state: &Arc<AppState>) {
    let cfg = state.config.get().await;
    if !cfg.auto_retry_unavailable {
        return;
    }
    let now_ts = now();
    let arr_policy = cfg.arr_failure_policy();
    let eligible = |t: &Torrent| {
        t.availability == Availability::Unavailable
            && !t.paused
            && t.state == TorrentState::Error
            && !t.retrying
            && !t.hidden_from_arr(arr_policy)
    };
    let exhausted: Vec<(TorrentHandle, String)> = state
        .torrents
        .read(|ts| {
            ts.filter(|t| {
                eligible(t) && t.auto_retries >= MAX_AUTO_RETRIES && !t.auto_retry_exhausted
            })
            .map(|t| (TorrentHandle::of(t), t.name.clone()))
            .collect()
        })
        .await;
    for (h, name) in exhausted {
        let first = state
            .torrents
            .update(&h, Torrent::exhaust_auto_retry)
            .await
            .unwrap_or(false);
        if first {
            state.log(
                "WARN",
                format!(
                    "Relances automatiques épuisées pour « {name} » ({MAX_AUTO_RETRIES} tentatives) : utilisez « Réessayer »"
                ),
            );
        }
    }
    let due: Vec<(String, String)> = state
        .torrents
        .read(|ts| {
            ts.filter(|t| {
                eligible(t)
                    && t.auto_retries < MAX_AUTO_RETRIES
                    && t.next_retry_at.is_none_or(|ts| ts <= now_ts)
            })
            .map(|t| (t.hash.clone(), t.name.clone()))
            .collect()
        })
        .await;
    for (hash, name) in due {
        match auto_retry_torrent(state, &hash).await {
            Ok(()) => state.log("INFO", format!("Nouvelle tentative automatique : {name}")),
            Err(e) => {
                if let Some(h) = state.torrents.handle(&hash).await {
                    let retry_at = now() + cfg.auto_retry_interval_secs as i64;
                    state
                        .torrents
                        .update_deferred(&h, |t| {
                            if t.state == TorrentState::Error {
                                t.next_retry_at = Some(retry_at);
                            }
                        })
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
        mark_missing_tick(&app.state, &TorrentHandle::new("4".repeat(40), "uid-4")).await;
        let cur = app.state.torrents.get(&"4".repeat(40)).await.unwrap();
        // Trois absences immédiates ne suffisent pas : il faut aussi 60 s.
        assert_eq!(cur.state, TorrentState::Fetching);
        assert_eq!(cur.missing_ticks, 3);
        app.state
            .torrents
            .edit(&"4".repeat(40), |t| t.missing_since = Some(now() - 61))
            .await;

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
            4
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
        assert_eq!(app.state.downloads.running(), 1);
        assert!(app.state.downloads.is_running(&"a".repeat(40)));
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
            if st.state == TorrentState::Completed && app.state.downloads.running() == 0 {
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
            if st.state == TorrentState::Completed && app.state.downloads.running() == 0 {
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
        assert!(app.state.downloads.running() == 0);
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
        poll_ad(&app.state).await;
        assert_eq!(
            app.state.torrents.get(&"d".repeat(40)).await.unwrap().state,
            TorrentState::Fetching
        );
        app.state
            .torrents
            .edit(&"d".repeat(40), |t| t.missing_since = Some(now() - 61))
            .await;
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

    async fn enable_auto_retry(app: &TestApp) {
        crate::test_support::patch_config(
            &app.state,
            crate::config::ConfigPatch {
                auto_retry_unavailable: Some(true),
                auto_retry_interval_secs: Some(120),
                ..Default::default()
            },
        )
        .await;
    }

    fn unavailable(hash: &str, name: &str, id: u64) -> Torrent {
        let mut t = torrent(hash, name);
        t.uid = format!("uid-{name}");
        t.alldebrid_id = Some(id);
        t.state = TorrentState::Error;
        t.availability = Availability::Unavailable;
        t
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn auto_retry_is_armed_without_deadline_and_after_resume() {
        // Audit H3 : sans `next_retry_at` (introuvable, échec en pause, échec
        // antérieur à l'option), l'auto-retry ne se déclenchait jamais.
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        mock.with_inner(|s| {
            s.insert_magnet(810, &"1".repeat(40), "no-deadline", 15, vec![]);
            s.insert_magnet(811, &"2".repeat(40), "paused-dead", 15, vec![]);
        });
        insert(&app, unavailable(&"1".repeat(40), "no-deadline", 810)).await;
        let mut paused = unavailable(&"2".repeat(40), "paused-dead", 811);
        paused.paused = true;
        insert(&app, paused).await;

        enable_auto_retry(&app).await;
        auto_retry(&app.state).await;
        let cur = app.state.torrents.get(&"1".repeat(40)).await.unwrap();
        assert_eq!(cur.state, TorrentState::Fetching);
        assert_eq!(cur.auto_retries, 1);
        assert!(!cur.retrying);
        assert_eq!(mock.with_inner(|s| s.restarted_ids.clone()), vec![810]);

        // En pause : pas de relance ; à la reprise, la relance est due.
        crate::ops::resume_torrents(&app.state, &["2".repeat(40)]).await;
        auto_retry(&app.state).await;
        assert_eq!(
            app.state.torrents.get(&"2".repeat(40)).await.unwrap().state,
            TorrentState::Fetching
        );
        assert_eq!(mock.with_inner(|s| s.restarted_ids.clone()), vec![810, 811]);

        // Torrent introuvable avec l'option active : l'échéance est posée.
        let mut gone = torrent(&"3".repeat(40), "gone");
        gone.uid = "uid-gone".into();
        gone.alldebrid_id = Some(812);
        gone.state = TorrentState::Fetching;
        gone.missing_ticks = 5;
        gone.missing_since = Some(now() - 100);
        insert(&app, gone).await;
        mark_missing_tick(&app.state, &TorrentHandle::new("3".repeat(40), "uid-gone")).await;
        let cur = app.state.torrents.get(&"3".repeat(40)).await.unwrap();
        assert_eq!(cur.availability, Availability::Unavailable);
        assert!(cur.next_retry_at.unwrap() > now() + 100);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn auto_retry_stops_after_the_cap() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        enable_auto_retry(&app).await;
        mock.with_inner(|s| {
            s.insert_magnet(820, &"4".repeat(40), "capped", 15, vec![]);
        });
        let mut t = unavailable(&"4".repeat(40), "capped", 820);
        t.auto_retries = MAX_AUTO_RETRIES;
        t.next_retry_at = Some(now() - 1);
        insert(&app, t).await;
        auto_retry(&app.state).await;
        auto_retry(&app.state).await;
        let cur = app.state.torrents.get(&"4".repeat(40)).await.unwrap();
        assert_eq!(cur.state, TorrentState::Error);
        assert!(cur.auto_retry_exhausted);
        assert!(cur.next_retry_at.is_none());
        assert!(mock.with_inner(|s| s.restarted_ids.is_empty()));
        let warns = app
            .state
            .logs
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.message.contains("épuisées"))
            .count();
        assert_eq!(warns, 1);

        // Une relance manuelle remet le compteur à zéro.
        crate::ops::retry_torrent(&app.state, &"4".repeat(40))
            .await
            .unwrap();
        let cur = app.state.torrents.get(&"4".repeat(40)).await.unwrap();
        assert_eq!(cur.auto_retries, 0);
        assert!(!cur.auto_retry_exhausted);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn auto_retry_skips_torrents_reported_to_arr() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        enable_auto_retry(&app).await;
        crate::test_support::patch_config(
            &app.state,
            crate::config::ConfigPatch {
                report_failures_to_arr: Some(true),
                report_failure_after: Some(2),
                ..Default::default()
            },
        )
        .await;
        mock.with_inner(|s| {
            s.insert_magnet(830, &"6".repeat(40), "below", 15, vec![]);
            s.insert_magnet(831, &"7".repeat(40), "reported", 15, vec![]);
        });
        let mut below = unavailable(&"6".repeat(40), "below", 830);
        below.auto_retries = 1;
        insert(&app, below).await;
        let mut reported = unavailable(&"7".repeat(40), "reported", 831);
        reported.auto_retries = 2;
        insert(&app, reported).await;

        auto_retry(&app.state).await;
        // Sous le seuil : relancé ; au seuil : signalé aux *arr, plus relancé.
        assert_eq!(mock.with_inner(|s| s.restarted_ids.clone()), vec![830]);
        let cur = app.state.torrents.get(&"7".repeat(40)).await.unwrap();
        assert_eq!(cur.state, TorrentState::Error);
        assert!(!cur.auto_retry_exhausted);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn expired_magnet_listing_escalates_to_reupload() {
        // Audit H2 : après MAGNET_INVALID_ID au listage, « Réessayer » relistait
        // le même magnet expiré en boucle.
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let hash = "5".repeat(40);
        let mut t = torrent(&hash, "expired-list");
        t.uid = "uid-5".into();
        t.magnet = Some(format!("magnet:?xt=urn:btih:{hash}&dn=expired-list"));
        t.alldebrid_id = Some(999_123);
        t.ad_ready = true;
        t.state = TorrentState::Fetching;
        insert(&app, t).await;

        fetch_pending_files(&app.state).await;
        let cur = app.state.torrents.get(&hash).await.unwrap();
        assert_eq!(cur.state, TorrentState::Error);
        assert!(!cur.ad_ready);

        crate::ops::retry_torrent(&app.state, &hash).await.unwrap();
        let cur = app.state.torrents.get(&hash).await.unwrap();
        assert_ne!(cur.alldebrid_id, Some(999_123));
        assert_eq!(mock.with_inner(|s| s.upload_count), 1);
        assert!(cur.ad_ready);
        assert!(!cur.files_fetched);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn schedule_without_token_starts_only_direct_jobs() {
        // Audit M3 : sans jeton, un seul job direct débloquait tous les jobs.
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        crate::test_support::clear_ad_token(&app.state).await;
        let save = app.dir.child("downloads").to_string_lossy().to_string();
        let job = |hash: &str, name: &str, link: String, via: &str, added_on: i64| {
            let mut t = torrent(hash, name);
            t.state = TorrentState::Queued;
            t.ad_ready = true;
            t.files_fetched = true;
            t.added_on = added_on;
            t.save_path = save.clone();
            t.base_dir = save.clone();
            t.files = vec![TorrentFile {
                name: format!("{name}.bin"),
                rel_path: format!("{name}.bin"),
                size: 10,
                link,
                link_via: via.to_string(),
                selected: true,
                ..Default::default()
            }];
            t
        };
        insert(
            &app,
            job(
                &"6".repeat(40),
                "via-ad",
                "https://alldebrid.com/f/x".into(),
                "alldebrid",
                1,
            ),
        )
        .await;
        insert(
            &app,
            job(
                &"7".repeat(40),
                "direct",
                format!("{}/dl/direct.bin?size=10&byte=65", mock.base),
                "direct",
                2,
            ),
        )
        .await;
        schedule(&app.state).await;
        assert_eq!(
            app.state.torrents.get(&"6".repeat(40)).await.unwrap().state,
            TorrentState::Queued
        );
        assert!(!app.state.downloads.is_running(&"6".repeat(40)));
        assert_ne!(
            app.state.torrents.get(&"7".repeat(40)).await.unwrap().state,
            TorrentState::Queued
        );
        assert_eq!(mock.with_inner(|s| s.unlock_calls), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn auth_errors_flag_waiting_torrents_until_recovery() {
        // Audit M8 : jeton révoqué → erreur loguée une fois, aucun signal sur les torrents.
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        mock.with_inner(|s| {
            s.status_error = Some(("AUTH_BAD_APIKEY".into(), "bad key".into()));
        });
        let mut t = torrent(&"8".repeat(40), "waiting");
        t.uid = "uid-8".into();
        t.alldebrid_id = Some(830);
        t.state = TorrentState::Fetching;
        insert(&app, t).await;
        let mut done = torrent(&"9".repeat(40), "done");
        done.state = TorrentState::Completed;
        insert(&app, done).await;

        poll_ad(&app.state).await;
        let cur = app.state.torrents.get(&"8".repeat(40)).await.unwrap();
        assert_eq!(cur.state, TorrentState::Fetching);
        assert!(
            cur.ad_warning
                .as_deref()
                .unwrap()
                .contains("AUTH_BAD_APIKEY")
        );
        assert!(cur.stage_label().contains("Clé API AllDebrid refusée"));
        assert!(
            app.state
                .torrents
                .get(&"9".repeat(40))
                .await
                .unwrap()
                .ad_warning
                .is_none()
        );

        mock.with_inner(|s| {
            s.status_error = None;
            s.insert_magnet(830, &"8".repeat(40), "waiting", 4, vec![]);
        });
        poll_ad(&app.state).await;
        let cur = app.state.torrents.get(&"8".repeat(40)).await.unwrap();
        assert!(cur.ad_warning.is_none());
        assert!(cur.ad_ready);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn missing_status_code_is_unknown_then_error() {
        // Audit (bas) : `statusCode` absent valait 0 (« en préparation » à vie).
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let mut t = torrent(&"a".repeat(40), "no-code");
        t.uid = "uid-a".into();
        t.alldebrid_id = Some(840);
        t.state = TorrentState::Fetching;
        t.ad_status_code = 1;
        insert(&app, t).await;
        let h = TorrentHandle::new("a".repeat(40), "uid-a");
        let mut st = status(840, 0);
        st.status_code = None;
        st.status = None;

        apply_status(&app.state, &h, &st).await;
        let cur = app.state.torrents.get(&"a".repeat(40)).await.unwrap();
        assert_eq!(cur.state, TorrentState::Fetching);
        assert_eq!(cur.ad_status, "Statut AllDebrid inconnu");
        assert_eq!(cur.ad_status_code, 1);

        app.state
            .torrents
            .edit(&"a".repeat(40), |t| {
                t.status_unknown_since = Some(now() - crate::model::UNKNOWN_STATUS_TIMEOUT_SECS)
            })
            .await;
        apply_status(&app.state, &h, &st).await;
        let cur = app.state.torrents.get(&"a".repeat(40)).await.unwrap();
        assert_eq!(cur.state, TorrentState::Error);
        assert_eq!(cur.availability, Availability::Error);
    }
}
