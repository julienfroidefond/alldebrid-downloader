use crate::alldebrid::AdUserInfo;
use crate::auth::{ClientIp, cookie_value, is_authenticated, verify_current_password};
use crate::config::{ConfigError, ConfigPatch, TokenChange, TokenUpdate};
use crate::manager::refresh_alldebrid_user;
use crate::model::{ArrFailurePolicy, Availability, Phase, Torrent, TorrentState, now};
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

pub async fn me(
    State(state): State<Arc<AppState>>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
) -> Json<Value> {
    // Un Basic invalide compte comme un échec de connexion (même limitation que
    // `/auth/login`) ; verrouillé, il répond simplement « non authentifié ».
    let authed = is_authenticated(&state, &headers, &ip).await;
    let username = if authed {
        Some(state.config.read(|c| c.web_username.clone()).await)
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
    phase: Phase,
    effective_size: u64,
    cloud_progress: f64,
    extracting: bool,
    /// Échec définitif signalé à Sonarr/Radarr : le torrent est masqué de
    /// l'API qBittorrent (option `report_failures_to_arr`).
    reported_to_arr: bool,
}

impl TorrentView {
    fn from_torrent(t: &Torrent, arr_policy: Option<ArrFailurePolicy>) -> Self {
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
            stage: t.stage_label(),
            phase: t.phase(),
            effective_size: t.effective_size(),
            cloud_progress: t.cloud_progress(),
            extracting: t.is_extracting(),
            reported_to_arr: t.hidden_from_arr(arr_policy),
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
    let cfg = state.config.get().await;
    let arr_policy = cfg.arr_failure_policy();
    let (mut views, counts, dl_speed, downloaded) = state
        .torrents
        .read(|ts| {
            let map: Vec<&Torrent> = ts.collect();
            let views: Vec<TorrentView> = map
                .iter()
                .map(|t| TorrentView::from_torrent(t, arr_policy))
                .collect();
            let total = map.len();
            let downloading = map
                .iter()
                .filter(|t| t.state == TorrentState::Downloading)
                .count();
            let fetching = map
                .iter()
                .filter(|t| t.state == TorrentState::Fetching)
                .count();
            let queued = map
                .iter()
                .filter(|t| t.state == TorrentState::Queued)
                .count();
            let paused = map
                .iter()
                .filter(|t| t.state == TorrentState::Paused)
                .count();
            let completed = map
                .iter()
                .filter(|t| t.state == TorrentState::Completed)
                .count();
            let unavailable = map
                .iter()
                .filter(|t| t.availability == Availability::Unavailable)
                .count();
            let errored = map
                .iter()
                .filter(|t| {
                    t.state == TorrentState::Error && t.availability != Availability::Unavailable
                })
                .count();
            let dl_speed: u64 = map
                .iter()
                .filter(|t| t.state == TorrentState::Downloading)
                .map(|t| t.dlspeed)
                .sum();
            let downloaded: u64 = map.iter().map(|t| t.downloaded).sum();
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
        })
        .await;
    views.sort_by(|a, b| {
        b.torrent
            .added_on
            .cmp(&a.torrent.added_on)
            .then_with(|| a.torrent.name.cmp(&b.torrent.name))
    });
    let (free_space, total_space) = disk_space(&cfg.default_save_path);
    let (ad_user, ad_user_error) = state.ad_account.user_status();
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
    let samples = state.stats.samples(since, bucket).await;
    let (history, totals, period) = state.stats.history(since).await;
    Json(json!({
        "range": range,
        "bucket": bucket,
        "samples": samples,
        "history": history,
        "totals": totals,
        "period": period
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
    /// Identifiants fournis par l'environnement : non modifiables depuis l'UI.
    credentials_managed_by_env: bool,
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
    report_failures_to_arr: bool,
    report_failure_after: u32,
    data_dir: String,
    version: String,
    alldebrid_user: Option<AdUserInfo>,
    alldebrid_user_error: Option<String>,
}

async fn build_settings(state: &Arc<AppState>) -> SettingsView {
    let cfg = state.config.get().await;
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
    let (user, user_error) = state.ad_account.user_status();
    let web_password_set = cfg.has_web_password();
    SettingsView {
        listen_addr: cfg.listen_addr,
        listen_port: cfg.listen_port,
        web_username: cfg.web_username,
        web_password_set,
        credentials_managed_by_env: state.config.credentials_locked(),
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
        report_failures_to_arr: cfg.report_failures_to_arr,
        report_failure_after: cfg.report_failure_after,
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
    /// Mot de passe actuel, exigé pour définir un nouveau mot de passe.
    current_password: Option<String>,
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
    report_failures_to_arr: Option<bool>,
    report_failure_after: Option<u32>,
    listen_addr: Option<String>,
    listen_port: Option<u16>,
}

/// Statut HTTP d'un échec d'écriture de la configuration : erreur de saisie
/// (4xx) ou incident serveur (5xx).
fn config_error_status(e: &ConfigError) -> StatusCode {
    match e {
        ConfigError::CredentialsLocked => StatusCode::CONFLICT,
        e if e.is_validation() => StatusCode::BAD_REQUEST,
        ConfigError::MissingCategory => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// Réponse d'erreur `{ok: false, error}` pour un échec d'écriture de la configuration.
fn config_error_response(e: &ConfigError) -> Response {
    settings_error(config_error_status(e), e.to_string())
}

/// Réponse d'erreur `{ok: false, error}` des réglages.
fn settings_error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({"ok": false, "error": message.into()}))).into_response()
}

/// Champs absents = inchangés. En cas d'échec (validation, persistance), rien
/// n'est modifié et la réponse est un 4xx/5xx `{ok: false, error}`.
pub async fn settings_update(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(upd): Json<UpdateSettings>,
) -> Response {
    // Pas de 401/403 ici : l'interface les interprète comme une session expirée.
    let new_password = upd.web_password.as_deref().is_some_and(|p| !p.is_empty());
    let alldebrid_token = if upd.clear_alldebrid_token == Some(true) {
        Some(TokenUpdate::Clear)
    } else {
        upd.alldebrid_token.map(TokenUpdate::Set)
    };
    let patch = ConfigPatch {
        alldebrid_token,
        web_username: upd.web_username,
        web_password: upd.web_password,
        default_save_path: upd.default_save_path,
        categories: upd
            .categories
            .map(|cats| cats.into_iter().map(|c| (c.name, c.save_path)).collect()),
        max_concurrent_downloads: upd.max_concurrent_downloads,
        download_parallelism: upd.download_parallelism,
        ad_poll_interval_secs: upd.ad_poll_interval_secs,
        allowed_extensions: upd.allowed_extensions,
        exclude_samples: upd.exclude_samples,
        add_paused_default: upd.add_paused_default,
        auto_retry_unavailable: upd.auto_retry_unavailable,
        auto_retry_interval_secs: upd.auto_retry_interval_secs,
        report_failures_to_arr: upd.report_failures_to_arr,
        report_failure_after: upd.report_failure_after,
        listen_addr: upd.listen_addr,
        listen_port: upd.listen_port,
    };
    if state.config.patch_touches_locked_credentials(&patch).await {
        state.log(
            "WARN",
            "Modification des identifiants refusée : ils sont gérés par l'environnement",
        );
        return settings_error(
            StatusCode::CONFLICT,
            crate::config::ConfigError::CredentialsLocked.to_string(),
        );
    }
    if new_password {
        let current = upd.current_password.unwrap_or_default();
        if current.is_empty() {
            return settings_error(
                StatusCode::BAD_REQUEST,
                "Indiquez le mot de passe actuel pour en définir un nouveau",
            );
        }
        if !verify_current_password(&state, &current).await {
            state.log(
                "WARN",
                "Changement de mot de passe refusé : mot de passe actuel incorrect",
            );
            return settings_error(StatusCode::BAD_REQUEST, "Mot de passe actuel incorrect");
        }
    }
    match state.config.apply(patch).await {
        Ok(changes) => {
            if changes.credentials_changed {
                let current = cookie_value(&headers, "SID");
                state
                    .sessions
                    .revoke_other_sessions(current.as_deref())
                    .await;
                state.log(
                    "INFO",
                    "Identifiants de connexion modifiés : les autres sessions ont été révoquées",
                );
            }
            match changes.token {
                Some(TokenChange::Cleared) => {
                    state.ad_account.clear_user();
                    state.log("INFO", "Jeton API AllDebrid supprimé");
                }
                Some(TokenChange::Updated) => {
                    state.log("INFO", "Jeton API AllDebrid mis à jour");
                    refresh_alldebrid_user(&state).await;
                }
                None => {}
            }
            if changes.max_concurrent_downloads_changed {
                crate::manager::reconcile_download_limit(
                    &state,
                    changes.max_concurrent_downloads_decreased,
                )
                .await;
            }
        }
        Err(e) => {
            if !e.is_validation() {
                state.log(
                    "ERROR",
                    format!("Enregistrement des réglages impossible : {e}"),
                );
            }
            return config_error_response(&e);
        }
    }
    state.log("INFO", "Réglages mis à jour");
    // Les catégories font partie de `sync/maindata` : nouvelle révision.
    state.torrents.touch();
    state.notify_worker();
    Json(build_settings(&state).await).into_response()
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
        None => {
            state
                .config
                .read(|c| c.alldebrid_token.trim().to_string())
                .await
        }
    };
    if token.is_empty() {
        return Json(json!({"ok": false, "error": "Aucun jeton API AllDebrid fourni"}));
    }
    let ad = state.alldebrid(token);
    match ad.user().await {
        Ok(user) => {
            if using_current {
                state.ad_account.set_user(Ok(user.clone()));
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
                state.ad_account.set_user(Err(msg.clone()));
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
            state.ad_account.start_pin(pin);
            Json(resp)
        }
        Err(e) => Json(json!({"ok": false, "error": e.to_string()})),
    }
}

/// Vérifie le code PIN en attente. En cas d'erreur, `pending` indique si le
/// code reste valable (erreur passagère : l'interface continue d'interroger)
/// ou s'il est abandonné (`PIN_*`, expiration, aucun code en attente).
pub async fn pin_check(State(state): State<Arc<AppState>>) -> Response {
    let Some(pending) = state.ad_account.pending_pin() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "pending": false,
                "code": "NO_PENDING_PIN",
                "error": "Aucun code PIN en attente"
            })),
        )
            .into_response();
    };
    let ad = state.alldebrid("");
    match ad.pin_check(&pending.pin, &pending.check).await {
        Ok(res) => {
            if res.activated {
                if let Some(key) = res.apikey.filter(|k| !k.trim().is_empty()) {
                    let patch = ConfigPatch {
                        alldebrid_token: Some(TokenUpdate::Set(key)),
                        ..Default::default()
                    };
                    if let Err(e) = state.config.apply(patch).await {
                        // Jeton non enregistré : la liaison a échoué.
                        state.ad_account.clear_pin();
                        state.log(
                            "ERROR",
                            format!("Enregistrement du jeton AllDebrid impossible : {e}"),
                        );
                        return (
                            config_error_status(&e),
                            Json(json!({
                                "ok": false,
                                "activated": true,
                                "pending": false,
                                "error": e.to_string()
                            })),
                        )
                            .into_response();
                    }
                    state.ad_account.clear_pin();
                    state.log("INFO", "Compte AllDebrid lié via le code PIN");
                    refresh_alldebrid_user(&state).await;
                    let (user, err) = state.ad_account.user_status();
                    return Json(json!({
                        "ok": true,
                        "activated": true,
                        "user": user,
                        "error": err
                    }))
                    .into_response();
                }
                state.ad_account.clear_pin();
                return Json(json!({
                    "ok": false,
                    "activated": true,
                    "pending": false,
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
            let abandoned = e.code.starts_with("PIN_");
            if abandoned {
                state.ad_account.clear_pin();
            }
            (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "pending": !abandoned,
                    "code": e.code,
                    "error": e.to_string()
                })),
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
    let mut body = json!({
        "ok": ok,
        "added": hashes.len(),
        "hashes": hashes,
        "errors": errors
    });
    if !errors.is_empty() {
        // Motif lisible, pour les clients qui ne lisent que `error`.
        body["error"] = Value::String(errors.join(" · "));
    }
    (status, Json(body)).into_response()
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
        let base = state
            .config
            .read(|c| c.resolve_save_path(&category, ""))
            .await;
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
mod tests;
