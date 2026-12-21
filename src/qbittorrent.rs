use crate::auth::{check_credentials, cookie_value, session_cookie};
use crate::config::{ConfigError, ConfigPatch, normalize_tags};
use crate::model::{Availability, FileStatus, Torrent, TorrentFile, TorrentState, now};
use crate::ops::{self, AddOptions};
use crate::sessions::{SESSION_TTL_SECS, throttle_key, truncate_username};
use crate::state::AppState;
use axum::body::to_bytes;
use axum::extract::{FromRequest, Multipart, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Form, Json};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

const APP_VERSION: &str = "v4.6.7";
const WEBAPI_VERSION: &str = "2.9.3";

fn ok_text(body: &'static str) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        body,
    )
        .into_response()
}

fn summarize_add_input(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.to_ascii_lowercase().starts_with("magnet:") {
        if let Some((_, parsed)) = crate::magnet::normalize_magnet(trimmed) {
            return format!("magnet btih={} ({} caractères)", parsed.hash, trimmed.len());
        }
        return format!("magnet invalide ({} caractères)", trimmed.len());
    }
    if trimmed.is_empty() {
        "entrée vide".to_string()
    } else {
        format!("entrée non-magnet ({} caractères)", trimmed.len())
    }
}

fn collect_add_text_field(
    name: &str,
    text: String,
    urls: &mut Vec<String>,
    category: &mut String,
    tags: &mut String,
    savepath: &mut String,
    paused: &mut Option<bool>,
) {
    match name {
        "urls" => urls.extend(
            text.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(ToOwned::to_owned),
        ),
        "category" => *category = text,
        "tags" => *tags = text,
        "savepath" => *savepath = text,
        "paused" | "stopped" => *paused = Some(text == "true" || text == "1"),
        _ => {}
    }
}

fn split_hashes(s: &str) -> Vec<String> {
    s.split(['|', ',', '\n'])
        .map(|x| x.trim().to_lowercase())
        .filter(|x| !x.is_empty())
        .collect()
}

/// Réponse d'erreur texte (statut + message), au format qBittorrent.
fn err_text(status: StatusCode, body: &'static str) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        body,
    )
        .into_response()
}

/// Réponse qBittorrent pour un hash inconnu (`files`, `properties`, `trackers`).
fn hash_not_found() -> Response {
    err_text(StatusCode::NOT_FOUND, "Torrent hash was not found")
}

// ---------------------------------------------------------------------------
// Torrents exposés aux *arr
//
// Option « signaler l'échec aux *arr » : un torrent en échec définitif
// ([`Torrent::definitive_failure`]) disparaît de l'API qBittorrent comme s'il
// avait été supprimé, pour que Sonarr/Radarr le passent en échec et relancent
// une recherche. Il reste dans le registre (et dans l'interface web) : relancé
// depuis l'interface, il réapparaît dès qu'il n'est plus en échec définitif.
// Les actions visant explicitement son hash (ex. `torrents/delete`) restent
// appliquées normalement.
// ---------------------------------------------------------------------------

/// Instantané des torrents visibles des *arr.
async fn arr_torrents(state: &AppState) -> Vec<Torrent> {
    let policy = state.config.read(|c| c.arr_failure_policy()).await;
    state
        .torrents
        .read(|ts| ts.filter(|t| !t.hidden_from_arr(policy)).cloned().collect())
        .await
}

/// Torrent visible des *arr, `None` s'il est inconnu ou masqué.
async fn arr_torrent(state: &AppState, hash: &str) -> Option<Torrent> {
    let policy = state.config.read(|c| c.arr_failure_policy()).await;
    state
        .torrents
        .get(hash)
        .await
        .filter(|t| !t.hidden_from_arr(policy))
}

/// Hashes visés par une action groupée : `all` ne désigne que les torrents
/// visibles des *arr ; une liste explicite est conservée telle quelle.
async fn arr_hashes(state: &AppState, hashes: Vec<String>) -> Vec<String> {
    if hashes.iter().any(|h| h.eq_ignore_ascii_case("all")) {
        arr_torrents(state)
            .await
            .into_iter()
            .map(|t| t.hash)
            .collect()
    } else {
        hashes
    }
}

/// ETA « inconnue » selon la convention qBittorrent (100 jours).
const ETA_UNKNOWN: i64 = 8_640_000;

/// ETA exposée aux clients.
///
/// Pendant la phase cloud (préparation AllDebrid), aucun octet n'arrive
/// localement : `dlspeed` reste à 0, `progress` à 0 et l'ETA est inconnue
/// (8640000, convention qBittorrent). On n'invente ni progression ni vitesse
/// locales à partir de l'avancement AllDebrid, qui n'est pas le téléchargement
/// vers le disque attendu par les *arr ; l'activité cloud est en revanche prise
/// en compte par le filtre `active` (voir [`is_active`]).
fn qbit_eta(t: &Torrent) -> i64 {
    t.eta_seconds().map(|e| e as i64).unwrap_or(ETA_UNKNOWN)
}

/// Ratio de partage rapporté (identique dans `info` et `properties`).
///
/// Les téléchargements débridés ne sont jamais partagés : une fois terminé, le
/// ratio est déclaré atteint (1.0) pour que Sonarr/Radarr autorisent le
/// nettoyage après import.
fn share_ratio(t: &Torrent) -> f64 {
    if t.state == TorrentState::Completed {
        1.0
    } else {
        0.0
    }
}

/// Dossier racine du contenu, comme `root_path` de qBittorrent : vide tant que
/// la liste des fichiers est inconnue ou pour un fichier unique sans dossier,
/// sinon le dossier de contenu réel.
fn root_path(t: &Torrent) -> &str {
    let single_root_file = t.files.len() == 1
        && !t.files[0].rel_path.contains('/')
        && (t.base_dir.is_empty() || t.base_dir == t.save_path);
    if t.files.is_empty() || single_root_file {
        ""
    } else {
        t.effective_content_path()
    }
}

/// Chemin d'un fichier relatif à `save_path`, tel qu'il est réellement écrit
/// sur disque (`base_dir/rel_path`, `rel_path` étant déjà assaini).
fn file_path_on_disk(t: &Torrent, f: &TorrentFile) -> String {
    let rel = if f.rel_path.is_empty() {
        f.name.as_str()
    } else {
        f.rel_path.as_str()
    };
    if t.base_dir.is_empty() {
        return rel.to_string();
    }
    match Path::new(&t.base_dir).strip_prefix(Path::new(&t.save_path)) {
        Ok(prefix) if !prefix.as_os_str().is_empty() => {
            format!("{}/{rel}", prefix.to_string_lossy())
        }
        _ => rel.to_string(),
    }
}

/// Liste des tags d'un torrent (chaîne « a, b »).
fn torrent_tags(t: &Torrent) -> impl Iterator<Item = &str> {
    t.tags.split(',').map(str::trim).filter(|x| !x.is_empty())
}

/// Tags connus : union triée des tags portés par les torrents (il n'existe
/// pas de registre de tags indépendant des torrents).
fn known_tags(torrents: &[Torrent]) -> Vec<String> {
    let set: std::collections::BTreeSet<&str> = torrents.iter().flat_map(torrent_tags).collect();
    set.into_iter().map(str::to_string).collect()
}

/// Découpe un paramètre `tags` (séparé par des virgules).
fn parse_tags(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
        .collect()
}

/// Torrent « actif » au sens qBittorrent (transfert en cours). La phase cloud
/// compte comme active quand AllDebrid télécharge réellement (vitesse cloud
/// non nulle), même si rien n'arrive encore localement ; une progression cloud
/// figée (sans vitesse) est un blocage, pas une activité.
fn is_active(t: &Torrent) -> bool {
    if t.dlspeed > 0 || t.state == TorrentState::Downloading {
        return true;
    }
    t.state == TorrentState::Fetching && !t.ad_ready && t.ad_speed > 0
}

/// Filtre `torrents/info?filter=` (noms v4 et v5). Un nom inconnu ne filtre
/// rien, comme qBittorrent.
fn matches_filter(t: &Torrent, filter: &str) -> bool {
    let state = t.qbit_state();
    match filter {
        "downloading" => matches!(t.state, TorrentState::Downloading | TorrentState::Fetching),
        "seeding" | "uploading" | "completed" => t.state == TorrentState::Completed,
        "paused" | "stopped" => matches!(state, "pausedDL" | "pausedUP"),
        "resumed" | "running" => !matches!(state, "pausedDL" | "pausedUP"),
        "active" => is_active(t),
        "inactive" => !is_active(t),
        "stalled" => matches!(state, "stalledDL" | "stalledUP"),
        "stalled_downloading" => state == "stalledDL",
        "stalled_uploading" => state == "stalledUP",
        // Aucune vérification de pièces ni déplacement de données ici.
        "checking" | "moving" => false,
        "errored" => t.state == TorrentState::Error,
        _ => true,
    }
}

fn torrent_to_qbit(t: &Torrent) -> Value {
    let size = t.effective_size();
    let progress = t.progress();
    let downloaded = t.effective_downloaded();
    let ratio = share_ratio(t);
    let amount_left = size.saturating_sub(downloaded);
    let eta = qbit_eta(t);
    let now_ts = now();
    let availability = match t.availability {
        Availability::Available => 1.0,
        _ => 0.0,
    };
    json!({
        "hash": &t.hash,
        "name": &t.name,
        "size": size,
        "progress": progress,
        "dlspeed": t.dlspeed,
        "upspeed": 0,
        "priority": 0,
        "num_seeds": t.seeders.unwrap_or(0),
        "num_complete": t.seeders.unwrap_or(0),
        "num_leechs": 0,
        "num_incomplete": 0,
        "eta": eta,
        "state": t.qbit_state(),
        "seq_dl": false,
        "f_l_piece_prio": false,
        "category": &t.category,
        "tags": &t.tags,
        "super_seeding": false,
        "force_start": false,
        "save_path": &t.save_path,
        "added_on": t.added_on,
        "completion_on": t.completion_on.unwrap_or(0),
        "tracker": &t.tracker,
        "dl_limit": 0,
        "up_limit": 0,
        "downloaded": downloaded,
        "uploaded": 0,
        "ratio": ratio,
        // Sonarr checks that a completed torrent reached its configured ratio
        // goal before allowing import cleanup. Debrid downloads do not seed,
        // so report the goal as met once local download completion is reached.
        "ratio_limit": 1.0,
        "alt_speed": false,
        "last_activity": t.last_activity,
        "content_path": t.effective_content_path(),
        "root_path": root_path(t),
        // Pas de dossier de téléchargement temporaire (`temp_path_enabled` = false).
        "download_path": "",
        "amount_left": amount_left,
        "auto_tmm": false,
        "availability": availability,
        "magnet_uri": t.magnet.as_deref().unwrap_or(""),
        "max_ratio": -1.0,
        "max_seeding_time": -1,
        "seeding_time": 0,
        "time_active": (now_ts - t.added_on).max(0),
        "total_size": size,
        "total_downloaded": downloaded,
        "total_uploaded": 0,
        "total_wasted": 0,
        "comment": "",
        "infohash_v1": &t.hash,
        "infohash_v2": ""
    })
}

// ---------------------------------------------------------------------------
// Authentification
// ---------------------------------------------------------------------------

/// IP du client : pair TCP, ou `X-Forwarded-For` si le pair est un proxy de
/// confiance (`AD_TRUSTED_PROXIES`). Voir `auth::resolve_client_ip`.
pub use crate::auth::ClientIp;

fn too_many_attempts(retry_after: i64) -> Response {
    let mut resp = (
        StatusCode::TOO_MANY_REQUESTS,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "Fails.",
    )
        .into_response();
    if let Ok(v) = HeaderValue::from_str(&retry_after.max(1).to_string()) {
        resp.headers_mut().insert(header::RETRY_AFTER, v);
    }
    resp
}

pub async fn login(
    State(state): State<Arc<AppState>>,
    ClientIp(peer_ip): ClientIp,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let username = form.get("username").cloned().unwrap_or_default();
    let password = form.get("password").cloned().unwrap_or_default();
    let throttle_key = throttle_key(&peer_ip, &username);
    let shown_user = truncate_username(&username);

    if let Some(retry_after) = state.sessions.login_retry_after(&throttle_key) {
        if state
            .sessions
            .should_log_login_failure(&format!("lock|{throttle_key}"))
        {
            state.log(
                "WARN",
                format!(
                    "Connexion temporairement bloquée pour « {shown_user} » (ip {peer_ip}, {retry_after}s restantes)"
                ),
            );
        }
        return too_many_attempts(retry_after);
    }

    if !check_credentials(&state, &username, &password).await {
        state.sessions.record_login_failure(&throttle_key);
        if state.sessions.should_log_login_failure(&throttle_key) {
            state.log(
                "WARN",
                format!("Échec de connexion pour « {shown_user} » (ip {peer_ip})"),
            );
        }
        return (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            "Fails.",
        )
            .into_response();
    }
    state.sessions.record_login_success(&throttle_key);
    let token = state.sessions.create_session().await;
    let cookie = session_cookie(&headers, &token, SESSION_TTL_SECS);
    let mut resp = ok_text("Ok.");
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, v);
    }
    if state.sessions.should_log_login_success(&throttle_key) {
        state.log(
            "INFO",
            format!("Connexion réussie : {shown_user} (ip {peer_ip})"),
        );
    }
    resp
}

pub async fn logout(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(token) = cookie_value(&headers, "SID") {
        state.sessions.drop_session(&token).await;
    }
    let mut resp = ok_text("Ok.");
    if let Ok(v) = HeaderValue::from_str(&session_cookie(&headers, "", 0)) {
        resp.headers_mut().insert(header::SET_COOKIE, v);
    }
    resp
}

// ---------------------------------------------------------------------------
// Application
// ---------------------------------------------------------------------------

pub async fn version() -> &'static str {
    APP_VERSION
}

pub async fn webapi_version() -> &'static str {
    WEBAPI_VERSION
}

pub async fn build_info() -> Json<Value> {
    Json(json!({
        "qt": "6.5.0",
        "libtorrent": "2.0.9.0",
        "boost": "1.83.0",
        "openssl": "3.0.0",
        "bitness": 64
    }))
}

pub async fn preferences(State(state): State<Arc<AppState>>) -> Json<Value> {
    let cfg = state.config.get().await;
    let now_ts = now();
    Json(json!({
        "save_path": cfg.default_save_path,
        "temp_path": cfg.default_save_path,
        "temp_path_enabled": false,
        "auto_tmm_enabled": false,
        "dht": true,
        "pex": true,
        "lsd": true,
        "upnp": false,
        "max_connec": 500,
        "max_connec_per_torrent": 100,
        "max_uploads": 500,
        "max_uploads_per_torrent": 20,
        "listen_port": 6881,
        "random_port": false,
        "dl_limit": 0,
        "up_limit": 0,
        "alt_dl_limit": 0,
        "alt_up_limit": 0,
        "scheduler_enabled": false,
        "queueing_enabled": true,
        "max_active_downloads": cfg.max_concurrent_downloads,
        "max_active_torrents": cfg.max_concurrent_downloads,
        "max_active_uploads": 0,
        "dont_count_slow_torrents": false,
        "slow_torrent_dl_rate_threshold": 2,
        "slow_torrent_inactive_timer": 60,
        "web_ui_port": cfg.listen_port,
        "web_ui_username": cfg.web_username,
        "web_ui_address": cfg.listen_addr,
        "start_paused": cfg.add_paused_default,
        "add_to_top_of_queue": false,
        "create_subfolder_enabled": true,
        "use_incomplete_folder": false,
        "incomplete_files_ext": ".!qB",
        "export_dir": "",
        "export_dir_fin": "",
        "mail_notification_enabled": false,
        "proxy_type": "none",
        "proxy_port": 8080,
        "proxy_peer_disable": false,
        "proxy_hostname_lookup": false,
        "current_network_interface": "",
        "current_interface_address": "",
        "locale": "fr",
        "alternative_ui_selection_prompt": "",
        "refresh_interval": 1500,
        "status_bar_visible": true,
        "confirm_torrent_deletion": false,
        "last_external_address_v4": "",
        "last_external_address_v6": "",
        "server_time": now_ts
    }))
}

pub async fn set_preferences(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let Some(raw) = form.get("json") else {
        return (StatusCode::BAD_REQUEST, "Missing json field").into_response();
    };
    let Ok(v) = serde_json::from_str::<Value>(raw) else {
        return (StatusCode::BAD_REQUEST, "Invalid json").into_response();
    };
    let patch = ConfigPatch {
        default_save_path: v
            .get("save_path")
            .and_then(|x| x.as_str())
            .map(str::to_string),
        max_concurrent_downloads: v
            .get("max_active_downloads")
            .and_then(|x| x.as_u64())
            .map(|m| m as usize),
        add_paused_default: v.get("start_paused").and_then(|x| x.as_bool()),
        web_username: v
            .get("web_ui_username")
            .and_then(|x| x.as_str())
            .map(str::to_string),
        ..Default::default()
    };
    let changes = match state.config.apply(patch).await {
        Ok(changes) => changes,
        Err(e) => {
            state.log("ERROR", e.to_string());
            // Préférences non appliquées : ne jamais répondre « Ok. ».
            return match e {
                ConfigError::MissingCategory => {
                    err_text(StatusCode::BAD_REQUEST, "Invalid preferences")
                }
                // Erreurs internes (persistance, hachage…).
                _ => err_text(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to save preferences",
                ),
            };
        }
    };
    // Identifiants gérés par l'environnement : le champ est ignoré (les autres
    // préférences sont appliquées) et le refus est journalisé.
    if changes.credentials_locked_ignored {
        state.log(
            "WARN",
            "setPreferences : changement d'identifiant ignoré, les identifiants sont gérés par l'environnement (AD_ADMIN_USERNAME)",
        );
    }
    // Comme côté interface web : un changement d'identifiant révoque toutes les
    // sessions sauf celle de l'appelant (aucune si l'appel est authentifié en Basic).
    if changes.credentials_changed {
        let current = cookie_value(&headers, "SID");
        state
            .sessions
            .revoke_other_sessions(current.as_deref())
            .await;
        state.log(
            "INFO",
            "Identifiants de connexion modifiés via l'API qBittorrent : les autres sessions ont été révoquées",
        );
    }
    if changes.changed {
        state.log("INFO", "Préférences mises à jour via l'API qBittorrent");
        state.notify_worker();
    }
    ok_text("Ok.")
}

// ---------------------------------------------------------------------------
// Torrents
// ---------------------------------------------------------------------------

pub async fn torrents_info(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let torrents = arr_torrents(&state).await;
    let mut list: Vec<&Torrent> = torrents.iter().collect();

    if let Some(h) = q.get("hashes") {
        let set: HashSet<String> = split_hashes(h).into_iter().collect();
        if !set.is_empty() {
            list.retain(|t| set.contains(&t.hash));
        }
    }
    if let Some(cat) = q.get("category") {
        let cat = cat.trim().trim_end_matches('/');
        if !cat.is_empty() && cat != "all" {
            list.retain(|t| t.category.trim().trim_end_matches('/') == cat);
        }
    }
    if let Some(tag) = q.get("tag") {
        let tag = tag.trim();
        if !tag.is_empty() && tag != "all" {
            list.retain(|t| t.tags.split(',').any(|x| x.trim() == tag));
        }
    }
    let filter = q.get("filter").map(|s| s.as_str()).unwrap_or("all");
    list.retain(|t| matches_filter(t, filter));

    let sort = q.get("sort").map(|s| s.as_str()).unwrap_or("added_on");
    let reverse = q
        .get("reverse")
        .map(|v| v == "true" || v == "1")
        .unwrap_or(true);
    list.sort_by(|a, b| {
        let ord = match sort {
            "name" => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            // Même valeur que le champ `size` sérialisé.
            "size" => a.effective_size().cmp(&b.effective_size()),
            "progress" => a
                .progress()
                .partial_cmp(&b.progress())
                .unwrap_or(std::cmp::Ordering::Equal),
            "dlspeed" => a.dlspeed.cmp(&b.dlspeed),
            "state" => a.qbit_state().cmp(b.qbit_state()),
            _ => a.added_on.cmp(&b.added_on),
        };
        if reverse { ord.reverse() } else { ord }
    });

    let offset = q
        .get("offset")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(usize::MAX);
    let values: Vec<Value> = list
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(torrent_to_qbit)
        .collect();
    Json(Value::Array(values))
}

pub async fn torrents_add(State(state): State<Arc<AppState>>, request: Request) -> Response {
    let mut urls: Vec<String> = Vec::new();
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut category = String::new();
    let mut tags = String::new();
    let mut savepath = String::new();
    let mut paused: Option<bool> = None;

    let (parts, body) = request.into_parts();
    let content_type = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let has_multipart_boundary =
        content_type.starts_with("multipart/form-data") && content_type.contains("boundary=");

    if has_multipart_boundary {
        let mut multipart =
            match Multipart::from_request(Request::from_parts(parts, body), &state).await {
                Ok(multipart) => multipart,
                Err(error) => {
                    let message = format!("Multipart invalide : {error}");
                    state.log("ERROR", format!("API qBittorrent : {message}"));
                    return (StatusCode::BAD_REQUEST, message).into_response();
                }
            };

        loop {
            match multipart.next_field().await {
                Ok(Some(field)) => {
                    let name = field.name().unwrap_or("").to_string();
                    let filename = field.file_name().map(str::to_string);
                    let data = match field.bytes().await {
                        Ok(b) => b,
                        Err(e) => {
                            let message = format!("Multipart invalide : {e}");
                            state.log(
                                "ERROR",
                                format!("API qBittorrent : erreur de lecture multipart : {e}"),
                            );
                            return (StatusCode::BAD_REQUEST, message).into_response();
                        }
                    };
                    if filename.is_some() || name == "torrents" || name == "torrents[]" {
                        if !data.is_empty() {
                            files.push((
                                filename.unwrap_or_else(|| "upload.torrent".to_string()),
                                data.to_vec(),
                            ));
                        }
                        continue;
                    }
                    collect_add_text_field(
                        &name,
                        String::from_utf8_lossy(&data).trim().to_string(),
                        &mut urls,
                        &mut category,
                        &mut tags,
                        &mut savepath,
                        &mut paused,
                    );
                }
                Ok(None) => break,
                Err(e) => {
                    state.log(
                        "ERROR",
                        format!("API qBittorrent : erreur de lecture multipart : {e}"),
                    );
                    return (StatusCode::BAD_REQUEST, format!("Multipart invalide : {e}"))
                        .into_response();
                }
            }
        }
    } else {
        let bytes = match to_bytes(body, 16 * 1024 * 1024).await {
            Ok(bytes) => bytes,
            Err(error) => {
                let message = format!("Corps de requête invalide : {error}");
                state.log("ERROR", format!("API qBittorrent : {message}"));
                return (StatusCode::BAD_REQUEST, message).into_response();
            }
        };
        if content_type.starts_with("multipart/form-data") {
            state.log(
                "WARN",
                "API qBittorrent : boundary multipart absente, repli vers formulaire URL-encodé",
            );
        }
        let body_text = String::from_utf8_lossy(&bytes);
        for (name, value) in url::form_urlencoded::parse(body_text.as_bytes()) {
            collect_add_text_field(
                &name,
                value.trim().to_string(),
                &mut urls,
                &mut category,
                &mut tags,
                &mut savepath,
                &mut paused,
            );
        }
        if urls.is_empty() && !body_text.contains('=') {
            let raw = body_text.trim();
            if !raw.is_empty() {
                urls.push(raw.to_string());
            }
        }
    }

    // Comme qBittorrent : une catégorie inconnue est créée (chemin vide, donc
    // `default_save_path/<catégorie>`) ; si la création échoue, le torrent est
    // ajouté sans catégorie.
    let mut category = category.trim().to_string();
    if !category.is_empty()
        && (!urls.is_empty() || !files.is_empty())
        && !state
            .config
            .read(|cfg| cfg.categories.contains_key(&category))
            .await
    {
        match state.config.set_category(&category, "").await {
            Ok(name) => {
                state.torrents.touch();
                state.log(
                    "INFO",
                    format!("API qBittorrent : catégorie créée à l'ajout : {name}"),
                );
            }
            Err(e) => {
                state.log(
                    "ERROR",
                    format!(
                        "API qBittorrent : création de la catégorie « {category} » impossible : {e}"
                    ),
                );
                category.clear();
            }
        }
    }

    let base_opts = AddOptions {
        category: category.clone(),
        tags: tags.clone(),
        save_path: savepath.clone(),
        paused,
    };
    let mut ok_count = 0usize;
    let mut errors: Vec<String> = Vec::new();
    for url in urls {
        let summary = summarize_add_input(&url);
        match ops::add_any(&state, &url, base_opts.clone()).await {
            Ok(_) => ok_count += 1,
            Err(e) => errors.push(format!("{summary}: {e}")),
        }
    }
    for (fname, bytes) in files {
        match ops::add_torrent_file(&state, &fname, bytes, base_opts.clone()).await {
            Ok(_) => ok_count += 1,
            Err(e) => errors.push(e),
        }
    }
    if ok_count > 0 {
        state.log(
            "INFO",
            format!("API qBittorrent : {ok_count} torrent(s) ajouté(s)"),
        );
        ok_text("Ok.")
    } else if errors.is_empty() {
        ok_text("Fails.")
    } else {
        state.log(
            "ERROR",
            format!("API qBittorrent : ajout échoué : {}", errors.join(" | ")),
        );
        ok_text("Fails.")
    }
}

pub async fn torrents_delete(
    State(state): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let hashes = split_hashes(form.get("hashes").map(|s| s.as_str()).unwrap_or(""));
    if hashes.is_empty() {
        return ok_text("Ok.");
    }
    let hashes = arr_hashes(&state, hashes).await;
    let delete_files = form
        .get("deleteFiles")
        .map(|v| v == "true" || v == "1")
        .unwrap_or(false);
    ops::delete_torrents(&state, &hashes, delete_files).await;
    ok_text("Ok.")
}

pub async fn torrents_pause(
    State(state): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let hashes = split_hashes(form.get("hashes").map(|s| s.as_str()).unwrap_or(""));
    if !hashes.is_empty() {
        let hashes = arr_hashes(&state, hashes).await;
        ops::pause_torrents(&state, &hashes).await;
    }
    ok_text("Ok.")
}

pub async fn torrents_resume(
    State(state): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let hashes = split_hashes(form.get("hashes").map(|s| s.as_str()).unwrap_or(""));
    if !hashes.is_empty() {
        let hashes = arr_hashes(&state, hashes).await;
        ops::resume_torrents(&state, &hashes).await;
    }
    ok_text("Ok.")
}

pub async fn torrents_noop() -> Response {
    ok_text("Ok.")
}

pub async fn torrents_set_category(
    State(state): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let hashes = arr_hashes(
        &state,
        split_hashes(form.get("hashes").map(|s| s.as_str()).unwrap_or("")),
    )
    .await;
    let category = form
        .get("category")
        .cloned()
        .unwrap_or_default()
        .trim()
        .to_string();
    match ops::set_category(&state, &hashes, &category).await {
        Ok(()) => ok_text("Ok."),
        // Même réponse que qBittorrent pour une catégorie inexistante.
        Err(ops::UnknownCategory) => err_text(StatusCode::CONFLICT, "Incorrect category name"),
    }
}

// ---------------------------------------------------------------------------
// Actions qBittorrent sans équivalent débridé
//
// Les *arr appellent ces routes ; plutôt qu'un 404, on répond comme
// qBittorrent. Quand l'action demandée changerait réellement un état que
// l'appelant relira, on refuse explicitement (409) au lieu de simuler un succès.
// ---------------------------------------------------------------------------

fn form_flag(form: &HashMap<String, String>, key: &str) -> bool {
    form.get(key)
        .map(|v| v.trim().eq_ignore_ascii_case("true") || v.trim() == "1")
        .unwrap_or(false)
}

/// `topPrio`, `bottomPrio`, `increasePrio`, `decreasePrio` : la file n'est pas
/// réordonnable. qBittorrent répond 409 quand la file est indisponible, cas que
/// Sonarr/Radarr ignorent proprement.
pub async fn torrents_queue_prio() -> Response {
    err_text(
        StatusCode::CONFLICT,
        "Torrent queue reordering is not supported",
    )
}

/// `setForceStart` : le démarrage forcé (hors limites de file) n'existe pas ;
/// `value=false` correspond déjà à l'état réel.
pub async fn torrents_set_force_start(Form(form): Form<HashMap<String, String>>) -> Response {
    if form_flag(&form, "value") {
        err_text(StatusCode::CONFLICT, "Force start is not supported")
    } else {
        ok_text("Ok.")
    }
}

/// `setSuperSeeding` : aucun partage n'a lieu ; seul `value=false` est vrai.
pub async fn torrents_set_super_seeding(Form(form): Form<HashMap<String, String>>) -> Response {
    if form_flag(&form, "value") {
        err_text(StatusCode::CONFLICT, "Super seeding is not supported")
    } else {
        ok_text("Ok.")
    }
}

/// `setAutoManagement` : la gestion automatique (auto_tmm) n'existe pas ;
/// seul `enable=false` correspond à l'état réel.
pub async fn torrents_set_auto_management(Form(form): Form<HashMap<String, String>>) -> Response {
    if form_flag(&form, "enable") {
        err_text(
            StatusCode::CONFLICT,
            "Automatic torrent management is not supported",
        )
    } else {
        ok_text("Ok.")
    }
}

/// `setShareLimits` : les torrents ne sont jamais partagés et le ratio est
/// déclaré atteint dès la fin du téléchargement : toute limite est déjà
/// satisfaite, l'accepter ne masque aucun écart.
pub async fn torrents_set_share_limits() -> Response {
    ok_text("Ok.")
}

/// `setLocation` : déplacer des données n'est pas pris en charge ; refus
/// explicite plutôt qu'un succès qui laisserait `save_path` inchangé.
pub async fn torrents_set_location(Form(form): Form<HashMap<String, String>>) -> Response {
    let location = form.get("location").map(|s| s.trim()).unwrap_or_default();
    if location.is_empty() {
        return err_text(StatusCode::BAD_REQUEST, "Save path cannot be empty");
    }
    err_text(
        StatusCode::CONFLICT,
        "Changing torrent location is not supported",
    )
}

// ---------------------------------------------------------------------------
// Tags
// ---------------------------------------------------------------------------

/// `torrents/tags` : tags connus (portés par au moins un torrent).
pub async fn tags(State(state): State<Arc<AppState>>) -> Json<Value> {
    let torrents = arr_torrents(&state).await;
    Json(json!(known_tags(&torrents)))
}

pub async fn add_tags(
    State(state): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let hashes = split_hashes(form.get("hashes").map(|s| s.as_str()).unwrap_or(""));
    let added = parse_tags(form.get("tags").map(|s| s.as_str()).unwrap_or(""));
    if added.is_empty() {
        return ok_text("Ok.");
    }
    let list = ops::resolve_hashes(&state, &arr_hashes(&state, hashes).await).await;
    let extra = added.join(",");
    state
        .torrents
        .update_many(&list, |t| {
            let next = normalize_tags(&format!("{},{extra}", t.tags));
            if next == t.tags {
                return false;
            }
            t.tags = next;
            true
        })
        .await;
    ok_text("Ok.")
}

/// `removeTags` : retire les tags listés, ou tous les tags si la liste est vide
/// (comportement qBittorrent).
pub async fn remove_tags(
    State(state): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let hashes = split_hashes(form.get("hashes").map(|s| s.as_str()).unwrap_or(""));
    let removed = parse_tags(form.get("tags").map(|s| s.as_str()).unwrap_or(""));
    let list = ops::resolve_hashes(&state, &arr_hashes(&state, hashes).await).await;
    strip_tags(&state, &list, &removed).await;
    ok_text("Ok.")
}

/// Retire des tags des torrents désignés (tous les tags si `removed` est vide).
async fn strip_tags(state: &Arc<AppState>, hashes: &[String], removed: &[String]) {
    state
        .torrents
        .update_many(hashes, |t| {
            let next = if removed.is_empty() {
                String::new()
            } else {
                normalize_tags(
                    &torrent_tags(t)
                        .filter(|tag| !removed.iter().any(|r| r == tag))
                        .collect::<Vec<_>>()
                        .join(","),
                )
            };
            if next == t.tags {
                return false;
            }
            t.tags = next;
            true
        })
        .await;
}

/// `createTags` : il n'existe pas de registre de tags indépendant des
/// torrents (un tag existe tant qu'un torrent le porte) ; un tag créé seul
/// n'apparaîtrait pas dans `torrents/tags`, d'où un refus explicite.
/// `addTags` crée implicitement les tags, comme qBittorrent.
pub async fn create_tags() -> Response {
    err_text(
        StatusCode::CONFLICT,
        "Standalone tags are not supported, use addTags",
    )
}

/// `deleteTags` : retire les tags listés de tous les torrents.
pub async fn delete_tags(
    State(state): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let removed = parse_tags(form.get("tags").map(|s| s.as_str()).unwrap_or(""));
    if !removed.is_empty() {
        let all = state.torrents.hashes().await;
        strip_tags(&state, &all, &removed).await;
    }
    ok_text("Ok.")
}

pub async fn torrents_files(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let hash = q
        .get("hash")
        .map(|s| s.trim().to_lowercase())
        .unwrap_or_default();
    let Some(t) = arr_torrent(&state, &hash).await else {
        return hash_not_found();
    };
    let files: Vec<Value> = t
        .files
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let progress = if f.status == FileStatus::Done {
                1.0
            } else if f.size > 0 {
                (f.downloaded as f64 / f.size as f64).clamp(0.0, 1.0)
            } else {
                0.0
            };
            json!({
                "index": i,
                // Chemin réellement écrit sur disque (assaini), relatif à `save_path`.
                "name": file_path_on_disk(&t, f),
                "size": f.size,
                "progress": progress,
                "priority": if f.selected { 1 } else { 0 },
                "is_seed": false,
                "piece_range": [0, 0],
                "availability": 1.0
            })
        })
        .collect();
    Json(Value::Array(files)).into_response()
}

pub async fn torrents_properties(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let hash = q
        .get("hash")
        .map(|s| s.trim().to_lowercase())
        .unwrap_or_default();
    let Some(t) = arr_torrent(&state, &hash).await else {
        return hash_not_found();
    };
    let size = t.effective_size();
    let progress = t.progress();
    let downloaded = t.effective_downloaded();
    let now_ts = now();
    Json(json!({
        "hash": &t.hash,
        "infohash_v1": &t.hash,
        "infohash_v2": "",
        "name": &t.name,
        "save_path": &t.save_path,
        // Pas de dossier de téléchargement temporaire (`temp_path_enabled` = false).
        "download_path": "",
        "comment": "",
        "created_by": "",
        "creation_date": t.added_on,
        "addition_date": t.added_on,
        "completion_date": t.completion_on.unwrap_or(0),
        "last_seen": t.last_activity,
        "total_size": size,
        "total_downloaded": downloaded,
        "total_downloaded_session": downloaded,
        "total_uploaded": 0,
        "total_uploaded_session": 0,
        "total_wasted": 0,
        "dl_limit": 0,
        "up_limit": 0,
        "dl_speed": t.dlspeed,
        "dl_speed_avg": t.dlspeed,
        "up_speed": 0,
        "up_speed_avg": 0,
        "eta": qbit_eta(&t),
        "time_elapsed": (now_ts - t.added_on).max(0),
        "seeding_time": 0,
        "share_ratio": share_ratio(&t),
        "nb_connections": 1,
        "nb_connections_limit": 100,
        "peers": t.seeders.unwrap_or(0),
        "peers_total": t.seeders.unwrap_or(0),
        "seeds": t.seeders.unwrap_or(0),
        "seeds_total": t.seeders.unwrap_or(0),
        "piece_size": 0,
        "pieces_have": 0,
        "pieces_num": 0,
        "reannounce": 0,
        "progress": progress
    }))
    .into_response()
}

pub async fn torrents_trackers(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let hash = q
        .get("hash")
        .map(|s| s.trim().to_lowercase())
        .unwrap_or_default();
    let Some(t) = arr_torrent(&state, &hash).await else {
        return hash_not_found();
    };
    let mut trackers: Vec<Value> = Vec::new();
    if !t.tracker.is_empty() {
        trackers.push(json!({
            "url": &t.tracker,
            "status": 2,
            "tier": 0,
            "num_peers": t.seeders.unwrap_or(0),
            "num_seeds": t.seeders.unwrap_or(0),
            "num_leeches": 0,
            "num_downloaded": 0,
            "msg": ""
        }));
    }
    for (url, msg) in [
        ("** [DHT] **", "AllDebrid"),
        ("** [PeX] **", "AllDebrid"),
        ("** [LSD] **", "AllDebrid"),
    ] {
        trackers.push(json!({
            "url": url,
            "status": 2,
            "tier": -1,
            "num_peers": 0,
            "num_seeds": 0,
            "num_leeches": 0,
            "num_downloaded": 0,
            "msg": msg
        }));
    }
    Json(Value::Array(trackers)).into_response()
}

// ---------------------------------------------------------------------------
// Catégories
// ---------------------------------------------------------------------------

pub async fn categories(State(state): State<Arc<AppState>>) -> Json<Value> {
    let cfg = state.config.get().await;
    Json(Value::Object(categories_map(&cfg)))
}

/// Catégories au format qBittorrent, avec le dossier réellement utilisé
/// (`default_save_path/<catégorie>` quand aucun chemin n'est configuré).
/// qBittorrent n'expose pas de catégorie racine : seules les catégories
/// configurées sont listées.
fn categories_map(cfg: &crate::config::Config) -> serde_json::Map<String, Value> {
    cfg.categories
        .keys()
        .map(|name| {
            (
                name.clone(),
                json!({"name": name, "savePath": cfg.category_save_path(name)}),
            )
        })
        .collect()
}

pub async fn create_category(
    State(state): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let name = form.get("category").map(String::as_str).unwrap_or_default();
    let save_path = form.get("savePath").map(String::as_str).unwrap_or_default();
    match state.config.set_category(name, save_path).await {
        Ok(name) => {
            state.torrents.touch();
            state.log("INFO", format!("Catégorie créée : {name}"));
        }
        Err(ConfigError::MissingCategory) => {
            return (StatusCode::BAD_REQUEST, "Missing category").into_response();
        }
        Err(e) => state.log("ERROR", e.to_string()),
    }
    ok_text("Ok.")
}

pub async fn edit_category(
    State(state): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let name = form.get("category").map(String::as_str).unwrap_or_default();
    let save_path = form.get("savePath").map(String::as_str).unwrap_or_default();
    match state.config.set_category(name, save_path).await {
        Ok(name) => {
            state.torrents.touch();
            state.log("INFO", format!("Catégorie modifiée : {name}"));
        }
        Err(ConfigError::MissingCategory) => {
            return (StatusCode::BAD_REQUEST, "Missing category").into_response();
        }
        Err(e) => state.log("ERROR", e.to_string()),
    }
    ok_text("Ok.")
}

pub async fn remove_categories(
    State(state): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let raw = form.get("categories").cloned().unwrap_or_default();
    let names: Vec<String> = raw
        .split(['\n', ',', '|'])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if let Err(e) = state.config.remove_categories(&names).await {
        state.log("ERROR", e.to_string());
    } else if !names.is_empty() {
        state.torrents.touch();
        state.log(
            "INFO",
            format!("Catégorie(s) supprimée(s) : {}", names.join(", ")),
        );
    }
    ok_text("Ok.")
}

// ---------------------------------------------------------------------------
// Transfert / Sync
// ---------------------------------------------------------------------------

fn transfer_info_value(torrents: &[Torrent]) -> Value {
    let dl_speed: u64 = torrents
        .iter()
        .filter(|t| t.state == TorrentState::Downloading)
        .map(|t| t.dlspeed)
        .sum();
    // Volume cumulé : somme du champ `downloaded` exposé par `torrents/info`
    // pour tous les torrents connus (pas seulement les actifs), donc
    // non décroissant tant qu'aucun torrent n'est supprimé. Il n'existe pas de
    // compteur de session distinct.
    let dl_data: u64 = torrents.iter().map(Torrent::effective_downloaded).sum();
    json!({
        "dl_info_speed": dl_speed,
        "dl_info_data": dl_data,
        "up_info_speed": 0,
        "up_info_data": 0,
        "dl_rate_limit": 0,
        "up_rate_limit": 0,
        "dht_nodes": 0,
        "connection_status": "connected",
        "queueing": true,
        "use_alt_speed_limits": false,
        "last_external_address_v4": "",
        "last_external_address_v6": ""
    })
}

pub async fn transfer_info(State(state): State<Arc<AppState>>) -> Json<Value> {
    let torrents = arr_torrents(&state).await;
    Json(transfer_info_value(&torrents))
}

pub async fn sync_maindata(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    // Révision lue avant l'instantané : une mutation concurrente donnera au
    // plus une réponse complète de trop, jamais un changement manqué.
    let cur = state.torrents.revision();
    let torrents = arr_torrents(&state).await;
    if let Some(rid) = q.get("rid").and_then(|s| s.parse::<u64>().ok())
        && rid == cur
        && rid != 0
    {
        return Json(json!({"rid": cur}));
    }
    let cfg = state.config.get().await;
    let mut torrents_map = serde_json::Map::new();
    for t in &torrents {
        torrents_map.insert(t.hash.clone(), torrent_to_qbit(t));
    }
    let cats = categories_map(&cfg);
    let server_state = transfer_info_value(&torrents);
    Json(json!({
        "rid": cur,
        "full_update": true,
        "torrents": torrents_map,
        "categories": cats,
        "tags": known_tags(&torrents),
        "server_state": server_state
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{FileStatus, Torrent, TorrentFile};
    use crate::test_support::{
        MockAd, TestApp, body_json, body_text, get_req, post_empty, post_form, post_multipart,
        send, test_password,
    };
    use axum::Router;
    use serde_json::Value;
    use uuid::Uuid;

    async fn login(router: &Router) -> String {
        let resp = send(
            router,
            post_form(
                "/api/v2/auth/login",
                None,
                &[("username", "admin"), ("password", test_password())],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()[header::CONTENT_TYPE],
            "text/plain; charset=utf-8"
        );
        let sc = resp
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(sc.starts_with("SID="));
        assert!(sc.contains("HttpOnly"));
        assert_eq!(body_text(resp).await, "Ok.");
        sc.split(';').next().unwrap().to_string()
    }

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
        app.state.torrents.insert(t).await;
    }

    fn file(
        rel: &str,
        size: u64,
        downloaded: u64,
        status: FileStatus,
        selected: bool,
    ) -> TorrentFile {
        TorrentFile {
            name: rel.to_string(),
            rel_path: rel.to_string(),
            size,
            link: format!("https://alldebrid.com/f/{rel}"),
            link_via: "alldebrid".to_string(),
            selected,
            downloaded,
            status,
            error: None,
        }
    }

    fn find<'a>(list: &'a Value, hash: &str) -> &'a Value {
        list.as_array()
            .unwrap()
            .iter()
            .find(|t| t["hash"] == hash)
            .unwrap_or_else(|| panic!("torrent {hash} absent"))
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn login_failure_success_and_logout() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();

        // Sans authentification
        let resp = send(&router, get_req("/api/v2/app/version", None)).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(body_text(resp).await, "Forbidden");

        // Mauvais identifiants
        let resp = send(
            &router,
            post_form(
                "/api/v2/auth/login",
                None,
                &[("username", "admin"), ("password", "nope")],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(resp.headers().get(header::SET_COOKIE).is_none());
        assert_eq!(body_text(resp).await, "Fails.");

        let cookie = login(&router).await;
        let resp = send(&router, get_req("/api/v2/app/version", Some(&cookie))).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(body_text(resp).await, "v4.6.7");

        let resp = send(&router, post_empty("/api/v2/auth/logout", Some(&cookie))).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let clear = resp
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(clear.contains("Max-Age=0"));
        assert!(clear.contains("SameSite=Lax"));
        assert_eq!(body_text(resp).await, "Ok.");
        let resp = send(&router, get_req("/api/v2/app/version", Some(&cookie))).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn app_version_webapi_and_build_info() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let cookie = login(&router).await;

        let resp = send(&router, get_req("/api/v2/app/webapiVersion", Some(&cookie))).await;
        assert_eq!(body_text(resp).await, "2.9.3");

        let resp = send(&router, get_req("/api/v2/app/buildInfo", Some(&cookie))).await;
        let v = body_json(resp).await;
        assert_eq!(v["bitness"], 64);
        assert!(v["qt"].is_string());
        assert!(v["libtorrent"].is_string());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn preferences_get_and_set_preferences_validation() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let cookie = login(&router).await;

        let resp = send(&router, get_req("/api/v2/app/preferences", Some(&cookie))).await;
        let prefs = body_json(resp).await;
        assert_eq!(
            prefs["save_path"],
            app.state.config.get().await.default_save_path.as_str()
        );
        assert_eq!(prefs["max_active_downloads"], 2);
        assert_eq!(prefs["start_paused"], false);
        assert_eq!(prefs["web_ui_username"], "admin");
        assert_eq!(prefs["web_ui_port"], 3000);
        assert_eq!(prefs["dht"], true);
        assert_eq!(prefs["queueing_enabled"], true);

        let new_path = app.dir.child("new-downloads");
        let body = json!({
            "save_path": new_path.to_string_lossy(),
            "max_active_downloads": 7,
            "start_paused": true,
            "web_ui_username": "boss"
        })
        .to_string();
        let resp = send(
            &router,
            post_form(
                "/api/v2/app/setPreferences",
                Some(&cookie),
                &[("json", &body)],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(body_text(resp).await, "Ok.");
        {
            let cfg = app.state.config.get().await;
            assert_eq!(cfg.max_concurrent_downloads, 7);
            assert!(cfg.add_paused_default);
            assert_eq!(cfg.web_username, "boss");
            assert_eq!(cfg.default_save_path, new_path.to_string_lossy());
        }
        let resp = send(&router, get_req("/api/v2/app/preferences", Some(&cookie))).await;
        let prefs = body_json(resp).await;
        assert_eq!(prefs["max_active_downloads"], 7);
        assert_eq!(prefs["start_paused"], true);
        assert_eq!(prefs["web_ui_username"], "boss");

        let resp = send(
            &router,
            post_form("/api/v2/app/setPreferences", Some(&cookie), &[]),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let resp = send(
            &router,
            post_form(
                "/api/v2/app/setPreferences",
                Some(&cookie),
                &[("json", "{invalid")],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn set_preferences_username_change_revokes_other_sessions() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let current = login(&router).await;
        let other = login(&router).await;
        assert_ne!(current, other);

        let set_prefs = |cookie: String, body: String| {
            let router = router.clone();
            async move {
                send(
                    &router,
                    post_form(
                        "/api/v2/app/setPreferences",
                        Some(&cookie),
                        &[("json", &body)],
                    ),
                )
                .await
            }
        };
        let status_of = |cookie: String| {
            let router = router.clone();
            async move {
                send(&router, get_req("/api/v2/app/version", Some(&cookie)))
                    .await
                    .status()
            }
        };

        // Un changement sans identifiant ne révoque rien.
        let resp = set_prefs(current.clone(), json!({"start_paused": true}).to_string()).await;
        assert_eq!(body_text(resp).await, "Ok.");
        assert_eq!(status_of(other.clone()).await, StatusCode::OK);

        // Changement d'identifiant : l'appelant reste connecté, l'autre session est révoquée.
        let resp = set_prefs(
            current.clone(),
            json!({"web_ui_username": "boss"}).to_string(),
        )
        .await;
        assert_eq!(body_text(resp).await, "Ok.");
        assert_eq!(status_of(current.clone()).await, StatusCode::OK);
        assert_eq!(status_of(other).await, StatusCode::FORBIDDEN);
        let logs = app.state.logs.lock().unwrap().clone();
        assert!(
            logs.iter()
                .any(|l| l.message.contains("API qBittorrent : les autres sessions"))
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn torrents_info_serialization_filters_sort_and_pagination() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let cookie = login(&router).await;

        let h = |c: char| c.to_string().repeat(40);
        let mut alpha = torrent(&h('1'), "Alpha");
        alpha.state = TorrentState::Downloading;
        alpha.ad_ready = true;
        alpha.files_fetched = true;
        alpha.availability = Availability::Available;
        alpha.size = 1000;
        alpha.total_size = 1000;
        alpha.downloaded = 250;
        alpha.dlspeed = 100;
        alpha.added_on = 100;
        alpha.category = "tv".into();
        alpha.tags = "sonarr, auto".into();
        alpha.tracker = "udp://tracker.example:80".into();
        alpha.magnet = Some("magnet:?xt=urn:btih:111".into());
        alpha.save_path = "/dl/tv".into();
        alpha.content_path = "/dl/tv/Alpha.mkv".into();
        alpha.seeders = Some(5);
        alpha.files = vec![
            file("Alpha.mkv", 1000, 250, FileStatus::Downloading, true),
            file("notes.txt", 10, 0, FileStatus::Skipped, false),
        ];
        insert(&app, alpha).await;

        let mut beta = torrent(&h('2'), "Beta");
        beta.state = TorrentState::Fetching;
        beta.ad_ready = false;
        beta.availability = Availability::DebridDownloading;
        beta.size = 2000;
        beta.total_size = 2000;
        beta.added_on = 200;
        beta.category = "tv".into();
        beta.tags = "sonarr".into();
        beta.seeders = Some(3);
        beta.ad_status = "Downloading".into();
        insert(&app, beta).await;

        let mut gamma = torrent(&h('3'), "Gamma");
        gamma.state = TorrentState::Queued;
        gamma.ad_ready = true;
        gamma.files_fetched = true;
        gamma.size = 3000;
        gamma.added_on = 300;
        gamma.category = "movies".into();
        insert(&app, gamma).await;

        let mut delta = torrent(&h('4'), "Delta");
        delta.state = TorrentState::Completed;
        delta.availability = Availability::Available;
        delta.size = 4000;
        delta.total_size = 4000;
        delta.downloaded = 4000;
        delta.added_on = 400;
        delta.completion_on = Some(450);
        delta.category = "tv".into();
        insert(&app, delta).await;

        let mut epsilon = torrent(&h('5'), "Epsilon");
        epsilon.state = TorrentState::Paused;
        epsilon.paused = true;
        epsilon.size = 5000;
        epsilon.downloaded = 100;
        epsilon.added_on = 500;
        epsilon.category = "movies".into();
        insert(&app, epsilon).await;

        let mut zeta = torrent(&h('6'), "Zeta");
        zeta.state = TorrentState::Error;
        zeta.availability = Availability::Unavailable;
        zeta.error = Some("no peer".into());
        zeta.added_on = 600;
        zeta.category = "tv".into();
        insert(&app, zeta).await;

        let mut eta = torrent(&h('7'), "Eta");
        eta.state = TorrentState::Error;
        eta.availability = Availability::Error;
        eta.added_on = 700;
        insert(&app, eta).await;

        // Tous les torrents, tri par défaut : added_on décroissant.
        let resp = send(&router, get_req("/api/v2/torrents/info", Some(&cookie))).await;
        let all = body_json(resp).await;
        assert_eq!(all.as_array().unwrap().len(), 7);
        assert_eq!(all[0]["name"], "Eta");

        let a = find(&all, &h('1'));
        assert_eq!(a["state"], "downloading");
        assert_eq!(a["progress"], 0.25);
        assert_eq!(a["size"], 1000);
        assert_eq!(a["downloaded"], 250);
        assert_eq!(a["amount_left"], 750);
        assert_eq!(a["dlspeed"], 100);
        assert_eq!(a["eta"], 7);
        assert_eq!(a["category"], "tv");
        assert_eq!(a["tags"], "sonarr, auto");
        assert_eq!(a["save_path"], "/dl/tv");
        assert_eq!(a["content_path"], "/dl/tv/Alpha.mkv");
        assert_eq!(a["tracker"], "udp://tracker.example:80");
        assert_eq!(a["magnet_uri"], "magnet:?xt=urn:btih:111");
        assert_eq!(a["infohash_v1"], h('1'));
        assert_eq!(a["num_seeds"], 5);
        assert_eq!(a["availability"], 1.0);
        assert_eq!(a["added_on"], 100);

        let b = find(&all, &h('2'));
        assert_eq!(b["state"], "downloading");
        assert_eq!(b["availability"], 0.0);
        assert_eq!(b["progress"], 0.0);
        assert_eq!(b["eta"], 8640000);

        let d = find(&all, &h('4'));
        assert_eq!(d["state"], "pausedUP");
        assert_eq!(d["progress"], 1.0);
        assert_eq!(d["amount_left"], 0);
        assert_eq!(d["completion_on"], 450);
        assert_eq!(d["eta"], 0);
        assert_eq!(d["downloaded"], 4000);
        assert_eq!(d["ratio"], 1.0);
        assert_eq!(d["ratio_limit"], 1.0);

        let z = find(&all, &h('6'));
        assert_eq!(z["state"], "error");
        let g = find(&all, &h('3'));
        assert_eq!(g["state"], "queuedDL");
        let e = find(&all, &h('5'));
        assert_eq!(e["state"], "pausedDL");

        // Filtres
        let names = |v: Value| -> Vec<String> {
            let mut n: Vec<String> = v
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["name"].as_str().unwrap().to_string())
                .collect();
            n.sort();
            n
        };
        for (query, expected) in [
            ("filter=downloading", vec!["Alpha", "Beta"]),
            ("filter=seeding", vec!["Delta"]),
            ("filter=completed", vec!["Delta"]),
            // `paused` inclut `pausedUP` (torrents terminés), comme qBittorrent.
            ("filter=paused", vec!["Delta", "Epsilon"]),
            ("filter=active", vec!["Alpha"]),
            // `inactive` est le complément exact de `active`.
            (
                "filter=inactive",
                vec!["Beta", "Delta", "Epsilon", "Eta", "Gamma", "Zeta"],
            ),
            ("filter=errored", vec!["Eta", "Zeta"]),
            ("filter=stalled", vec![]),
            (
                "filter=unknown",
                vec!["Alpha", "Beta", "Delta", "Epsilon", "Eta", "Gamma", "Zeta"],
            ),
            ("category=tv", vec!["Alpha", "Beta", "Delta", "Zeta"]),
            (
                "category=all",
                vec!["Alpha", "Beta", "Delta", "Epsilon", "Eta", "Gamma", "Zeta"],
            ),
            ("tag=sonarr", vec!["Alpha", "Beta"]),
            (
                &format!("hashes={}|{}", h('1'), h('4')),
                vec!["Alpha", "Delta"],
            ),
            ("hashes=unknown", vec![]),
        ] {
            let resp = send(
                &router,
                get_req(&format!("/api/v2/torrents/info?{query}"), Some(&cookie)),
            )
            .await;
            assert_eq!(names(body_json(resp).await), expected, "requête {query}");
        }

        // Tri et pagination
        let resp = send(
            &router,
            get_req(
                "/api/v2/torrents/info?sort=name&reverse=false",
                Some(&cookie),
            ),
        )
        .await;
        let v = body_json(resp).await;
        assert_eq!(v[0]["name"], "Alpha");
        assert_eq!(v[6]["name"], "Zeta");

        let resp = send(
            &router,
            get_req(
                "/api/v2/torrents/info?sort=size&reverse=true",
                Some(&cookie),
            ),
        )
        .await;
        let v = body_json(resp).await;
        assert_eq!(v[0]["name"], "Epsilon");
        assert_eq!(v[1]["name"], "Delta");
        assert_eq!(v[4]["name"], "Alpha");

        let resp = send(
            &router,
            get_req(
                "/api/v2/torrents/info?sort=dlspeed&reverse=true&limit=1",
                Some(&cookie),
            ),
        )
        .await;
        let v = body_json(resp).await;
        assert_eq!(v.as_array().unwrap().len(), 1);
        assert_eq!(v[0]["name"], "Alpha");

        let resp = send(
            &router,
            get_req(
                "/api/v2/torrents/info?sort=added_on&reverse=false&offset=1&limit=2",
                Some(&cookie),
            ),
        )
        .await;
        let v = body_json(resp).await;
        assert_eq!(v.as_array().unwrap().len(), 2);
        assert_eq!(v[0]["name"], "Beta");
        assert_eq!(v[1]["name"], "Gamma");

        let resp = send(
            &router,
            get_req(
                "/api/v2/torrents/info?sort=progress&reverse=false",
                Some(&cookie),
            ),
        )
        .await;
        assert_eq!(body_json(resp).await.as_array().unwrap().len(), 7);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn torrents_add_multipart_magnets_file_and_errors() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let cookie = login(&router).await;
        let dest = app.dir.child("downloads/dest");
        let dest_str = dest.to_string_lossy().to_string();

        let ready = format!("magnet:?xt=urn:btih:{}&dn=ready-mp", "1".repeat(40));
        let slow = format!("magnet:?xt=urn:btih:{}&dn=slow-mp", "2".repeat(40));
        let urls = format!("{ready}\n{slow}\n");
        let resp = send(
            &router,
            post_multipart(
                "/api/v2/torrents/add",
                Some(&cookie),
                "boundary123",
                &[
                    ("urls", None, urls.as_bytes()),
                    ("category", None, b"tv"),
                    ("tags", None, b"sonarr, auto"),
                    ("savepath", None, dest_str.as_bytes()),
                    ("paused", None, b"true"),
                ],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(body_text(resp).await, "Ok.");
        {
            assert_eq!(app.state.torrents.list().await.len(), 2);
            let t = app.state.torrents.get(&"1".repeat(40)).await.unwrap();
            assert!(t.paused);
            assert_eq!(t.state, TorrentState::Paused);
            assert_eq!(t.category, "tv");
            assert_eq!(t.tags, "sonarr, auto");
            assert_eq!(t.save_path, dest_str);
            let s = app.state.torrents.get(&"2".repeat(40)).await.unwrap();
            assert!(!s.ad_ready);
        }

        // Fichier .torrent via multipart
        let resp = send(
            &router,
            post_multipart(
                "/api/v2/torrents/add",
                Some(&cookie),
                "boundary456",
                &[
                    ("torrents", Some("fake.torrent"), b"torrent-bytes-here"),
                    ("category", None, b"movies"),
                    ("stopped", None, b"false"),
                ],
            ),
        )
        .await;
        assert_eq!(body_text(resp).await, "Ok.");
        let has_file = app
            .state
            .torrents
            .read(|mut ts| ts.any(|t| t.name == "file-torrent" && t.category == "movies"))
            .await;
        assert!(has_file);
        assert_eq!(mock.with_inner(|s| s.file_upload_count), 1);
        assert!(mock.with_inner(|s| s.file_upload_bodies[0].len()) > 10);

        // Erreurs : aucun champ, magnet invalide, erreur AllDebrid
        let resp = send(
            &router,
            post_multipart("/api/v2/torrents/add", Some(&cookie), "b1", &[]),
        )
        .await;
        assert_eq!(body_text(resp).await, "Fails.");

        let resp = send(
            &router,
            post_multipart(
                "/api/v2/torrents/add",
                Some(&cookie),
                "b2",
                &[("urls", None, b"not-a-magnet")],
            ),
        )
        .await;
        assert_eq!(body_text(resp).await, "Fails.");

        // Limite AllDebrid atteinte : le torrent est accepté et mis en pause
        // en attendant qu'un créneau se libère.
        mock.with_inner(|s| {
            s.upload_error = Some(("MAGNET_TOO_MANY_ACTIVE".into(), "too many".into()));
        });
        let resp = send(
            &router,
            post_multipart(
                "/api/v2/torrents/add",
                Some(&cookie),
                "b3",
                &[(
                    "urls",
                    None,
                    format!("magnet:?xt=urn:btih:{}&dn=other", "3".repeat(40)).as_bytes(),
                )],
            ),
        )
        .await;
        assert_eq!(body_text(resp).await, "Ok.");
        let other = app.state.torrents.get(&"3".repeat(40)).await.unwrap();
        assert!(other.ad_upload_pending);
        assert!(other.paused);
        assert_eq!(other.state, TorrentState::Paused);
        assert!(other.error.is_none());

        // Autre erreur AllDebrid : toujours refusée.
        mock.with_inner(|s| {
            s.upload_error = Some(("MAGNET_MUST_BE_PREMIUM".into(), "premium".into()));
        });
        let resp = send(
            &router,
            post_multipart(
                "/api/v2/torrents/add",
                Some(&cookie),
                "b4",
                &[(
                    "urls",
                    None,
                    format!("magnet:?xt=urn:btih:{}&dn=premium", "4".repeat(40)).as_bytes(),
                )],
            ),
        )
        .await;
        assert_eq!(body_text(resp).await, "Fails.");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn torrents_add_accepts_sonarr_form_when_multipart_boundary_is_missing() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let cookie = login(&router).await;

        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/api/v2/torrents/add")
            .header("cookie", cookie)
            .header("content-type", "multipart/form-data")
            .body(axum::body::Body::from(format!(
                "urls=magnet%3A%3Fxt%3Durn%3Abtih%3A{}%26dn%3Dsonarr",
                "1".repeat(40)
            )))
            .unwrap();
        let resp = send(&router, req).await;

        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(body_text(resp).await, "Ok.");
        assert!(app.state.torrents.get(&"1".repeat(40)).await.is_some());
        let logs = app.state.logs.lock().unwrap();
        assert!(logs.iter().any(|entry| {
            entry
                .message
                .contains("boundary multipart absente, repli vers formulaire URL-encodé")
        }));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn torrents_pause_resume_aliases_recheck_category_and_delete() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let cookie = login(&router).await;

        let hash = "a".repeat(40);
        let mut t = torrent(&hash, "pausable");
        t.state = TorrentState::Downloading;
        t.ad_ready = true;
        t.files_fetched = true;
        insert(&app, t).await;

        let resp = send(
            &router,
            post_form(
                "/api/v2/torrents/pause",
                Some(&cookie),
                &[("hashes", &hash)],
            ),
        )
        .await;
        assert_eq!(body_text(resp).await, "Ok.");
        let cur = app.state.torrents.get(&hash).await.unwrap();
        assert_eq!(cur.state, TorrentState::Paused);
        assert!(cur.paused);

        let resp = send(
            &router,
            post_form(
                "/api/v2/torrents/resume",
                Some(&cookie),
                &[("hashes", &hash)],
            ),
        )
        .await;
        assert_eq!(body_text(resp).await, "Ok.");
        assert_eq!(
            app.state.torrents.get(&hash).await.unwrap().state,
            TorrentState::Queued
        );

        let resp = send(
            &router,
            post_form("/api/v2/torrents/stop", Some(&cookie), &[("hashes", &hash)]),
        )
        .await;
        assert_eq!(body_text(resp).await, "Ok.");
        assert_eq!(
            app.state.torrents.get(&hash).await.unwrap().state,
            TorrentState::Paused
        );

        let resp = send(
            &router,
            post_form(
                "/api/v2/torrents/start",
                Some(&cookie),
                &[("hashes", &hash)],
            ),
        )
        .await;
        assert_eq!(body_text(resp).await, "Ok.");
        assert_eq!(
            app.state.torrents.get(&hash).await.unwrap().state,
            TorrentState::Queued
        );

        for ep in ["/api/v2/torrents/recheck", "/api/v2/torrents/reannounce"] {
            let resp = send(&router, post_empty(ep, Some(&cookie))).await;
            assert_eq!(body_text(resp).await, "Ok.");
        }

        app.state.config.set_category("anime", "").await.unwrap();
        let resp = send(
            &router,
            post_form(
                "/api/v2/torrents/setCategory",
                Some(&cookie),
                &[("hashes", &hash), ("category", "anime")],
            ),
        )
        .await;
        assert_eq!(body_text(resp).await, "Ok.");
        assert_eq!(
            app.state.torrents.get(&hash).await.unwrap().category,
            "anime"
        );

        // Suppression avec fichiers + magnet AllDebrid
        let save = app.dir.child("downloads");
        tokio::fs::create_dir_all(&save).await.unwrap();
        let f = save.join("episode.mkv");
        tokio::fs::write(&f, b"video").await.unwrap();
        let del_hash = "b".repeat(40);
        mock.with_inner(|s| {
            s.insert_magnet(42, &del_hash, "to-delete", 4, vec![]);
        });
        let mut td = torrent(&del_hash, "to-delete");
        td.state = TorrentState::Completed;
        td.alldebrid_id = Some(42);
        td.save_path = save.to_string_lossy().to_string();
        td.base_dir = save.to_string_lossy().to_string();
        td.content_path = f.to_string_lossy().to_string();
        td.files = vec![file("episode.mkv", 5, 5, FileStatus::Done, true)];
        insert(&app, td).await;

        let resp = send(
            &router,
            post_form(
                "/api/v2/torrents/delete",
                Some(&cookie),
                &[("hashes", &del_hash), ("deleteFiles", "true")],
            ),
        )
        .await;
        assert_eq!(body_text(resp).await, "Ok.");
        assert!(app.state.torrents.get(&del_hash).await.is_none());
        assert!(!f.exists());
        let mut deleted = false;
        for _ in 0..50 {
            if mock.with_inner(|s| s.deleted_ids.contains(&42)) {
                deleted = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(deleted);

        // Suppression sans fichiers
        let keep = save.join("keep.mkv");
        tokio::fs::write(&keep, b"keep").await.unwrap();
        let keep_hash = "c".repeat(40);
        let mut tk = torrent(&keep_hash, "keep");
        tk.save_path = save.to_string_lossy().to_string();
        tk.base_dir = save.to_string_lossy().to_string();
        tk.content_path = keep.to_string_lossy().to_string();
        tk.files = vec![file("keep.mkv", 4, 4, FileStatus::Done, true)];
        insert(&app, tk).await;
        let resp = send(
            &router,
            post_form(
                "/api/v2/torrents/delete",
                Some(&cookie),
                &[("hashes", &keep_hash), ("deleteFiles", "false")],
            ),
        )
        .await;
        assert_eq!(body_text(resp).await, "Ok.");
        assert!(keep.exists());

        let resp = send(
            &router,
            post_form("/api/v2/torrents/delete", Some(&cookie), &[]),
        )
        .await;
        assert_eq!(body_text(resp).await, "Ok.");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn torrents_files_properties_and_trackers() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let cookie = login(&router).await;

        let hash = "d".repeat(40);
        let mut t = torrent(&hash, "details");
        t.state = TorrentState::Downloading;
        // Taille sélectionnée (200) = somme des fichiers sélectionnés.
        t.size = 200;
        t.total_size = 210;
        t.downloaded = 150;
        t.seeders = Some(4);
        t.tracker = "udp://tracker.test:1337".into();
        t.save_path = "/dl".into();
        t.content_path = "/dl/details.mkv".into();
        t.completion_on = Some(500);
        t.files = vec![
            file("ep1.mkv", 100, 100, FileStatus::Done, true),
            file("ep2.mkv", 100, 50, FileStatus::Downloading, true),
            file("sample.txt", 10, 0, FileStatus::Skipped, false),
        ];
        insert(&app, t).await;

        let resp = send(
            &router,
            get_req(
                &format!("/api/v2/torrents/files?hash={hash}"),
                Some(&cookie),
            ),
        )
        .await;
        let files = body_json(resp).await;
        assert_eq!(files.as_array().unwrap().len(), 3);
        assert_eq!(files[0]["index"], 0);
        assert_eq!(files[0]["name"], "ep1.mkv");
        assert_eq!(files[0]["size"], 100);
        assert_eq!(files[0]["progress"], 1.0);
        assert_eq!(files[0]["priority"], 1);
        assert_eq!(files[0]["is_seed"], false);
        assert_eq!(files[0]["availability"], 1.0);
        assert_eq!(files[1]["progress"], 0.5);
        assert_eq!(files[2]["priority"], 0);
        assert_eq!(files[2]["progress"], 0.0);

        let resp = send(
            &router,
            get_req("/api/v2/torrents/files?hash=unknown", Some(&cookie)),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);

        let resp = send(
            &router,
            get_req(
                &format!("/api/v2/torrents/properties?hash={hash}"),
                Some(&cookie),
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let props = body_json(resp).await;
        assert_eq!(props["hash"], hash);
        assert_eq!(props["name"], "details");
        assert_eq!(props["total_size"], 200);
        assert_eq!(props["total_downloaded"], 150);
        assert_eq!(props["dl_speed"], 0);
        assert_eq!(props["eta"], 8640000);
        assert_eq!(props["save_path"], "/dl");
        assert_eq!(props["completion_date"], 500);
        assert_eq!(props["seeds"], 4);
        assert_eq!(props["seeds_total"], 4);
        assert_eq!(props["peers"], 4);
        assert!((props["progress"].as_f64().unwrap() - 150.0 / 200.0).abs() < 1e-9);

        let resp = send(
            &router,
            get_req("/api/v2/torrents/properties?hash=unknown", Some(&cookie)),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);

        let resp = send(
            &router,
            get_req(
                &format!("/api/v2/torrents/trackers?hash={hash}"),
                Some(&cookie),
            ),
        )
        .await;
        let trackers = body_json(resp).await;
        assert_eq!(trackers.as_array().unwrap().len(), 4);
        assert_eq!(trackers[0]["url"], "udp://tracker.test:1337");
        assert_eq!(trackers[0]["status"], 2);
        assert_eq!(trackers[1]["url"], "** [DHT] **");
        assert_eq!(trackers[2]["url"], "** [PeX] **");
        assert_eq!(trackers[3]["url"], "** [LSD] **");

        let resp = send(
            &router,
            get_req("/api/v2/torrents/trackers?hash=unknown", Some(&cookie)),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn categories_crud_persists_in_config() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let cookie = login(&router).await;

        let resp = send(
            &router,
            get_req("/api/v2/torrents/categories", Some(&cookie)),
        )
        .await;
        let cats = body_json(resp).await;
        // Pas de catégorie racine factice : qBittorrent n'en expose pas.
        assert_eq!(cats, json!({}));

        let tv_path = app.dir.child("tv").to_string_lossy().to_string();
        let resp = send(
            &router,
            post_form(
                "/api/v2/torrents/createCategory",
                Some(&cookie),
                &[("category", "tv"), ("savePath", &tv_path)],
            ),
        )
        .await;
        assert_eq!(body_text(resp).await, "Ok.");

        let resp = send(
            &router,
            get_req("/api/v2/torrents/categories", Some(&cookie)),
        )
        .await;
        let cats = body_json(resp).await;
        assert_eq!(cats["tv"]["name"], "tv");
        assert_eq!(cats["tv"]["savePath"], tv_path);

        let resp = send(
            &router,
            post_form(
                "/api/v2/torrents/createCategory",
                Some(&cookie),
                &[("category", "tv")],
            ),
        )
        .await;
        assert_eq!(body_text(resp).await, "Ok.");
        let resp = send(
            &router,
            post_form(
                "/api/v2/torrents/createCategory",
                Some(&cookie),
                &[("category", "  ")],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        let new_path = app.dir.child("tv2").to_string_lossy().to_string();
        let resp = send(
            &router,
            post_form(
                "/api/v2/torrents/editCategory",
                Some(&cookie),
                &[("category", "tv"), ("savePath", &new_path)],
            ),
        )
        .await;
        assert_eq!(body_text(resp).await, "Ok.");
        assert_eq!(
            app.state.config.get().await.categories["tv"].save_path,
            new_path
        );

        // Crée aussi une seconde catégorie puis supprime les deux (séparateurs variés).
        let resp = send(
            &router,
            post_form(
                "/api/v2/torrents/createCategory",
                Some(&cookie),
                &[("category", "movies"), ("savePath", &new_path)],
            ),
        )
        .await;
        assert_eq!(body_text(resp).await, "Ok.");
        let resp = send(
            &router,
            post_form(
                "/api/v2/torrents/removeCategories",
                Some(&cookie),
                &[("categories", "tv\nmovies,other")],
            ),
        )
        .await;
        assert_eq!(body_text(resp).await, "Ok.");
        assert!(app.state.config.get().await.categories.is_empty());

        // La configuration a bien été sauvegardée sur disque.
        let loaded = crate::config::Config::load(&app.dir.child("config.json"));
        assert!(loaded.categories.is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn transfer_info_and_sync_maindata() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let cookie = login(&router).await;

        let mut t1 = torrent(&"1".repeat(40), "one");
        t1.state = TorrentState::Downloading;
        t1.dlspeed = 500;
        t1.downloaded = 1500;
        insert(&app, t1).await;

        let mut t2 = torrent(&"2".repeat(40), "two");
        t2.state = TorrentState::Downloading;
        t2.dlspeed = 200;
        t2.downloaded = 300;
        insert(&app, t2).await;

        let mut t3 = torrent(&"3".repeat(40), "three");
        t3.state = TorrentState::Completed;
        t3.downloaded = 9999;
        insert(&app, t3).await;

        let resp = send(&router, get_req("/api/v2/transfer/info", Some(&cookie))).await;
        let info = body_json(resp).await;
        assert_eq!(info["dl_info_speed"], 700);
        // Volume cumulé sur tous les torrents, terminés compris.
        assert_eq!(info["dl_info_data"], 1500 + 300 + 9999);
        assert_eq!(info["up_info_speed"], 0);
        assert_eq!(info["connection_status"], "connected");
        assert_eq!(info["queueing"], true);

        let rid = app.state.torrents.revision();
        let resp = send(&router, get_req("/api/v2/sync/maindata", Some(&cookie))).await;
        let sync = body_json(resp).await;
        assert_eq!(sync["rid"], rid);
        assert_eq!(sync["full_update"], true);
        assert_eq!(sync["torrents"]["1".repeat(40).as_str()]["name"], "one");
        assert_eq!(sync["torrents"].as_object().unwrap().len(), 3);
        assert!(sync["categories"].is_object());
        assert!(sync["tags"].is_array());
        assert_eq!(sync["server_state"]["dl_info_speed"], 700);

        // rid identique : réponse légère sans full_update.
        let resp = send(
            &router,
            get_req(&format!("/api/v2/sync/maindata?rid={rid}"), Some(&cookie)),
        )
        .await;
        let sync = body_json(resp).await;
        assert_eq!(sync["rid"], rid);
        assert!(sync.get("full_update").is_none());

        // rid différent : mise à jour complète.
        let resp = send(
            &router,
            get_req(
                &format!("/api/v2/sync/maindata?rid={}", rid - 1),
                Some(&cookie),
            ),
        )
        .await;
        let sync = body_json(resp).await;
        assert_eq!(sync["full_update"], true);
    }

    /// Option « signaler l'échec aux *arr » : un torrent en échec définitif
    /// disparaît de l'API qBittorrent (nouvelle révision), reste dans le
    /// registre, et réapparaît après une relance depuis l'interface.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn definitive_failures_are_hidden_from_arr_when_enabled() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let cookie = login(&router).await;

        let dead = "d".repeat(40);
        let alive = "a".repeat(40);
        mock.with_inner(|s| {
            s.insert_magnet(900, &dead, "dead", 15, vec![]);
        });
        let mut t = torrent(&dead, "dead");
        t.alldebrid_id = Some(900);
        t.state = TorrentState::Error;
        t.availability = Availability::Unavailable;
        t.error = Some("Introuvable".into());
        insert(&app, t).await;
        let mut t = torrent(&alive, "alive");
        t.state = TorrentState::Downloading;
        insert(&app, t).await;

        let info = || async {
            let resp = send(&router, get_req("/api/v2/torrents/info", Some(&cookie))).await;
            let list = body_json(resp).await;
            let mut hashes: Vec<String> = list
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["hash"].as_str().unwrap().to_string())
                .collect();
            hashes.sort();
            hashes
        };
        let status = |ep: &'static str| {
            let router = router.clone();
            let cookie = cookie.clone();
            let dead = dead.clone();
            async move {
                send(
                    &router,
                    get_req(&format!("/api/v2/torrents/{ep}?hash={dead}"), Some(&cookie)),
                )
                .await
                .status()
            }
        };

        // Option inactive (défaut) : le torrent en erreur reste visible.
        crate::manager::sync_arr_failure_reports(&app.state).await;
        assert_eq!(info().await, vec![alive.clone(), dead.clone()]);
        for ep in ["properties", "files", "trackers"] {
            assert_eq!(status(ep).await, StatusCode::OK, "{ep}");
        }

        // Option active (sans relance automatique : échec définitif immédiat).
        let rid = app.state.torrents.revision();
        crate::test_support::patch_config(
            &app.state,
            ConfigPatch {
                report_failures_to_arr: Some(true),
                ..Default::default()
            },
        )
        .await;
        crate::manager::sync_arr_failure_reports(&app.state).await;
        assert_ne!(app.state.torrents.revision(), rid);
        assert!(
            app.state
                .torrents
                .get(&dead)
                .await
                .unwrap()
                .arr_failure_reported
        );
        assert_eq!(info().await, vec![alive.clone()]);
        for ep in ["properties", "files", "trackers"] {
            assert_eq!(status(ep).await, StatusCode::NOT_FOUND, "{ep}");
        }
        let resp = send(
            &router,
            get_req(&format!("/api/v2/sync/maindata?rid={rid}"), Some(&cookie)),
        )
        .await;
        let sync = body_json(resp).await;
        assert_eq!(sync["full_update"], true);
        let map = sync["torrents"].as_object().unwrap();
        assert!(map.contains_key(&alive));
        assert!(!map.contains_key(&dead));

        // Journal : une seule fois.
        crate::manager::sync_arr_failure_reports(&app.state).await;
        let logged = app
            .state
            .logs
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.level == "INFO" && l.message.contains("signalé aux *arr"))
            .count();
        assert_eq!(logged, 1);

        // `hashes=all` ignore le torrent masqué (la pause le ferait réapparaître).
        let resp = send(
            &router,
            post_form(
                "/api/v2/torrents/pause",
                Some(&cookie),
                &[("hashes", "all")],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(!app.state.torrents.get(&dead).await.unwrap().paused);
        assert!(app.state.torrents.get(&alive).await.unwrap().paused);

        // Relance depuis l'interface : il n'est plus en échec définitif.
        ops::retry_torrent(&app.state, &dead).await.unwrap();
        assert_eq!(
            app.state.torrents.get(&dead).await.unwrap().state,
            TorrentState::Fetching
        );
        let rid = app.state.torrents.revision();
        crate::manager::sync_arr_failure_reports(&app.state).await;
        assert_ne!(app.state.torrents.revision(), rid);
        assert!(
            !app.state
                .torrents
                .get(&dead)
                .await
                .unwrap()
                .arr_failure_reported
        );
        assert_eq!(info().await, vec![alive.clone(), dead.clone()]);
        assert_eq!(status("properties").await, StatusCode::OK);

        // De nouveau masqué : une suppression explicite reste appliquée.
        app.state
            .torrents
            .edit(&dead, |t| {
                t.state = TorrentState::Error;
                t.availability = Availability::Unavailable;
            })
            .await;
        assert_eq!(info().await, vec![alive.clone()]);
        let resp = send(
            &router,
            post_form(
                "/api/v2/torrents/delete",
                Some(&cookie),
                &[("hashes", &dead)],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(app.state.torrents.get(&dead).await.is_none());
    }

    /// Non-régression : la progression d'un téléchargement (mutation déférée,
    /// sans action utilisateur) doit changer le `rid` de `sync/maindata`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sync_maindata_reports_download_progress_and_category_changes() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let cookie = login(&router).await;

        let hash = "7".repeat(40);
        let mut t = torrent(&hash, "seven");
        t.state = TorrentState::Downloading;
        t.files = vec![file("a.mkv", 1000, 0, FileStatus::Downloading, true)];
        insert(&app, t).await;

        let maindata = |rid: u64| {
            let router = router.clone();
            let cookie = cookie.clone();
            async move {
                let uri = format!("/api/v2/sync/maindata?rid={rid}");
                body_json(send(&router, get_req(&uri, Some(&cookie))).await).await
            }
        };
        let rid = body_json(send(&router, get_req("/api/v2/sync/maindata", Some(&cookie))).await)
            .await["rid"]
            .as_u64()
            .unwrap();
        assert!(maindata(rid).await.get("torrents").is_none());

        // Progression d'un fichier, comme le fait la tâche de téléchargement.
        let h = app.state.torrents.handle(&hash).await.unwrap();
        app.state
            .torrents
            .update_deferred(&h, |t| t.record_file_progress(0, 400))
            .await
            .unwrap();
        let sync = maindata(rid).await;
        let new_rid = sync["rid"].as_u64().unwrap();
        assert_ne!(new_rid, rid);
        assert_eq!(sync["full_update"], true);
        assert_eq!(sync["torrents"][hash.as_str()]["downloaded"], 400);

        // Vitesses recalculées par le gestionnaire (`update_all`).
        app.state
            .torrents
            .update_all(|t| {
                t.dlspeed = 123;
                true
            })
            .await;
        let sync = maindata(new_rid).await;
        assert_eq!(sync["torrents"][hash.as_str()]["dlspeed"], 123);
        let rid = sync["rid"].as_u64().unwrap();

        // Catégorie créée : présente dans la réponse, donc nouvelle révision.
        let resp = send(
            &router,
            post_form(
                "/api/v2/torrents/createCategory",
                Some(&cookie),
                &[("category", "docs"), ("savePath", "/downloads/docs")],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let sync = maindata(rid).await;
        assert_ne!(sync["rid"].as_u64().unwrap(), rid);
        assert!(sync["categories"]["docs"].is_object());
    }

    /// Constat 1 : le `savePath` d'une catégorie sans dossier est le chemin
    /// réellement utilisé (`default_save_path/<catégorie>`).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn categories_expose_resolved_save_path() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let cookie = login(&router).await;

        let movies = app.dir.child("films").to_string_lossy().to_string();
        app.state.config.set_category("tv", "").await.unwrap();
        app.state
            .config
            .set_category("movies", &movies)
            .await
            .unwrap();
        let cfg = app.state.config.get().await;
        let tv_expected = cfg.resolve_save_path("tv", "");
        assert!(tv_expected.ends_with("/tv"));

        let cats = body_json(
            send(
                &router,
                get_req("/api/v2/torrents/categories", Some(&cookie)),
            )
            .await,
        )
        .await;
        assert_eq!(cats["tv"]["savePath"], tv_expected.as_str());
        assert_eq!(cats["movies"]["savePath"], movies.as_str());

        let sync =
            body_json(send(&router, get_req("/api/v2/sync/maindata", Some(&cookie))).await).await;
        assert_eq!(sync["categories"]["tv"]["savePath"], tv_expected.as_str());
        assert_eq!(sync["categories"]["movies"]["savePath"], movies.as_str());
    }

    /// Constat 2 : routes appelées par les *arr, sans 404 ni succès trompeur.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn arr_routes_answer_without_misleading_success() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let cookie = login(&router).await;
        let hash = "e".repeat(40);
        let mut t = torrent(&hash, "arr");
        t.save_path = "/dl".into();
        insert(&app, t).await;

        let post = |path: &'static str, form: Vec<(&'static str, String)>| {
            let router = router.clone();
            let cookie = cookie.clone();
            async move {
                let form: Vec<(&str, &str)> = form.iter().map(|(k, v)| (*k, v.as_str())).collect();
                send(&router, post_form(path, Some(&cookie), &form)).await
            }
        };
        let hashes = || ("hashes", hash.clone());

        for path in [
            "/api/v2/torrents/topPrio",
            "/api/v2/torrents/bottomPrio",
            "/api/v2/torrents/increasePrio",
            "/api/v2/torrents/decreasePrio",
        ] {
            let resp = post(path, vec![hashes()]).await;
            assert_eq!(resp.status(), StatusCode::CONFLICT, "route {path}");
        }
        for (path, key) in [
            ("/api/v2/torrents/setForceStart", "value"),
            ("/api/v2/torrents/setSuperSeeding", "value"),
            ("/api/v2/torrents/setAutoManagement", "enable"),
        ] {
            let resp = post(path, vec![hashes(), (key, "false".into())]).await;
            assert_eq!(resp.status(), StatusCode::OK, "route {path} false");
            assert_eq!(body_text(resp).await, "Ok.");
            let resp = post(path, vec![hashes(), (key, "true".into())]).await;
            assert_eq!(resp.status(), StatusCode::CONFLICT, "route {path} true");
        }
        let resp = post(
            "/api/v2/torrents/setShareLimits",
            vec![
                hashes(),
                ("ratioLimit", "1".into()),
                ("seedingTimeLimit", "-1".into()),
            ],
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);

        let resp = post(
            "/api/v2/torrents/setLocation",
            vec![hashes(), ("location", "/elsewhere".into())],
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        assert_eq!(
            app.state.torrents.get(&hash).await.unwrap().save_path,
            "/dl"
        );
        let resp = post(
            "/api/v2/torrents/setLocation",
            vec![hashes(), ("location", " ".into())],
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        let resp = post("/api/v2/torrents/createTags", vec![("tags", "x".into())]).await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
    }

    /// Constat 2 : `addTags` / `removeTags` / `deleteTags` modifient réellement
    /// les tags, visibles dans `tags`, `info` et `sync/maindata`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tags_routes_really_update_torrent_tags() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let cookie = login(&router).await;
        let h1 = "1".repeat(40);
        let h2 = "2".repeat(40);
        let mut t1 = torrent(&h1, "one");
        t1.tags = "sonarr".into();
        insert(&app, t1).await;
        insert(&app, torrent(&h2, "two")).await;
        let tags_of = |h: &str| {
            let state = app.state.clone();
            let h = h.to_string();
            async move { state.torrents.get(&h).await.unwrap().tags }
        };

        let resp = send(
            &router,
            post_form(
                "/api/v2/torrents/addTags",
                Some(&cookie),
                &[("hashes", &h1.to_uppercase()), ("tags", "a, b,sonarr")],
            ),
        )
        .await;
        assert_eq!(body_text(resp).await, "Ok.");
        assert_eq!(tags_of(&h1).await, "sonarr, a, b");
        assert_eq!(tags_of(&h2).await, "");

        let resp = send(
            &router,
            post_form(
                "/api/v2/torrents/addTags",
                Some(&cookie),
                &[("hashes", "all"), ("tags", "c")],
            ),
        )
        .await;
        assert_eq!(body_text(resp).await, "Ok.");
        assert_eq!(tags_of(&h2).await, "c");

        let resp = send(&router, get_req("/api/v2/torrents/tags", Some(&cookie))).await;
        assert_eq!(body_json(resp).await, json!(["a", "b", "c", "sonarr"]));
        let sync =
            body_json(send(&router, get_req("/api/v2/sync/maindata", Some(&cookie))).await).await;
        assert_eq!(sync["tags"], json!(["a", "b", "c", "sonarr"]));

        let resp = send(
            &router,
            post_form(
                "/api/v2/torrents/removeTags",
                Some(&cookie),
                &[("hashes", &h1), ("tags", "a")],
            ),
        )
        .await;
        assert_eq!(body_text(resp).await, "Ok.");
        assert_eq!(tags_of(&h1).await, "sonarr, b, c");

        let resp = send(
            &router,
            post_form(
                "/api/v2/torrents/deleteTags",
                Some(&cookie),
                &[("tags", "c")],
            ),
        )
        .await;
        assert_eq!(body_text(resp).await, "Ok.");
        assert_eq!(tags_of(&h1).await, "sonarr, b");
        assert_eq!(tags_of(&h2).await, "");

        // Sans liste de tags, `removeTags` retire tous les tags.
        let resp = send(
            &router,
            post_form(
                "/api/v2/torrents/removeTags",
                Some(&cookie),
                &[("hashes", &h1)],
            ),
        )
        .await;
        assert_eq!(body_text(resp).await, "Ok.");
        assert_eq!(tags_of(&h1).await, "");
        let resp = send(&router, get_req("/api/v2/torrents/tags", Some(&cookie))).await;
        assert_eq!(body_json(resp).await, json!([]));
    }

    /// Constat 3 : `setCategory` refuse une catégorie inconnue (409), accepte
    /// `hashes=all` et les hashes en majuscules, et la chaîne vide retire la catégorie.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn set_category_validates_category_and_resolves_hashes() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let cookie = login(&router).await;
        let h1 = "a".repeat(40);
        let h2 = "b".repeat(40);
        insert(&app, torrent(&h1, "one")).await;
        insert(&app, torrent(&h2, "two")).await;
        let set = |hashes: String, category: &'static str| {
            let router = router.clone();
            let cookie = cookie.clone();
            async move {
                send(
                    &router,
                    post_form(
                        "/api/v2/torrents/setCategory",
                        Some(&cookie),
                        &[("hashes", &hashes), ("category", category)],
                    ),
                )
                .await
            }
        };
        let category_of = |h: &str| {
            let state = app.state.clone();
            let h = h.to_string();
            async move { state.torrents.get(&h).await.unwrap().category }
        };

        let resp = set(h1.clone(), "missing").await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        assert_eq!(body_text(resp).await, "Incorrect category name");
        assert_eq!(category_of(&h1).await, "");

        app.state.config.set_category("tv", "").await.unwrap();
        let resp = set(h1.to_uppercase(), "tv").await;
        assert_eq!(body_text(resp).await, "Ok.");
        assert_eq!(category_of(&h1).await, "tv");

        let resp = set("all".into(), "tv").await;
        assert_eq!(body_text(resp).await, "Ok.");
        assert_eq!(category_of(&h2).await, "tv");

        let resp = set("all".into(), "").await;
        assert_eq!(body_text(resp).await, "Ok.");
        assert_eq!(category_of(&h1).await, "");
        assert_eq!(category_of(&h2).await, "");
    }

    /// Constat 4 : une catégorie inconnue à l'ajout est créée (chemin vide).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn torrents_add_creates_unknown_category() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let cookie = login(&router).await;
        let rev = app.state.torrents.revision();

        let magnet = format!("magnet:?xt=urn:btih:{}&dn=newcat", "5".repeat(40));
        let resp = send(
            &router,
            post_form(
                "/api/v2/torrents/add",
                Some(&cookie),
                &[("urls", &magnet), ("category", "anime")],
            ),
        )
        .await;
        assert_eq!(body_text(resp).await, "Ok.");
        let cfg = app.state.config.get().await;
        assert_eq!(cfg.categories["anime"].save_path, "");
        assert_ne!(app.state.torrents.revision(), rev);
        let t = app.state.torrents.get(&"5".repeat(40)).await.unwrap();
        assert_eq!(t.category, "anime");
        assert_eq!(t.save_path, cfg.category_save_path("anime"));

        let cats = body_json(
            send(
                &router,
                get_req("/api/v2/torrents/categories", Some(&cookie)),
            )
            .await,
        )
        .await;
        assert_eq!(cats["anime"]["savePath"], t.save_path.as_str());
    }

    /// Constat 5 : mêmes valeurs d'un endpoint à l'autre (ratio, tri par taille).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn endpoints_report_consistent_ratio_and_size_sort() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let cookie = login(&router).await;

        let done_hash = "c".repeat(40);
        let mut done = torrent(&done_hash, "done");
        done.state = TorrentState::Completed;
        done.size = 10;
        insert(&app, done).await;
        // Taille sélectionnée inconnue : la taille exposée est `total_size`.
        let mut big = torrent(&"d".repeat(40), "big");
        big.total_size = 1_000;
        insert(&app, big).await;

        let info =
            body_json(send(&router, get_req("/api/v2/torrents/info", Some(&cookie))).await).await;
        let props = body_json(
            send(
                &router,
                get_req(
                    &format!("/api/v2/torrents/properties?hash={done_hash}"),
                    Some(&cookie),
                ),
            )
            .await,
        )
        .await;
        assert_eq!(find(&info, &done_hash)["ratio"], 1.0);
        assert_eq!(props["share_ratio"], find(&info, &done_hash)["ratio"]);

        let sorted = body_json(
            send(
                &router,
                get_req(
                    "/api/v2/torrents/info?sort=size&reverse=true",
                    Some(&cookie),
                ),
            )
            .await,
        )
        .await;
        assert_eq!(sorted[0]["name"], "big");
        assert_eq!(sorted[0]["size"], 1_000);
    }

    /// Constat 6 : filtres v4/v5 de `torrents/info`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn torrents_info_supports_v5_filters() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let cookie = login(&router).await;
        let h = |c: char| c.to_string().repeat(40);

        let mut local = torrent(&h('1'), "Local");
        local.state = TorrentState::Downloading;
        local.dlspeed = 10;
        insert(&app, local).await;
        // Phase cloud : AllDebrid télécharge (vitesse cloud non nulle).
        let mut cloud = torrent(&h('2'), "Cloud");
        cloud.state = TorrentState::Fetching;
        cloud.ad_speed = 500;
        cloud.ad_downloaded = 100;
        cloud.total_size = 1000;
        insert(&app, cloud).await;
        // Phase cloud bloquée : aucun seeder.
        let mut stalled = torrent(&h('3'), "Stalled");
        stalled.state = TorrentState::Fetching;
        stalled.ad_status_code = 1;
        stalled.seeders = Some(0);
        insert(&app, stalled).await;
        let mut paused = torrent(&h('4'), "Paused");
        paused.state = TorrentState::Paused;
        paused.paused = true;
        insert(&app, paused).await;
        let mut done = torrent(&h('5'), "Done");
        done.state = TorrentState::Completed;
        insert(&app, done).await;
        let mut failed = torrent(&h('6'), "Failed");
        failed.state = TorrentState::Error;
        insert(&app, failed).await;

        for (filter, expected) in [
            ("stopped", vec!["Done", "Paused"]),
            ("paused", vec!["Done", "Paused"]),
            ("running", vec!["Cloud", "Failed", "Local", "Stalled"]),
            ("resumed", vec!["Cloud", "Failed", "Local", "Stalled"]),
            ("active", vec!["Cloud", "Local"]),
            ("inactive", vec!["Done", "Failed", "Paused", "Stalled"]),
            ("stalled", vec!["Stalled"]),
            ("stalled_downloading", vec!["Stalled"]),
            ("stalled_uploading", vec![]),
            ("checking", vec![]),
            ("moving", vec![]),
            ("errored", vec!["Failed"]),
            ("completed", vec!["Done"]),
            ("seeding", vec!["Done"]),
            ("uploading", vec!["Done"]),
            ("downloading", vec!["Cloud", "Local", "Stalled"]),
        ] {
            let resp = send(
                &router,
                get_req(
                    &format!("/api/v2/torrents/info?filter={filter}"),
                    Some(&cookie),
                ),
            )
            .await;
            let mut names: Vec<String> = body_json(resp)
                .await
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["name"].as_str().unwrap().to_string())
                .collect();
            names.sort();
            assert_eq!(names, expected, "filtre {filter}");
        }
    }

    /// Constat 7 : hash inconnu = 404 ; noms de fichiers = chemins réels sur
    /// disque ; `root_path` / `download_path` cohérents avec les chemins réels.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn files_and_paths_match_disk_layout() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let cookie = login(&router).await;

        for ep in ["files", "properties", "trackers"] {
            let resp = send(
                &router,
                get_req(
                    &format!("/api/v2/torrents/{ep}?hash={}", "f".repeat(40)),
                    Some(&cookie),
                ),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{ep}");
            assert_eq!(body_text(resp).await, "Torrent hash was not found");
        }

        // Plusieurs fichiers sans dossier commun : écrits dans save_path/<nom>.
        let multi_hash = "1".repeat(40);
        let mut multi = torrent(&multi_hash, "Show: S01");
        multi.save_path = "/dl".into();
        multi.base_dir = "/dl/Show_ S01".into();
        multi.content_path = "/dl/Show_ S01".into();
        let mut f1 = file("ep:1.mkv", 10, 0, FileStatus::Pending, true);
        f1.rel_path = "ep_1.mkv".into();
        multi.files = vec![f1, file("ep2.mkv", 10, 0, FileStatus::Pending, true)];
        insert(&app, multi).await;

        // Fichier unique à la racine : pas de dossier racine.
        let single_hash = "2".repeat(40);
        let mut single = torrent(&single_hash, "movie");
        single.save_path = "/dl".into();
        single.base_dir = "/dl".into();
        single.content_path = "/dl/movie.mkv".into();
        single.files = vec![file("movie.mkv", 10, 0, FileStatus::Pending, true)];
        insert(&app, single).await;

        let files = body_json(
            send(
                &router,
                get_req(
                    &format!("/api/v2/torrents/files?hash={multi_hash}"),
                    Some(&cookie),
                ),
            )
            .await,
        )
        .await;
        assert_eq!(files[0]["name"], "Show_ S01/ep_1.mkv");
        assert_eq!(files[1]["name"], "Show_ S01/ep2.mkv");

        let info =
            body_json(send(&router, get_req("/api/v2/torrents/info", Some(&cookie))).await).await;
        let m = find(&info, &multi_hash);
        assert_eq!(m["content_path"], "/dl/Show_ S01");
        assert_eq!(m["root_path"], "/dl/Show_ S01");
        assert_eq!(m["download_path"], "");
        let s = find(&info, &single_hash);
        assert_eq!(s["content_path"], "/dl/movie.mkv");
        assert_eq!(s["root_path"], "");

        let props = body_json(
            send(
                &router,
                get_req(
                    &format!("/api/v2/torrents/properties?hash={multi_hash}"),
                    Some(&cookie),
                ),
            )
            .await,
        )
        .await;
        assert_eq!(props["save_path"], "/dl");
        assert_eq!(props["download_path"], "");
    }

    /// Constat 8 : un échec d'application des préférences n'est pas masqué.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn set_preferences_reports_persistence_failure() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let cookie = login(&router).await;

        // Des déclencheurs refusant toute écriture de la configuration rendent la
        // sauvegarde impossible, sans toucher aux sessions (même base SQLite).
        let conn = rusqlite::Connection::open(app.dir.child("data.sqlite")).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER deny_config_insert BEFORE INSERT ON app_config
                 BEGIN SELECT RAISE(FAIL, 'lecture seule'); END;
             CREATE TRIGGER deny_config_update BEFORE UPDATE ON app_config
                 BEGIN SELECT RAISE(FAIL, 'lecture seule'); END;",
        )
        .unwrap();
        drop(conn);

        let body = json!({"max_active_downloads": 9}).to_string();
        let resp = send(
            &router,
            post_form(
                "/api/v2/app/setPreferences",
                Some(&cookie),
                &[("json", &body)],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_ne!(body_text(resp).await, "Ok.");
        assert_ne!(app.state.config.get().await.max_concurrent_downloads, 9);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn protected_routes_require_authentication() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        for path in [
            "/api/v2/app/preferences",
            "/api/v2/torrents/info",
            "/api/v2/torrents/categories",
            "/api/v2/transfer/info",
            "/api/v2/sync/maindata",
        ] {
            let resp = send(&router, get_req(path, None)).await;
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "route {path}");
        }
        let resp = send(
            &router,
            post_form("/api/v2/torrents/delete", None, &[("hashes", "all")]),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }
}

#[cfg(test)]
mod security_tests {
    use super::*;
    use crate::test_support::{MockAd, TestApp, body_text, post_form, send, test_password};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn login_rate_limit_locks_after_five_failures() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();

        for i in 0..5 {
            let resp = send(
                &router,
                post_form(
                    "/api/v2/auth/login",
                    None,
                    &[("username", "admin"), ("password", &format!("wrong-{i}"))],
                ),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::OK, "tentative {i}");
            assert_eq!(body_text(resp).await, "Fails.");
        }

        // Même le bon mot de passe est refusé pendant le verrouillage.
        let resp = send(
            &router,
            post_form(
                "/api/v2/auth/login",
                None,
                &[("username", "admin"), ("password", test_password())],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(resp.headers().get(header::RETRY_AFTER).is_some());
        assert_eq!(body_text(resp).await, "Fails.");
        let logs = app.state.logs.lock().unwrap().clone();
        assert!(
            logs.iter()
                .any(|l| l.message.contains("temporairement bloquée"))
        );

        // Après levée du verrouillage, la connexion redevient possible.
        app.state.sessions.record_login_success("unknown|admin");
        let resp = send(
            &router,
            post_form(
                "/api/v2/auth/login",
                None,
                &[("username", "admin"), ("password", test_password())],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(body_text(resp).await, "Ok.");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn set_preferences_ignores_username_when_managed_by_env() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        app.state.config.set_credentials_locked(true);
        let router = app.router();
        let cookie = app.session_cookie().await;
        let other = app.session_cookie().await;

        let json = r#"{"web_ui_username":"intrus","start_paused":true}"#;
        let resp = send(
            &router,
            post_form(
                "/api/v2/app/setPreferences",
                Some(&cookie),
                &[("json", json)],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let cfg = app.state.config.get().await;
        assert_eq!(cfg.web_username, "admin");
        // Les autres préférences sont appliquées.
        assert!(cfg.add_paused_default);
        // Aucune révocation : l'identifiant n'a pas changé.
        let resp = send(
            &router,
            crate::test_support::get_req("/api/v2/app/version", Some(&other)),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let logs = app.state.logs.lock().unwrap().clone();
        assert!(
            logs.iter()
                .any(|l| l.message.contains("gérés par l'environnement"))
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn login_marks_cookie_secure_only_when_https_forwarded() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();

        let resp = send(
            &router,
            post_form(
                "/api/v2/auth/login",
                None,
                &[("username", "admin"), ("password", test_password())],
            ),
        )
        .await;
        let cookie = resp.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .to_string();
        assert!(cookie.contains("HttpOnly"));
        assert!(cookie.contains("SameSite=Lax"));
        assert!(!cookie.contains("Secure"));

        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/api/v2/auth/login")
            .header("content-type", "application/x-www-form-urlencoded")
            .header("x-forwarded-proto", "https")
            .body(axum::body::Body::from(format!(
                "username=admin&password={}",
                test_password()
            )))
            .unwrap();
        let resp = send(&router, req).await;
        let cookie = resp.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .to_string();
        assert!(cookie.contains("; Secure"));
    }
}
