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
        reconcile_download_limit(&state, false).await;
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

/// Applique la limite de téléchargements simultanés.
///
/// `pause_excess` n'est vrai que lors d'un abaissement effectif de la limite :
/// les torrents prêts ou actifs les plus récents au-delà de `max` sont alors
/// mis en pause (les téléchargements actifs sont interrompus) et marqués
/// `paused_by_limit`. Dans tous les cas, les torrents mis en pause au titre de
/// la limite sont repris, du plus ancien au plus récent, dans la limite des
/// places disponibles. Les pauses manuelles et les attentes d'envoi AllDebrid
/// ne sont jamais touchées.
pub async fn reconcile_download_limit(state: &Arc<AppState>, pause_excess: bool) {
    let max = state.config.read(|c| c.max_concurrent_downloads).await;

    if pause_excess {
        let mut candidates: Vec<(i64, String)> = state
            .torrents
            .read(|ts| {
                ts.filter(|t| t.limit_eligible())
                    .map(|t| (t.added_on, t.hash.clone()))
                    .collect()
            })
            .await;
        candidates.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        if candidates.len() > max {
            let hashes: Vec<String> = candidates.into_iter().skip(max).map(|(_, h)| h).collect();
            let mut paused: Vec<String> = Vec::new();
            state
                .torrents
                .update_many(&hashes, |t| {
                    if t.pause_by_limit() {
                        paused.push(t.hash.clone());
                        true
                    } else {
                        false
                    }
                })
                .await;
            if !paused.is_empty() {
                state.downloads.interrupt_many(&paused);
                state.log(
                    "INFO",
                    format!(
                        "Limite de téléchargements simultanés atteinte : {} torrent(s) mis en pause",
                        paused.len()
                    ),
                );
            }
        }
    }

    // Places restantes hors torrents prêts/actifs non en pause : les torrents
    // mis en pause par la limite reprennent du plus ancien au plus récent.
    let occupied = state
        .torrents
        .read(|ts| ts.filter(|t| t.limit_eligible()).count())
        .await;
    let mut remaining = max.saturating_sub(occupied);
    if remaining == 0 {
        return;
    }
    let mut limit_paused: Vec<(i64, String)> = state
        .torrents
        .read(|ts| {
            ts.filter(|t| t.is_limit_paused())
                .map(|t| (t.added_on, t.hash.clone()))
                .collect()
        })
        .await;
    if limit_paused.is_empty() {
        return;
    }
    limit_paused.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let hashes: Vec<String> = limit_paused.into_iter().map(|(_, h)| h).collect();
    let mut resumed = 0usize;
    state
        .torrents
        .update_many(&hashes, |t| {
            if remaining == 0 {
                return false;
            }
            if t.resume_by_limit() {
                remaining -= 1;
                resumed += 1;
                true
            } else {
                false
            }
        })
        .await;
    if resumed > 0 {
        state.log(
            "INFO",
            format!("Limite de téléchargements simultanés : {resumed} torrent(s) repris"),
        );
    }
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
mod tests;
