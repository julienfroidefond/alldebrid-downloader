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
// Torrents
// ---------------------------------------------------------------------------

mod add;
mod app;
mod categories;
mod tags;
mod torrents;
mod transfer;

pub use add::torrents_add;
pub use app::{build_info, login, logout, preferences, set_preferences, version, webapi_version};
pub use categories::{categories, create_category, edit_category, remove_categories};
pub use tags::{add_tags, create_tags, delete_tags, remove_tags, tags};
pub use torrents::{
    torrents_delete, torrents_files, torrents_info, torrents_noop, torrents_pause,
    torrents_properties, torrents_queue_prio, torrents_resume, torrents_set_auto_management,
    torrents_set_category, torrents_set_force_start, torrents_set_location,
    torrents_set_share_limits, torrents_set_super_seeding, torrents_trackers,
};
pub use transfer::{sync_maindata, transfer_info};

#[cfg(test)]
mod tests;

#[cfg(test)]
mod security_tests;
