use crate::alldebrid::AdUserInfo;
use crate::auth::{cookie_value, is_authenticated};
use crate::config::{CategoryConfig, absolutize, normalize_extensions};
use crate::manager::refresh_alldebrid_user;
use crate::model::{Availability, Torrent, TorrentState, now};
use crate::ops::{self, AddOptions};
use crate::state::{AppState, LogEntry};
use axum::Json;
use axum::extract::Query;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;

pub async fn me(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Json<Value> {
    let authed = is_authenticated(&state, &headers).await;
    let username = if authed {
        Some(state.config.read().await.web_username.clone())
    } else {
        None
    };
    Json(json!({
        "authenticated": authed,
        "username": username,
        "version": env!("CARGO_PKG_VERSION")
    }))
}

#[derive(Serialize)]
pub struct TorrentView {
    #[serde(flatten)]
    torrent: Torrent,
    progress: f64,
    eta_seconds: Option<u64>,
    qbit_state: &'static str,
    age_seconds: i64,
    files_done: usize,
    files_total: usize,
    stage: String,
}

impl TorrentView {
    fn from_torrent(t: &Torrent) -> Self {
        let stage = match t.state {
            TorrentState::Completed => "Terminé".to_string(),
            TorrentState::Paused => "En pause".to_string(),
            TorrentState::Error => {
                if t.availability == Availability::Unavailable {
                    "Indisponible".to_string()
                } else {
                    "Erreur".to_string()
                }
            }
            TorrentState::Queued => {
                if t.ad_ready && t.files_fetched {
                    "En attente d'un créneau de téléchargement".to_string()
                } else {
                    "En attente".to_string()
                }
            }
            TorrentState::Fetching => {
                if t.ad_ready && !t.files_fetched {
                    "Récupération des fichiers AllDebrid…".to_string()
                } else if t.ad_status.starts_with("Envoi") {
                    "Envoi à AllDebrid…".to_string()
                } else if t.alldebrid_id.is_none() {
                    "En attente d'AllDebrid…".to_string()
                } else {
                    let mut s = format!(
                        "AllDebrid : {}",
                        if t.ad_status.trim().is_empty() {
                            "en file"
                        } else {
                            t.ad_status.trim()
                        }
                    );
                    if let Some(seed) = t.seeders {
                        s.push_str(&format!(" · {seed} pair(s)"));
                    }
                    if t.total_size > 0 && t.ad_downloaded > 0 {
                        let pct = (t.ad_downloaded as f64 / t.total_size as f64 * 100.0)
                            .clamp(0.0, 100.0);
                        s.push_str(&format!(" · {pct:.0}%"));
                    }
                    s
                }
            }
            TorrentState::Downloading => {
                let selected = t.files.iter().filter(|f| f.selected).count();
                if selected > 1 {
                    "Téléchargement des fichiers…".to_string()
                } else {
                    "Téléchargement en cours".to_string()
                }
            }
        };
        let files_total = t.files.iter().filter(|f| f.selected).count();
        let files_done = t
            .files
            .iter()
            .filter(|f| f.selected && f.status == crate::model::FileStatus::Done)
            .count();
        Self {
            progress: t.progress(),
            eta_seconds: t.eta_seconds(),
            qbit_state: t.qbit_state(),
            age_seconds: (now() - t.added_on).max(0),
            files_done,
            files_total,
            stage,
            torrent: t.clone(),
        }
    }
}

#[derive(Serialize)]
pub struct Overview {
    total: usize,
    active: usize,
    downloading: usize,
    fetching: usize,
    queued: usize,
    paused: usize,
    completed: usize,
    unavailable: usize,
    errored: usize,
    dl_speed: u64,
    downloaded: u64,
    free_space: u64,
    total_space: u64,
    default_save_path: String,
    ad_configured: bool,
    ad_user: Option<AdUserInfo>,
    ad_user_error: Option<String>,
    version: String,
    server_time: i64,
}

#[derive(Serialize)]
pub struct Dashboard {
    overview: Overview,
    torrents: Vec<TorrentView>,
}

fn disk_space(path: &str) -> (u64, u64) {
    let p = std::path::Path::new(path);
    let free = fs4::available_space(p)
        .or_else(|_| fs4::available_space("."))
        .unwrap_or(0);
    let total = fs4::total_space(p)
        .or_else(|_| fs4::total_space("."))
        .unwrap_or(0);
    (free, total)
}

pub async fn dashboard(State(state): State<Arc<AppState>>) -> Json<Dashboard> {
    let cfg = state.config.read().await.clone();
    let (mut views, counts, dl_speed, downloaded) = {
        let map = state.torrents.read().await;
        let views: Vec<TorrentView> = map.values().map(TorrentView::from_torrent).collect();
        let total = map.len();
        let downloading = map
            .values()
            .filter(|t| t.state == TorrentState::Downloading)
            .count();
        let fetching = map
            .values()
            .filter(|t| t.state == TorrentState::Fetching)
            .count();
        let queued = map
            .values()
            .filter(|t| t.state == TorrentState::Queued)
            .count();
        let paused = map
            .values()
            .filter(|t| t.state == TorrentState::Paused)
            .count();
        let completed = map
            .values()
            .filter(|t| t.state == TorrentState::Completed)
            .count();
        let unavailable = map
            .values()
            .filter(|t| t.availability == Availability::Unavailable)
            .count();
        let errored = map
            .values()
            .filter(|t| {
                t.state == TorrentState::Error && t.availability != Availability::Unavailable
            })
            .count();
        let dl_speed: u64 = map
            .values()
            .filter(|t| t.state == TorrentState::Downloading)
            .map(|t| t.dlspeed)
            .sum();
        let downloaded: u64 = map.values().map(|t| t.downloaded).sum();
        (
            views,
            (
                total,
                downloading,
                fetching,
                queued,
                paused,
                completed,
                unavailable,
                errored,
            ),
            dl_speed,
            downloaded,
        )
    };
    views.sort_by(|a, b| {
        b.torrent
            .added_on
            .cmp(&a.torrent.added_on)
            .then_with(|| a.torrent.name.cmp(&b.torrent.name))
    });
    let (free_space, total_space) = disk_space(&cfg.default_save_path);
    let ad_user = state.alldebrid_user.read().await.clone();
    let ad_user_error = state.alldebrid_user_error.read().await.clone();
    let (total, downloading, fetching, queued, paused, completed, unavailable, errored) = counts;
    Json(Dashboard {
        overview: Overview {
            total,
            active: downloading + fetching,
            downloading,
            fetching,
            queued,
            paused,
            completed,
            unavailable,
            errored,
            dl_speed,
            downloaded,
            free_space,
            total_space,
            default_save_path: cfg.default_save_path.clone(),
            ad_configured: !cfg.alldebrid_token.trim().is_empty(),
            ad_user,
            ad_user_error,
            version: env!("CARGO_PKG_VERSION").to_string(),
            server_time: now(),
        },
        torrents: views,
    })
}

#[derive(Deserialize)]
pub struct StatsQuery {
    #[serde(default = "default_stats_range")]
    range: i64,
}

fn default_stats_range() -> i64 {
    86_400
}

pub async fn statistics(
    State(state): State<Arc<AppState>>,
    Query(query): Query<StatsQuery>,
) -> Json<Value> {
    let range = query.range.clamp(3_600, 365 * 24 * 3_600);
    let since = now() - range;
    // ~720 points maximum, jamais moins que la période d'échantillonnage (10 s).
    let bucket = (range / 720).max(10);
    let samples = state.stats_samples(since, bucket).await;
    let (history, totals) = state.history(since).await;
    Json(json!({
        "range": range,
        "bucket": bucket,
        "samples": samples,
        "history": history,
        "totals": totals
    }))
}

#[derive(Serialize)]
pub struct CategoryView {
    name: String,
    save_path: String,
}

#[derive(Serialize)]
pub struct SettingsView {
    listen_addr: String,
    listen_port: u16,
    web_username: String,
    web_password_set: bool,
    alldebrid_token_set: bool,
    alldebrid_token_hint: String,
    default_save_path: String,
    categories: Vec<CategoryView>,
    max_concurrent_downloads: usize,
    download_parallelism: usize,
    ad_poll_interval_secs: u64,
    allowed_extensions: Vec<String>,
    exclude_samples: bool,
    add_paused_default: bool,
    auto_retry_unavailable: bool,
    auto_retry_interval_secs: u64,
    data_dir: String,
    version: String,
    alldebrid_user: Option<AdUserInfo>,
    alldebrid_user_error: Option<String>,
}

async fn build_settings(state: &Arc<AppState>) -> SettingsView {
    let cfg = state.config.read().await.clone();
    let token = cfg.alldebrid_token.trim();
    let hint = if token.is_empty() {
        String::new()
    } else {
        let tail: String = token
            .chars()
            .rev()
            .take(4)
            .collect::<Vec<char>>()
            .into_iter()
            .rev()
            .collect();
        format!("••••••{tail}")
    };
    let categories = cfg
        .categories
        .iter()
        .map(|(name, c)| CategoryView {
            name: name.clone(),
            save_path: c.save_path.clone(),
        })
        .collect();
    let user = state.alldebrid_user.read().await.clone();
    let user_error = state.alldebrid_user_error.read().await.clone();
    let web_password_set = cfg.has_web_password();
    SettingsView {
        listen_addr: cfg.listen_addr,
        listen_port: cfg.listen_port,
        web_username: cfg.web_username,
        web_password_set,
        alldebrid_token_set: !token.is_empty(),
        alldebrid_token_hint: hint,
        default_save_path: cfg.default_save_path,
        categories,
        max_concurrent_downloads: cfg.max_concurrent_downloads,
        download_parallelism: cfg.download_parallelism,
        ad_poll_interval_secs: cfg.ad_poll_interval_secs,
        allowed_extensions: cfg.allowed_extensions,
        exclude_samples: cfg.exclude_samples,
        add_paused_default: cfg.add_paused_default,
        auto_retry_unavailable: cfg.auto_retry_unavailable,
        auto_retry_interval_secs: cfg.auto_retry_interval_secs,
        data_dir: state.data_dir.to_string_lossy().to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        alldebrid_user: user,
        alldebrid_user_error: user_error,
    }
}

pub async fn settings_get(State(state): State<Arc<AppState>>) -> Json<SettingsView> {
    Json(build_settings(&state).await)
}

#[derive(Deserialize, Default)]
pub struct CategoryInput {
    #[serde(default)]
    name: String,
    #[serde(default)]
    save_path: String,
}

#[derive(Deserialize, Default)]
pub struct UpdateSettings {
    alldebrid_token: Option<String>,
    clear_alldebrid_token: Option<bool>,
    web_username: Option<String>,
    web_password: Option<String>,
    default_save_path: Option<String>,
    categories: Option<Vec<CategoryInput>>,
    max_concurrent_downloads: Option<usize>,
    download_parallelism: Option<usize>,
    ad_poll_interval_secs: Option<u64>,
    allowed_extensions: Option<Vec<String>>,
    exclude_samples: Option<bool>,
    add_paused_default: Option<bool>,
    auto_retry_unavailable: Option<bool>,
    auto_retry_interval_secs: Option<u64>,
    listen_addr: Option<String>,
    listen_port: Option<u16>,
}

pub async fn settings_update(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(upd): Json<UpdateSettings>,
) -> Json<SettingsView> {
    let mut token_changed = false;
    let mut token_cleared = false;
    let mut credentials_changed = false;
    let mut password_error: Option<String> = None;
    {
        let mut cfg = state.config.write().await;
        if let Some(tok) = upd.alldebrid_token {
            let t = tok.trim().to_string();
            if !t.is_empty() && t != cfg.alldebrid_token {
                cfg.alldebrid_token = t;
                token_changed = true;
                token_cleared = false;
            }
        }
        if upd.clear_alldebrid_token == Some(true) && !cfg.alldebrid_token.is_empty() {
            cfg.alldebrid_token.clear();
            token_changed = true;
            token_cleared = true;
        }
        if let Some(u) = upd.web_username {
            let u = u.trim();
            if !u.is_empty() && u != cfg.web_username {
                cfg.web_username = u.to_string();
                credentials_changed = true;
            }
        }
        if let Some(p) = upd.web_password
            && !p.is_empty()
        {
            match cfg.set_web_password(&p) {
                Ok(()) => credentials_changed = true,
                Err(e) => password_error = Some(e),
            }
        }
        if let Some(sp) = upd.default_save_path
            && !sp.trim().is_empty()
        {
            cfg.default_save_path = absolutize(sp.trim());
        }
        if let Some(cats) = upd.categories {
            let mut map = std::collections::BTreeMap::new();
            for c in cats {
                let name = c.name.trim().to_string();
                if name.is_empty() {
                    continue;
                }
                let sp = c.save_path.trim();
                let save_path = if sp.is_empty() {
                    String::new()
                } else {
                    absolutize(sp)
                };
                map.insert(name, CategoryConfig { save_path });
            }
            cfg.categories = map;
        }
        if let Some(m) = upd.max_concurrent_downloads {
            cfg.max_concurrent_downloads = m.clamp(1, 20);
        }
        if let Some(p) = upd.download_parallelism {
            cfg.download_parallelism = p.clamp(1, 8);
        }
        if let Some(i) = upd.ad_poll_interval_secs {
            cfg.ad_poll_interval_secs = i.clamp(1, 60);
        }
        if let Some(exts) = upd.allowed_extensions {
            cfg.allowed_extensions = normalize_extensions(&exts);
        }
        if let Some(b) = upd.exclude_samples {
            cfg.exclude_samples = b;
        }
        if let Some(b) = upd.add_paused_default {
            cfg.add_paused_default = b;
        }
        if let Some(b) = upd.auto_retry_unavailable {
            cfg.auto_retry_unavailable = b;
        }
        if let Some(i) = upd.auto_retry_interval_secs {
            cfg.auto_retry_interval_secs = i.clamp(60, 7 * 24 * 3600);
        }
        if let Some(a) = upd.listen_addr {
            let a = a.trim();
            if !a.is_empty() {
                cfg.listen_addr = a.to_string();
            }
        }
        if let Some(p) = upd.listen_port
            && p > 0
        {
            cfg.listen_port = p;
        }
    }
    state.save_config().await;
    if let Some(err) = password_error {
        state.log(
            "ERROR",
            format!("Hachage du mot de passe impossible : {err}"),
        );
    }
    if credentials_changed {
        let current = cookie_value(&headers, "SID");
        let mut sessions = state.sessions.write().await;
        if let Some(cur) = current {
            sessions.retain(|k, _| k == &cur);
        } else {
            sessions.clear();
        }
        drop(sessions);
        state.log(
            "INFO",
            "Identifiants de connexion modifiés : les autres sessions ont été révoquées",
        );
    }
    if token_changed {
        if token_cleared {
            *state.alldebrid_user.write().await = None;
            *state.alldebrid_user_error.write().await = None;
            state.log("INFO", "Jeton API AllDebrid supprimé");
        } else {
            state.log("INFO", "Jeton API AllDebrid mis à jour");
            refresh_alldebrid_user(&state).await;
        }
    }
    state.log("INFO", "Réglages mis à jour");
    state.rid.fetch_add(1, Ordering::Relaxed);
    state.notify_worker();
    Json(build_settings(&state).await)
}

#[derive(Deserialize, Default)]
pub struct TestRequest {
    #[serde(default)]
    token: Option<String>,
}

pub async fn alldebrid_test(
    State(state): State<Arc<AppState>>,
    Json(req): Json<TestRequest>,
) -> Json<Value> {
    let provided = req
        .token
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let using_current = provided.is_none();
    let token = match provided {
        Some(t) => t,
        None => state.config.read().await.alldebrid_token.trim().to_string(),
    };
    if token.is_empty() {
        return Json(json!({"ok": false, "error": "Aucun jeton API AllDebrid fourni"}));
    }
    let ad = state.alldebrid(token);
    match ad.user().await {
        Ok(user) => {
            if using_current {
                *state.alldebrid_user.write().await = Some(user.clone());
                *state.alldebrid_user_error.write().await = None;
            }
            state.log(
                "INFO",
                format!(
                    "Test AllDebrid réussi : {} (premium: {})",
                    user.username, user.is_premium
                ),
            );
            Json(json!({"ok": true, "user": user}))
        }
        Err(e) => {
            let msg = e.to_string();
            if using_current {
                *state.alldebrid_user_error.write().await = Some(msg.clone());
            }
            state.log("WARN", format!("Test AllDebrid échoué : {msg}"));
            Json(json!({"ok": false, "error": msg}))
        }
    }
}

pub async fn pin_start(State(state): State<Arc<AppState>>) -> Json<Value> {
    let ad = state.alldebrid("");
    match ad.pin_get().await {
        Ok(pin) => {
            state.log("INFO", "Code PIN AllDebrid généré");
            let resp = json!({
                "ok": true,
                "pin": pin.pin,
                "user_url": pin.user_url,
                "expires_in": pin.expires_in,
                "base_url": pin.base_url
            });
            *state.pin_pending.write().await = Some(pin);
            Json(resp)
        }
        Err(e) => Json(json!({"ok": false, "error": e.to_string()})),
    }
}

pub async fn pin_check(State(state): State<Arc<AppState>>) -> Response {
    let Some(pending) = state.pin_pending.read().await.clone() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": "Aucun code PIN en attente"})),
        )
            .into_response();
    };
    let ad = state.alldebrid("");
    match ad.pin_check(&pending.pin, &pending.check).await {
        Ok(res) => {
            if res.activated {
                if let Some(key) = res.apikey.filter(|k| !k.trim().is_empty()) {
                    {
                        let mut cfg = state.config.write().await;
                        cfg.alldebrid_token = key.trim().to_string();
                    }
                    state.save_config().await;
                    *state.pin_pending.write().await = None;
                    state.log("INFO", "Compte AllDebrid lié via le code PIN");
                    refresh_alldebrid_user(&state).await;
                    let user = state.alldebrid_user.read().await.clone();
                    let err = state.alldebrid_user_error.read().await.clone();
                    return Json(json!({
                        "ok": true,
                        "activated": true,
                        "user": user,
                        "error": err
                    }))
                    .into_response();
                }
                return Json(json!({
                    "ok": false,
                    "activated": true,
                    "error": "AllDebrid n'a pas retourné de jeton API"
                }))
                .into_response();
            }
            Json(json!({
                "ok": true,
                "activated": false,
                "expires_in": res.expires_in
            }))
            .into_response()
        }
        Err(e) => {
            if e.code.starts_with("PIN_") {
                *state.pin_pending.write().await = None;
            }
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"ok": false, "error": e.to_string()})),
            )
                .into_response()
        }
    }
}

#[derive(Deserialize, Default)]
pub struct UiAddRequest {
    #[serde(default)]
    magnet: String,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    save_path: Option<String>,
    #[serde(default)]
    tags: Option<String>,
    #[serde(default)]
    paused: Option<bool>,
}

pub async fn ui_add_torrent(
    State(state): State<Arc<AppState>>,
    Json(req): Json<UiAddRequest>,
) -> Response {
    let lines: Vec<String> = req
        .magnet
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": "Aucun lien fourni"})),
        )
            .into_response();
    }
    let opts = AddOptions {
        category: req.category.unwrap_or_default(),
        tags: req.tags.unwrap_or_default(),
        save_path: req.save_path.unwrap_or_default(),
        paused: req.paused,
    };
    let mut hashes = Vec::new();
    let mut errors = Vec::new();
    for line in lines {
        match ops::add_any(&state, &line, opts.clone()).await {
            Ok(h) => hashes.push(h),
            Err(e) => errors.push(e),
        }
    }
    let ok = !hashes.is_empty();
    let status = if ok {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    (
        status,
        Json(json!({
            "ok": ok,
            "added": hashes.len(),
            "hashes": hashes,
            "errors": errors
        })),
    )
        .into_response()
}

#[derive(Deserialize, Default)]
pub struct UiDirectAddRequest {
    url: String,
    #[serde(default)]
    filename: Option<String>,
    #[serde(default)]
    size: u64,
    #[serde(default = "default_direct_via")]
    via: String,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    save_path: Option<String>,
    #[serde(default)]
    subfolder: Option<String>,
    #[serde(default)]
    tags: Option<String>,
    #[serde(default)]
    paused: Option<bool>,
    #[serde(default)]
    extract: bool,
    #[serde(default)]
    extract_extensions: Vec<String>,
}

fn default_direct_via() -> String {
    "direct".to_string()
}

pub async fn ui_add_direct(
    State(state): State<Arc<AppState>>,
    Json(req): Json<UiDirectAddRequest>,
) -> Response {
    let filename = req.filename.unwrap_or_else(|| {
        url::Url::parse(req.url.trim())
            .ok()
            .and_then(|u| {
                if let Some(filename) = u.query_pairs().find_map(|(key, value)| {
                    (key == "filename" && !value.trim().is_empty()).then(|| value.into_owned())
                }) {
                    return Some(filename);
                }
                u.path_segments()
                    .and_then(|mut s| s.next_back())
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_else(|| "download".to_string())
    });
    let category = req.category.unwrap_or_default();
    let save_path = if let Some(subfolder) = req.subfolder.filter(|s| !s.trim().is_empty()) {
        let base = state.config.read().await.resolve_save_path(&category, "");
        match crate::config::safe_join(std::path::Path::new(&base), subfolder.trim()) {
            Some(path) => path.to_string_lossy().to_string(),
            None => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"ok": false, "error": "Sous-dossier invalide"})),
                )
                    .into_response();
            }
        }
    } else {
        req.save_path.unwrap_or_default()
    };
    let opts = AddOptions {
        category,
        tags: req.tags.unwrap_or_default(),
        save_path,
        paused: req.paused,
    };
    match ops::add_direct(
        &state,
        &req.url,
        &filename,
        req.size,
        &req.via,
        opts,
        req.extract,
        req.extract_extensions,
    )
    .await
    {
        Ok(hash) => Json(json!({"ok": true, "hash": hash})).into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": error})),
        )
            .into_response(),
    }
}

pub async fn ui_retry(State(state): State<Arc<AppState>>, Path(hash): Path<String>) -> Response {
    match ops::retry_torrent(&state, &hash).await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": e})),
        )
            .into_response(),
    }
}

pub async fn ui_logs(State(state): State<Arc<AppState>>) -> Json<Vec<LogEntry>> {
    let logs: Vec<LogEntry> = state
        .logs
        .lock()
        .map(|l| l.iter().cloned().collect())
        .unwrap_or_default();
    Json(logs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alldebrid::AdUserInfo;
    use crate::config::CategoryConfig;
    use crate::model::{FileStatus, Torrent, TorrentFile};
    use crate::test_support::{
        MockAd, TestApp, body_json, body_text, get_req, post_empty, post_form, post_json, send,
        test_password,
    };
    use uuid::Uuid;

    fn torrent(hash: &str, name: &str) -> Torrent {
        Torrent {
            uid: Uuid::new_v4().to_string(),
            hash: hash.to_string(),
            name: name.to_string(),
            added_on: 100,
            last_activity: 100,
            ..Default::default()
        }
    }

    async fn insert(app: &TestApp, t: Torrent) {
        app.state.torrents.write().await.insert(t.hash.clone(), t);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn me_public_endpoint_reflects_session() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();

        let resp = send(&router, get_req("/api/ui/me", None)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let v = body_json(resp).await;
        assert_eq!(v["authenticated"], false);
        assert!(v["username"].is_null());
        assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));

        let cookie = app.session_cookie().await;
        let resp = send(&router, get_req("/api/ui/me", Some(&cookie))).await;
        let v = body_json(resp).await;
        assert_eq!(v["authenticated"], true);
        assert_eq!(v["username"], "admin");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn statistics_returns_history_and_bucketed_samples() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let cookie = app.session_cookie().await;

        let mut done = torrent(&"a".repeat(40), "finished");
        done.state = TorrentState::Completed;
        done.category = "tv".into();
        done.size = 4096;
        done.added_on = now() - 600;
        done.ready_on = Some(now() - 300);
        done.completion_on = Some(now() - 60);
        app.state.record_completion(&done).await;
        // Idempotent : la même complétion n'est comptée qu'une fois.
        app.state.record_completion(&done).await;
        // Un torrent non terminé n'entre pas dans l'historique.
        app.state
            .record_completion(&torrent(&"b".repeat(40), "pending"))
            .await;
        app.state.record_stats_sample().await;

        let resp = send(
            &router,
            get_req("/api/ui/statistics?range=86400", Some(&cookie)),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let v = body_json(resp).await;
        assert_eq!(v["range"], 86400);
        assert_eq!(v["bucket"], 120);
        let history = v["history"].as_array().unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0]["name"], "finished");
        assert_eq!(history[0]["category"], "tv");
        assert_eq!(history[0]["size"], 4096);
        assert!(history[0]["ready_on"].as_i64().is_some());
        assert_eq!(v["totals"]["count"], 1);
        assert_eq!(v["totals"]["bytes"], 4096);
        let samples = v["samples"].as_array().unwrap();
        assert_eq!(samples.len(), 1);
        assert!(samples[0]["speed_max"].as_u64().is_some());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dashboard_overview_counts_stages_and_sorting() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let cookie = app.session_cookie().await;

        // Tableau de bord vide
        let resp = send(&router, get_req("/api/ui/dashboard", Some(&cookie))).await;
        let v = body_json(resp).await;
        assert_eq!(v["overview"]["total"], 0);
        assert_eq!(v["overview"]["active"], 0);
        assert_eq!(v["overview"]["ad_configured"], true);
        assert!(v["overview"]["ad_user"].is_null());
        assert_eq!(v["overview"]["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(
            v["overview"]["default_save_path"],
            app.state.config.read().await.default_save_path.as_str()
        );
        assert!(v["overview"]["free_space"].as_u64().is_some());
        assert!(v["overview"]["total_space"].as_u64().is_some());
        assert_eq!(v["torrents"].as_array().unwrap().len(), 0);

        // Torrents de tous états
        let h = |c: char| c.to_string().repeat(40);

        let mut fetching = torrent(&h('1'), "fetching");
        fetching.state = TorrentState::Fetching;
        fetching.availability = Availability::DebridDownloading;
        fetching.alldebrid_id = Some(100);
        fetching.ad_status = "Downloading".into();
        fetching.ad_downloaded = 50;
        fetching.total_size = 100;
        fetching.seeders = Some(7);
        fetching.added_on = 100;

        let mut downloading = torrent(&h('2'), "downloading");
        downloading.state = TorrentState::Downloading;
        downloading.availability = Availability::Available;
        downloading.size = 1000;
        downloading.total_size = 1000;
        downloading.downloaded = 600;
        downloading.dlspeed = 300;
        downloading.added_on = 200;
        downloading.files = vec![
            TorrentFile {
                name: "a".into(),
                rel_path: "a".into(),
                size: 600,
                selected: true,
                downloaded: 600,
                status: FileStatus::Done,
                link: "l".into(),
                link_via: "alldebrid".into(),
                error: None,
            },
            TorrentFile {
                name: "b".into(),
                rel_path: "b".into(),
                size: 400,
                selected: true,
                downloaded: 0,
                status: FileStatus::Downloading,
                link: "l".into(),
                link_via: "alldebrid".into(),
                error: None,
            },
            TorrentFile {
                name: "c".into(),
                rel_path: "c".into(),
                size: 10,
                selected: false,
                downloaded: 0,
                status: FileStatus::Skipped,
                link: "l".into(),
                link_via: "alldebrid".into(),
                error: None,
            },
        ];

        let mut queued = torrent(&h('3'), "queued");
        queued.state = TorrentState::Queued;
        queued.ad_ready = true;
        queued.files_fetched = true;
        queued.added_on = 300;

        let mut paused = torrent(&h('4'), "paused");
        paused.state = TorrentState::Paused;
        paused.paused = true;
        paused.added_on = 400;

        let mut completed = torrent(&h('5'), "completed");
        completed.state = TorrentState::Completed;
        completed.availability = Availability::Available;
        completed.size = 500;
        completed.downloaded = 500;
        completed.added_on = 500;

        let mut unavailable = torrent(&h('6'), "unavailable");
        unavailable.state = TorrentState::Error;
        unavailable.availability = Availability::Unavailable;
        unavailable.error = Some("no peer".into());
        unavailable.added_on = 600;

        let mut errored = torrent(&h('7'), "errored");
        errored.state = TorrentState::Error;
        errored.availability = Availability::Error;
        errored.error = Some("boom".into());
        errored.added_on = 700;

        for t in [
            fetching,
            downloading,
            queued,
            paused,
            completed,
            unavailable,
            errored,
        ] {
            insert(&app, t).await;
        }
        *app.state.alldebrid_user.write().await = Some(AdUserInfo {
            username: "mockuser".into(),
            email: "mock@example.com".into(),
            is_premium: true,
            is_trial: false,
            premium_until: 1_999_999_999,
            fidelity_points: 42,
        });

        let resp = send(&router, get_req("/api/ui/dashboard", Some(&cookie))).await;
        let v = body_json(resp).await;
        let ov = &v["overview"];
        assert_eq!(ov["total"], 7);
        assert_eq!(ov["active"], 2);
        assert_eq!(ov["downloading"], 1);
        assert_eq!(ov["fetching"], 1);
        assert_eq!(ov["queued"], 1);
        assert_eq!(ov["paused"], 1);
        assert_eq!(ov["completed"], 1);
        assert_eq!(ov["unavailable"], 1);
        assert_eq!(ov["errored"], 1);
        assert_eq!(ov["dl_speed"], 300);
        assert_eq!(ov["downloaded"], 600 + 500);
        assert_eq!(ov["ad_user"]["username"], "mockuser");
        assert_eq!(ov["ad_user"]["is_premium"], true);
        assert!(ov["ad_user_error"].is_null());

        let list = v["torrents"].as_array().unwrap();
        assert_eq!(list.len(), 7);
        // Tri added_on décroissant
        assert_eq!(list[0]["name"], "errored");
        assert_eq!(list[6]["name"], "fetching");

        let find = |name: &str| -> &Value { list.iter().find(|t| t["name"] == name).unwrap() };

        let f = find("fetching");
        assert_eq!(f["stage"], "AllDebrid : Downloading · 7 pair(s) · 50%");
        assert_eq!(f["qbit_state"], "downloading");
        assert!(f["eta_seconds"].is_null());
        assert!(f["age_seconds"].as_i64().unwrap() >= 0);

        let d = find("downloading");
        assert!((d["progress"].as_f64().unwrap() - 0.6).abs() < 1e-9);
        assert_eq!(d["eta_seconds"], 1);
        assert_eq!(d["qbit_state"], "downloading");
        assert_eq!(d["files_done"], 1);
        assert_eq!(d["files_total"], 2);
        assert_eq!(d["stage"], "Téléchargement des fichiers…");

        assert_eq!(
            find("queued")["stage"],
            "En attente d'un créneau de téléchargement"
        );
        assert_eq!(find("paused")["stage"], "En pause");
        assert_eq!(find("completed")["stage"], "Terminé");
        assert_eq!(find("completed")["progress"], 1.0);
        assert_eq!(find("completed")["qbit_state"], "pausedUP");
        assert_eq!(find("unavailable")["stage"], "Indisponible");
        assert_eq!(find("errored")["stage"], "Erreur");
        assert_eq!(find("errored")["qbit_state"], "error");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn settings_get_masks_secrets_and_update_validates() {
        let mock = MockAd::start().await;
        let mut cfg = crate::config::Config::default();
        cfg.alldebrid_token = "abcdef123456".into();
        cfg.categories.insert(
            "tv".into(),
            CategoryConfig {
                save_path: "/downloads/tv".into(),
            },
        );
        let app = TestApp::with_config(&mock, Some(cfg)).await;
        let router = app.router();
        let cookie = app.session_cookie().await;

        let resp = send(&router, get_req("/api/ui/settings", Some(&cookie))).await;
        let v = body_json(resp).await;
        assert_eq!(v["alldebrid_token_set"], true);
        assert_eq!(v["alldebrid_token_hint"], "••••••3456");
        assert!(!v.to_string().contains("abcdef123456"));
        assert!(v.get("web_password").is_none());
        assert_eq!(v["web_password_set"], true);
        assert_eq!(v["web_username"], "admin");
        assert_eq!(v["categories"][0]["name"], "tv");
        assert_eq!(v["categories"][0]["save_path"], "/downloads/tv");
        assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(v["data_dir"], app.state.data_dir.to_string_lossy().as_ref());

        let payload = json!({
            "alldebrid_token": "new-token",
            "web_username": "  root  ",
            "web_password": "",
            "default_save_path": "relative-downloads",
            "categories": [
                {"name": "tv", "save_path": "relative/tv"},
                {"name": "movies", "save_path": ""},
                {"name": "   ", "save_path": "ignored"}
            ],
            "max_concurrent_downloads": 999,
            "download_parallelism": 0,
            "ad_poll_interval_secs": 0,
            "auto_retry_interval_secs": 1,
            "allowed_extensions": [".MKV, mp4", "mkv"],
            "exclude_samples": true,
            "add_paused_default": true,
            "auto_retry_unavailable": true,
            "listen_addr": "127.0.0.1",
            "listen_port": 4000
        });
        let resp = send(
            &router,
            post_json("/api/ui/settings", Some(&cookie), &payload),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let v = body_json(resp).await;
        assert_eq!(v["alldebrid_token_set"], true);
        assert_eq!(v["alldebrid_token_hint"], "••••••oken");
        assert_eq!(v["alldebrid_user"]["username"], "mockuser");
        assert_eq!(v["web_username"], "root");
        assert_eq!(v["web_password_set"], true);
        assert!(
            v["default_save_path"]
                .as_str()
                .unwrap()
                .ends_with("relative-downloads")
        );
        assert_eq!(v["categories"].as_array().unwrap().len(), 2);
        assert_eq!(v["categories"][0]["name"], "movies");
        assert_eq!(v["categories"][0]["save_path"], "");
        assert!(
            v["categories"][1]["save_path"]
                .as_str()
                .unwrap()
                .ends_with("relative/tv")
        );
        assert_eq!(v["max_concurrent_downloads"], 20);
        assert_eq!(v["download_parallelism"], 1);
        assert_eq!(v["ad_poll_interval_secs"], 1);
        assert_eq!(v["auto_retry_interval_secs"], 60);
        assert_eq!(v["allowed_extensions"], json!(["mkv", "mp4"]));
        assert_eq!(v["exclude_samples"], true);
        assert_eq!(v["add_paused_default"], true);
        assert_eq!(v["auto_retry_unavailable"], true);
        assert_eq!(v["listen_addr"], "127.0.0.1");
        assert_eq!(v["listen_port"], 4000);
        {
            let cfg = app.state.config.read().await;
            assert!(cfg.web_password.is_empty());
            assert!(cfg.verify_web_password(test_password()));
            assert_eq!(cfg.alldebrid_token, "new-token");
        }
        let persisted = crate::config::Config::load(&app.state.config_path);
        assert_eq!(persisted.alldebrid_token, "new-token");
        assert_eq!(persisted.listen_port, 4000);
        let logs = app.state.logs.lock().unwrap().clone();
        assert!(
            logs.iter()
                .any(|l| l.message.contains("Réglages mis à jour"))
        );
        assert!(
            logs.iter()
                .any(|l| l.message.contains("Jeton API AllDebrid mis à jour"))
        );

        // Suppression du jeton, mot de passe et valeurs ignorées
        let payload = json!({
            "clear_alldebrid_token": true,
            "web_password": "secret",
            "listen_addr": "   ",
            "listen_port": 0
        });
        let resp = send(
            &router,
            post_json("/api/ui/settings", Some(&cookie), &payload),
        )
        .await;
        let v = body_json(resp).await;
        assert_eq!(v["alldebrid_token_set"], false);
        assert_eq!(v["alldebrid_token_hint"], "");
        assert!(v["alldebrid_user"].is_null());
        assert_eq!(v["listen_addr"], "127.0.0.1");
        assert_eq!(v["listen_port"], 4000);
        {
            let cfg = app.state.config.read().await;
            assert!(cfg.alldebrid_token.is_empty());
            assert!(cfg.web_password.is_empty());
            assert!(cfg.verify_web_password("secret"));
            assert!(!cfg.verify_web_password(test_password()));
        }
        let raw_config = std::fs::read_to_string(&app.state.config_path).unwrap();
        assert!(!raw_config.contains("secret"));
        assert!(raw_config.contains("$argon2"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn changing_password_revokes_other_sessions_but_keeps_current() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let current_cookie = app.session_cookie().await;
        let other_cookie = app.session_cookie().await;
        assert_ne!(current_cookie, other_cookie);
        // Avant changement : les deux sessions sont valides.
        assert_eq!(
            send(&router, get_req("/api/ui/me", Some(&other_cookie)))
                .await
                .status(),
            StatusCode::OK
        );

        let resp = send(
            &router,
            post_json(
                "/api/ui/settings",
                Some(&current_cookie),
                &json!({"web_password": "nouveau-mot-de-passe"}),
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let _ = body_json(resp).await;

        // La session courante reste valide, l'autre est révoquée.
        let resp = send(&router, get_req("/api/ui/me", Some(&current_cookie))).await;
        assert_eq!(body_json(resp).await["authenticated"], true);
        let resp = send(&router, get_req("/api/ui/me", Some(&other_cookie))).await;
        assert_eq!(body_json(resp).await["authenticated"], false);
        let logs = app.state.logs.lock().unwrap().clone();
        assert!(
            logs.iter()
                .any(|l| l.message.contains("sessions ont été révoquées"))
        );
        // Le nouveau mot de passe est exigé pour se connecter.
        let resp = send(
            &router,
            post_form(
                "/api/v2/auth/login",
                None,
                &[("username", "admin"), ("password", test_password())],
            ),
        )
        .await;
        assert_eq!(body_text(resp).await, "Fails.");
        let resp = send(
            &router,
            post_form(
                "/api/v2/auth/login",
                None,
                &[("username", "admin"), ("password", "nouveau-mot-de-passe")],
            ),
        )
        .await;
        assert_eq!(body_text(resp).await, "Ok.");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn alldebrid_test_endpoint_handles_tokens_and_errors() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let cookie = app.session_cookie().await;

        // Jeton enregistré (courant) : succès + cache utilisateur
        let resp = send(
            &router,
            post_json("/api/ui/alldebrid/test", Some(&cookie), &json!({})),
        )
        .await;
        let v = body_json(resp).await;
        assert_eq!(v["ok"], true);
        assert_eq!(v["user"]["username"], "mockuser");
        assert_eq!(v["user"]["is_premium"], true);
        assert_eq!(
            app.state
                .alldebrid_user
                .read()
                .await
                .as_ref()
                .unwrap()
                .username,
            "mockuser"
        );

        // Jeton fourni invalide : erreur, sans écraser le cache courant
        let resp = send(
            &router,
            post_json(
                "/api/ui/alldebrid/test",
                Some(&cookie),
                &json!({"token": "bad-token"}),
            ),
        )
        .await;
        let v = body_json(resp).await;
        assert_eq!(v["ok"], false);
        assert!(v["error"].as_str().unwrap().contains("AUTH_BAD_APIKEY"));
        assert_eq!(
            app.state
                .alldebrid_user
                .read()
                .await
                .as_ref()
                .unwrap()
                .username,
            "mockuser"
        );

        // Erreur AllDebrid sur le jeton courant
        mock.with_inner(|s| {
            s.user_error = Some(("AUTH_BLOCKED".into(), "email verification".into()));
        });
        let resp = send(
            &router,
            post_json("/api/ui/alldebrid/test", Some(&cookie), &json!({})),
        )
        .await;
        let v = body_json(resp).await;
        assert_eq!(v["ok"], false);
        assert!(v["error"].as_str().unwrap().contains("email verification"));
        assert!(app.state.alldebrid_user_error.read().await.is_some());

        // Aucun jeton configuré
        app.state.config.write().await.alldebrid_token.clear();
        let resp = send(
            &router,
            post_json("/api/ui/alldebrid/test", Some(&cookie), &json!({})),
        )
        .await;
        let v = body_json(resp).await;
        assert_eq!(v["ok"], false);
        assert!(v["error"].as_str().unwrap().contains("Aucun jeton"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pin_start_check_activation_and_errors() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        app.state.config.write().await.alldebrid_token.clear();
        let router = app.router();
        let cookie = app.session_cookie().await;

        let resp = send(
            &router,
            post_empty("/api/ui/alldebrid/pin/start", Some(&cookie)),
        )
        .await;
        let v = body_json(resp).await;
        assert_eq!(v["ok"], true);
        assert_eq!(v["pin"], "ABCD");
        assert!(v["user_url"].as_str().unwrap().contains("ABCD"));
        assert_eq!(v["expires_in"], 600);
        assert_eq!(
            app.state.pin_pending.read().await.as_ref().unwrap().check,
            "check-123"
        );

        mock.with_inner(|s| s.pin_activated = false);
        let resp = send(
            &router,
            post_empty("/api/ui/alldebrid/pin/check", Some(&cookie)),
        )
        .await;
        let v = body_json(resp).await;
        assert_eq!(v["ok"], true);
        assert_eq!(v["activated"], false);
        assert_eq!(v["expires_in"], 500);
        assert!(app.state.config.read().await.alldebrid_token.is_empty());
        assert!(app.state.pin_pending.read().await.is_some());

        mock.with_inner(|s| s.pin_activated = true);
        let resp = send(
            &router,
            post_empty("/api/ui/alldebrid/pin/check", Some(&cookie)),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let v = body_json(resp).await;
        assert_eq!(v["ok"], true);
        assert_eq!(v["activated"], true);
        assert_eq!(v["user"]["username"], "mockuser");
        assert_eq!(app.state.config.read().await.alldebrid_token, "pin-api-key");
        assert!(app.state.pin_pending.read().await.is_none());
        let persisted = crate::config::Config::load(&app.state.config_path);
        assert_eq!(persisted.alldebrid_token, "pin-api-key");

        // Plus de PIN en attente
        let resp = send(
            &router,
            post_empty("/api/ui/alldebrid/pin/check", Some(&cookie)),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let v = body_json(resp).await;
        assert!(v["error"].as_str().unwrap().contains("Aucun code PIN"));

        // Erreur PIN_EXPIRED : le PIN en attente est effacé
        let resp = send(
            &router,
            post_empty("/api/ui/alldebrid/pin/start", Some(&cookie)),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        mock.with_inner(|s| {
            s.pin_error = Some(("PIN_EXPIRED".into(), "expired".into()));
        });
        let resp = send(
            &router,
            post_empty("/api/ui/alldebrid/pin/check", Some(&cookie)),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let v = body_json(resp).await;
        assert!(v["error"].as_str().unwrap().contains("PIN_EXPIRED"));
        assert!(app.state.pin_pending.read().await.is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ui_add_torrent_lines_category_paused_and_errors() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let tv_dir = app.dir.child("tv").to_string_lossy().to_string();
        app.state.config.write().await.categories.insert(
            "tv".into(),
            CategoryConfig {
                save_path: tv_dir.clone(),
            },
        );
        let router = app.router();
        let cookie = app.session_cookie().await;

        let h1 = "1".repeat(40);
        let payload = json!({
            "magnet": format!("magnet:?xt=urn:btih:{h1}&dn=ui-add"),
            "category": "tv",
            "tags": "a, b",
            "paused": false
        });
        let resp = send(
            &router,
            post_json("/api/ui/torrents/add", Some(&cookie), &payload),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let v = body_json(resp).await;
        assert_eq!(v["ok"], true);
        assert_eq!(v["added"], 1);
        assert_eq!(v["hashes"][0], h1);
        assert_eq!(v["errors"].as_array().unwrap().len(), 0);
        let t = app.state.snapshot(&h1).await.unwrap();
        assert_eq!(t.save_path, tv_dir);
        assert_eq!(t.category, "tv");
        assert_eq!(t.tags, "a, b");
        assert!(!t.paused);

        // Plusieurs lignes : une valide + une invalide, et pause
        let h2 = "2".repeat(40);
        let payload = json!({
            "magnet": format!("magnet:?xt=urn:btih:{h2}&dn=ui-slow\nnot-a-magnet"),
            "paused": true
        });
        let resp = send(
            &router,
            post_json("/api/ui/torrents/add", Some(&cookie), &payload),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let v = body_json(resp).await;
        assert_eq!(v["ok"], true);
        assert_eq!(v["added"], 1);
        assert_eq!(v["errors"].as_array().unwrap().len(), 1);
        let t = app.state.snapshot(&h2).await.unwrap();
        assert!(t.paused);
        assert_eq!(t.state, TorrentState::Paused);

        let resp = send(
            &router,
            post_json(
                "/api/ui/torrents/add",
                Some(&cookie),
                &json!({"magnet": "invalid"}),
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let v = body_json(resp).await;
        assert_eq!(v["ok"], false);
        assert_eq!(v["added"], 0);
        assert_eq!(v["errors"].as_array().unwrap().len(), 1);

        let resp = send(
            &router,
            post_json(
                "/api/ui/torrents/add",
                Some(&cookie),
                &json!({"magnet": "   "}),
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let v = body_json(resp).await;
        assert!(v["error"].as_str().unwrap().contains("Aucun lien"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ui_retry_logs_and_auth_enforcement() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let cookie = app.session_cookie().await;

        // Authentification requise sur l'API UI
        let resp = send(&router, get_req("/api/ui/logs", None)).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        let v = body_json(resp).await;
        assert_eq!(v["error"], "unauthorized");
        let resp = send(&router, get_req("/api/ui/dashboard", None)).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // Logs
        app.state.log("INFO", "événement de test");
        let resp = send(&router, get_req("/api/ui/logs", Some(&cookie))).await;
        let v = body_json(resp).await;
        assert!(v.as_array().unwrap().iter().any(|l| {
            l["message"] == "événement de test" && l["level"] == "INFO" && l["ts"].is_number()
        }));

        // Retry local
        let hash = "9".repeat(40);
        let mut t = torrent(&hash, "retry-me");
        t.state = TorrentState::Error;
        t.availability = Availability::Available;
        t.error = Some("err".into());
        t.ad_ready = true;
        t.files_fetched = true;
        insert(&app, t).await;
        let resp = send(
            &router,
            post_empty(&format!("/api/ui/torrents/{hash}/retry"), Some(&cookie)),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let v = body_json(resp).await;
        assert_eq!(v["ok"], true);
        assert_eq!(
            app.state.snapshot(&hash).await.unwrap().state,
            TorrentState::Queued
        );

        let resp = send(
            &router,
            post_empty("/api/ui/torrents/unknown/retry", Some(&cookie)),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let v = body_json(resp).await;
        assert_eq!(v["ok"], false);
        assert!(v["error"].is_string());
    }
}
