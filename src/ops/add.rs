use crate::config::{normalize_extensions, normalize_tags, sanitize_component};
use crate::magnet::{ParsedMagnet, normalize_magnet};
use crate::model::{
    AD_CODE_NONE, Availability, FileStatus, Torrent, TorrentFile, TorrentState, now,
};
use crate::net_guard::{fetch_torrent_url, resolve_public_target};
use crate::state::AppState;
use crate::torrent_info;
use crate::torrent_store::TorrentHandle;
use std::path::PathBuf;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone, Default)]
pub struct AddOptions {
    pub category: String,
    pub tags: String,
    pub save_path: String,
    pub paused: Option<bool>,
}

/// Délai avant de retenter l'envoi d'un torrent en attente à AllDebrid.
const AD_UPLOAD_RETRY_SECS: i64 = 15;

fn build_placeholder_torrent(
    uid: &str,
    hash: &str,
    parsed: &ParsedMagnet,
    magnet: Option<String>,
    opts: &AddOptions,
    cfg: &crate::config::Config,
) -> Torrent {
    let paused = opts.paused.unwrap_or(cfg.add_paused_default);
    let category = opts.category.trim().to_string();
    let save_path = cfg.resolve_save_path(&category, &opts.save_path);
    let ts = now();
    let name = parsed
        .name
        .clone()
        .unwrap_or_else(|| format!("Torrent {}", &hash[..hash.len().min(8)]));
    Torrent {
        uid: uid.to_string(),
        hash: hash.to_string(),
        name,
        magnet,
        ad_status: "Envoi à AllDebrid…".to_string(),
        ad_status_code: AD_CODE_NONE,
        save_path: save_path.clone(),
        base_dir: save_path.clone(),
        content_path: save_path,
        category,
        tags: normalize_tags(&opts.tags),
        state: if paused {
            TorrentState::Paused
        } else {
            TorrentState::Fetching
        },
        availability: Availability::DebridDownloading,
        paused,
        added_on: ts,
        last_activity: ts,
        tracker: parsed.tracker.clone(),
        ..Default::default()
    }
}

pub(super) fn apply_upload_success(t: &mut Torrent, uploaded: &crate::alldebrid::AdUploaded) {
    t.alldebrid_id = Some(uploaded.id);
    t.ad_ready = uploaded.ready;
    if uploaded.ready {
        t.ready_on = Some(now());
    }
    t.ad_status = if uploaded.ready {
        "Ready".to_string()
    } else {
        "Queued".to_string()
    };
    t.ad_status_code = if uploaded.ready { 4 } else { 0 };
    if !uploaded.hash.trim().is_empty() {
        t.hash = uploaded.hash.trim().to_lowercase();
    }
    if !uploaded.name.trim().is_empty() && !uploaded.name.eq_ignore_ascii_case("noname") {
        t.name = uploaded.name.clone();
    }
    if let Some(sz) = uploaded.size
        && sz > 0
    {
        t.total_size = sz;
    }
    t.availability = if uploaded.ready {
        Availability::Available
    } else {
        Availability::DebridDownloading
    };
    t.wait_for_debrid();
    t.error = None;
    t.last_activity = now();
}

/// Message lisible d'un refus d'envoi de magnet par AllDebrid.
pub(super) fn upload_error_message(e: &crate::alldebrid::AdError) -> String {
    match e.code.as_str() {
        "MAGNET_TOO_MANY_ACTIVE" => "AllDebrid : trop de magnets actifs (30 maximum)".to_string(),
        "MAGNET_MUST_BE_PREMIUM" => "AllDebrid : compte premium requis".to_string(),
        "MAGNET_NO_SERVER" => "AllDebrid : serveur refusé (VPN ?)".to_string(),
        _ => format!("AllDebrid : {e}"),
    }
}

/// Retire une entrée en erreur remplacée par un nouvel ajout du même torrent,
/// en annulant un éventuel téléchargement encore en cours.
async fn replace_errored(state: &Arc<AppState>, hash: &str) {
    if let Some(old) = state.torrents.remove(hash).await {
        state.downloads.cancel(&old.hash);
    }
}

/// Magnet minimal reconstruit à partir de l'info-hash (torrents ajoutés par
/// fichier .torrent, sans magnet d'origine), pour pouvoir les renvoyer.
pub(crate) fn magnet_from_hash(hash: &str, name: &str) -> Option<String> {
    if hash.len() != 40 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let dn: String = url::form_urlencoded::byte_serialize(name.trim().as_bytes()).collect();
    Some(if dn.is_empty() {
        format!("magnet:?xt=urn:btih:{hash}")
    } else {
        format!("magnet:?xt=urn:btih:{hash}&dn={dn}")
    })
}

pub async fn add_magnet(
    state: &Arc<AppState>,
    raw_magnet: &str,
    opts: AddOptions,
) -> Result<String, String> {
    let (magnet, parsed) =
        normalize_magnet(raw_magnet).ok_or_else(|| "Lien magnet invalide".to_string())?;
    let cfg = state.config.get().await;
    // Confinement des écritures : dossier explicite hors racines autorisées refusé.
    cfg.checked_save_path(&opts.category, &opts.save_path)?;

    // Doublon : on renvoie le hash existant sauf si l'ancien est en erreur.
    if let Some(existing) = state.torrents.get(&parsed.hash).await {
        if existing.state != TorrentState::Error {
            return Ok(parsed.hash.clone());
        }
        replace_errored(state, &parsed.hash).await;
    }

    let token = cfg.alldebrid_token.trim().to_string();
    let uid = Uuid::new_v4().to_string();
    let mut t = build_placeholder_torrent(
        &uid,
        &parsed.hash,
        &parsed,
        Some(magnet.clone()),
        &opts,
        &cfg,
    );

    if token.is_empty() {
        t.reject("Clé API AllDebrid non configurée");
        state.torrents.insert(t).await;
        state.log("ERROR", "Ajout impossible : clé API AllDebrid manquante");
        return Err("Clé API AllDebrid non configurée".to_string());
    }

    let handle = state.torrents.insert(t).await;
    state.log(
        "INFO",
        format!(
            "Ajout du torrent « {} » ({})",
            parsed.name.clone().unwrap_or_else(|| parsed.hash.clone()),
            parsed.hash
        ),
    );

    let ad = state.alldebrid(token);
    match ad.upload_magnet(&magnet).await {
        Ok(uploaded) => {
            // Le hash renvoyé par AllDebrid peut différer : le registre réindexe.
            let applied = state
                .torrents
                .update(&handle, |t| {
                    apply_upload_success(t, &uploaded);
                    (t.hash.clone(), t.name.clone())
                })
                .await;
            let Some((hash, name)) = applied else {
                // Supprimé ou remplacé pendant l'envoi : on retire le magnet orphelin.
                let _ = ad.magnet_delete(uploaded.id).await;
                return Ok(uploaded.hash.to_lowercase());
            };
            let id = uploaded.id;
            state.log(
                "INFO",
                format!(
                    "Torrent envoyé à AllDebrid : {name} (id {id}, {} )",
                    if uploaded.ready {
                        "disponible immédiatement"
                    } else {
                        "en préparation"
                    }
                ),
            );
            Ok(hash)
        }
        Err(e) if e.code == "MAGNET_TOO_MANY_ACTIVE" => {
            let retry_at = now() + AD_UPLOAD_RETRY_SECS;
            state
                .torrents
                .update(&handle, |t| t.defer_ad_upload(retry_at))
                .await;
            state.log(
                "WARN",
                format!(
                    "AllDebrid saturé : « {} » mis en pause et repris automatiquement dès qu'un créneau se libère",
                    parsed.name.clone().unwrap_or_else(|| parsed.hash.clone())
                ),
            );
            Ok(parsed.hash.clone())
        }
        Err(e) => {
            let msg = upload_error_message(&e);
            state
                .torrents
                .update(&handle, |t| {
                    t.reject(msg.clone());
                    t.ad_status_code = AD_CODE_NONE;
                })
                .await;
            state.log("ERROR", format!("Échec de l'ajout du torrent : {msg}"));
            Err(msg)
        }
    }
}

pub async fn add_torrent_file(
    state: &Arc<AppState>,
    filename: &str,
    bytes: Vec<u8>,
    opts: AddOptions,
) -> Result<String, String> {
    let cfg = state.config.get().await;
    let token = cfg.alldebrid_token.trim().to_string();
    cfg.checked_save_path(&opts.category, &opts.save_path)?;
    let safe_filename = {
        let clean = sanitize_component(filename);
        if clean.is_empty() || clean == "_" {
            "download.torrent".to_string()
        } else if !clean.contains('.') {
            format!("{clean}.torrent")
        } else {
            clean
        }
    };
    // Info-hash calculé localement quand le .torrent est lisible : le doublon
    // est détecté avant l'envoi, sans créer de magnet AllDebrid orphelin.
    let local_hash = torrent_info::info_hash(&bytes);
    if let Some(hash) = &local_hash
        && let Some(existing) = state.torrents.get(hash).await
        && existing.state != TorrentState::Error
    {
        return Ok(hash.clone());
    }
    if token.is_empty() {
        // Comme pour un magnet : l'entrée est créée en erreur pour l'interface
        // (si le hash est connu), puis relançable une fois la clé configurée.
        if let Some(hash) = local_hash {
            replace_errored(state, &hash).await;
            let parsed = ParsedMagnet {
                hash: hash.clone(),
                name: safe_filename
                    .strip_suffix(".torrent")
                    .filter(|n| !n.is_empty())
                    .map(str::to_string),
                tracker: String::new(),
            };
            let uid = Uuid::new_v4().to_string();
            let mut t = build_placeholder_torrent(&uid, &hash, &parsed, None, &opts, &cfg);
            t.reject("Clé API AllDebrid non configurée");
            state.torrents.insert(t).await;
        }
        state.log("ERROR", "Ajout impossible : clé API AllDebrid manquante");
        return Err("Clé API AllDebrid non configurée".to_string());
    }
    let ad = state.alldebrid(token);
    let uploaded = match ad.upload_torrent_file(&safe_filename, &bytes).await {
        Ok(uploaded) => uploaded,
        Err(e) if e.code == "MAGNET_TOO_MANY_ACTIVE" => {
            let Some(hash) = local_hash else {
                return Err(upload_error_message(&e));
            };
            if let Some(existing) = state.torrents.get(&hash).await {
                if existing.state != TorrentState::Error {
                    return Ok(hash);
                }
                replace_errored(state, &hash).await;
            }
            let parsed = ParsedMagnet {
                hash: hash.clone(),
                name: safe_filename
                    .strip_suffix(".torrent")
                    .filter(|n| !n.is_empty())
                    .map(str::to_string),
                tracker: String::new(),
            };
            let uid = Uuid::new_v4().to_string();
            let mut t = build_placeholder_torrent(&uid, &hash, &parsed, None, &opts, &cfg);
            t.defer_ad_upload(now() + AD_UPLOAD_RETRY_SECS);
            if t.name.is_empty() {
                t.name = safe_filename.clone();
            }
            state.torrents.insert(t).await;
            state.log(
                "WARN",
                format!(
                    "AllDebrid saturé : « {} » mis en pause et repris automatiquement dès qu'un créneau se libère",
                    safe_filename
                ),
            );
            return Ok(hash);
        }
        Err(e) => return Err(upload_error_message(&e)),
    };
    let hash = uploaded.hash.trim().to_lowercase();
    if hash.is_empty() {
        let _ = ad.magnet_delete(uploaded.id).await;
        return Err("AllDebrid n'a pas retourné de hash pour ce torrent".to_string());
    }
    if let Some(existing) = state.torrents.get(&hash).await {
        if existing.state != TorrentState::Error {
            // Doublon révélé par AllDebrid (hash non calculable localement) :
            // le magnet en trop est retiré, sauf s'il s'agit du même magnet.
            if existing.alldebrid_id != Some(uploaded.id) {
                let _ = ad.magnet_delete(uploaded.id).await;
            }
            return Ok(hash);
        }
        replace_errored(state, &hash).await;
    }
    let parsed = ParsedMagnet {
        hash: hash.clone(),
        name: if uploaded.name.trim().is_empty() {
            None
        } else {
            Some(uploaded.name.clone())
        },
        tracker: String::new(),
    };
    let uid = Uuid::new_v4().to_string();
    let mut t = build_placeholder_torrent(&uid, &hash, &parsed, None, &opts, &cfg);
    apply_upload_success(&mut t, &uploaded);
    t.hash = hash.clone();
    if t.name.is_empty() && !safe_filename.is_empty() {
        t.name = safe_filename;
    }
    state.torrents.insert(t).await;
    state.log(
        "INFO",
        format!(
            "Torrent ajouté depuis un fichier .torrent : {} (id {})",
            uploaded.name, uploaded.id
        ),
    );
    Ok(hash)
}

/// Renvoie à AllDebrid les torrents mis en pause faute de créneau disponible.
///
/// Appelé régulièrement par le gestionnaire en arrière-plan. En cas de limite
/// toujours atteinte, tous les torrents en attente sont repoussés d'un délai
/// commun pour éviter de marteler l'API.
pub async fn resume_pending_ad_uploads(state: &Arc<AppState>) {
    let token = state
        .config
        .read(|c| c.alldebrid_token.trim().to_string())
        .await;
    if token.is_empty() {
        return;
    }
    let now_ts = now();
    let pending: Vec<Torrent> = state
        .torrents
        .read(|ts| {
            ts.filter(|t| {
                t.ad_upload_pending
                    && t.alldebrid_id.is_none()
                    && t.next_retry_at.is_none_or(|ts| ts <= now_ts)
            })
            .cloned()
            .collect()
        })
        .await;
    if pending.is_empty() {
        return;
    }
    let mut pending = pending;
    pending.sort_by_key(|t| (t.added_on, t.hash.clone()));
    let ad = state.alldebrid(token);
    for t in pending {
        let handle = TorrentHandle::of(&t);
        let still_pending = state.torrents.get(&t.hash).await.is_some_and(|cur| {
            cur.uid == t.uid
                && cur.ad_upload_pending
                && cur.alldebrid_id.is_none()
                && cur.next_retry_at.is_none_or(|ts| ts <= now())
        });
        if !still_pending {
            continue;
        }
        let Some(magnet) = t
            .magnet
            .clone()
            .or_else(|| magnet_from_hash(&t.hash, &t.name))
        else {
            continue;
        };
        match ad.upload_magnet(&magnet).await {
            Ok(uploaded) => {
                let applied = state
                    .torrents
                    .update(&handle, |cur| {
                        cur.ad_upload_pending = false;
                        cur.paused = false;
                        cur.paused_by_limit = false;
                        cur.next_retry_at = None;
                        apply_upload_success(cur, &uploaded);
                        (cur.hash.clone(), cur.name.clone())
                    })
                    .await;
                let Some((_, name)) = applied else {
                    let _ = ad.magnet_delete(uploaded.id).await;
                    continue;
                };
                let id = uploaded.id;
                state.log(
                    "INFO",
                    format!(
                        "Torrent envoyé à AllDebrid après libération d'un créneau : {name} (id {id}, {} )",
                        if uploaded.ready {
                            "disponible immédiatement"
                        } else {
                            "en préparation"
                        }
                    ),
                );
            }
            Err(e) if e.code == "MAGNET_TOO_MANY_ACTIVE" => {
                let next = now() + AD_UPLOAD_RETRY_SECS;
                state
                    .torrents
                    .update_all(|cur| {
                        if cur.ad_upload_pending
                            && cur.alldebrid_id.is_none()
                            && cur.next_retry_at != Some(next)
                        {
                            cur.next_retry_at = Some(next);
                            true
                        } else {
                            false
                        }
                    })
                    .await;
                return;
            }
            Err(e)
                if matches!(
                    e.code.as_str(),
                    "RATE_LIMITED" | "NETWORK_ERROR" | "PARSE_ERROR"
                ) || e.code.starts_with("HTTP_") =>
            {
                let next = now() + AD_UPLOAD_RETRY_SECS;
                state
                    .torrents
                    .update_deferred(&handle, |cur| {
                        cur.next_retry_at = Some(next);
                    })
                    .await;
                return;
            }
            Err(e) => {
                let msg = upload_error_message(&e);
                state
                    .torrents
                    .update(&handle, |cur| {
                        cur.ad_upload_pending = false;
                        cur.next_retry_at = None;
                        cur.reject(msg.clone());
                        cur.ad_status_code = AD_CODE_NONE;
                    })
                    .await;
                state.log(
                    "ERROR",
                    format!("Échec de l'ajout du torrent « {} » : {msg}", t.name),
                );
            }
        }
    }
}

pub async fn add_any(
    state: &Arc<AppState>,
    input: &str,
    opts: AddOptions,
) -> Result<String, String> {
    let s = input.trim();
    if s.is_empty() {
        return Err("Lien vide".to_string());
    }
    if s.to_ascii_lowercase().starts_with("magnet:") {
        return add_magnet(state, s, opts).await;
    }
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let allow_private = state.private_url_fetch_allowed();
        let (filename, bytes) = fetch_torrent_url(s, allow_private).await?;
        return add_torrent_file(state, &filename, bytes, opts).await;
    }
    // Infohash brut
    add_magnet(state, s, opts).await
}

/// Ajoute un fichier HTTP unique à la file locale.
///
/// Le lien peut être un fichier déjà direct ou un lien hébergeur à déverrouiller
/// via AllDebrid. Le hash synthétique permet de réutiliser l'API qBittorrent
/// existante pour le suivi, la pause et la suppression.
#[allow(clippy::too_many_arguments)]
pub async fn add_direct(
    state: &Arc<AppState>,
    url: &str,
    filename: &str,
    size: u64,
    via: &str,
    opts: AddOptions,
    extract: bool,
    extract_extensions: Vec<String>,
) -> Result<String, String> {
    let parsed = url::Url::parse(url.trim()).map_err(|e| format!("URL invalide : {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("Seules les URLs http(s) sont autorisées".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("URL contenant des identifiants refusée".to_string());
    }
    let allow_private = state.private_url_fetch_allowed();
    resolve_public_target(&parsed, allow_private).await?;
    let link_via = match via {
        "direct" | "alldebrid" => via,
        _ => return Err("Mode de lien invalide".to_string()),
    };
    if link_via == "alldebrid"
        && state
            .config
            .read(|c| c.alldebrid_token.trim().is_empty())
            .await
    {
        return Err("Clé API AllDebrid non configurée".to_string());
    }
    let hash = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )[..40]
        .to_string();
    let cfg = state.config.get().await;
    let category = opts.category.trim().to_string();
    let save_path = cfg.checked_save_path(&category, &opts.save_path)?;
    let clean_name = sanitize_component(filename.trim());
    let name = if clean_name == "_" {
        "download".to_string()
    } else {
        clean_name
    };
    let content_path = crate::config::safe_join(&PathBuf::from(&save_path), &name)
        .unwrap_or_else(|| PathBuf::from(&save_path))
        .to_string_lossy()
        .to_string();
    let paused = opts.paused.unwrap_or(cfg.add_paused_default);
    let uid = Uuid::new_v4().to_string();
    let file = TorrentFile {
        name: name.clone(),
        rel_path: name.clone(),
        size,
        link: url.trim().to_string(),
        link_via: link_via.to_string(),
        selected: true,
        status: FileStatus::Pending,
        ..Default::default()
    };
    let extract_extensions = if extract {
        let normalized = normalize_extensions(&extract_extensions);
        if normalized.is_empty() {
            ["nsp", "xci", "nsz", "xcz"]
                .into_iter()
                .map(str::to_string)
                .collect()
        } else {
            normalized
        }
    } else {
        Vec::new()
    };
    let ts = now();
    let torrent = Torrent {
        uid,
        hash: hash.clone(),
        name,
        ad_status: if link_via == "direct" {
            "Lien direct"
        } else {
            "Lien AllDebrid"
        }
        .to_string(),
        ad_ready: true,
        files_fetched: true,
        files: vec![file],
        save_path: save_path.clone(),
        base_dir: save_path.clone(),
        content_path,
        category,
        tags: normalize_tags(&opts.tags),
        extract,
        extract_extensions,
        state: if paused {
            TorrentState::Paused
        } else {
            TorrentState::Queued
        },
        availability: Availability::Available,
        paused,
        size,
        total_size: size,
        added_on: ts,
        last_activity: ts,
        ..Default::default()
    };
    state.torrents.insert(torrent).await;
    let host = parsed.host_str().unwrap_or("hôte inconnu");
    state.log("INFO", format!("Lien direct ajouté vers {host}"));
    Ok(hash)
}
