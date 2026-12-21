use crate::config::{normalize_extensions, normalize_tags, sanitize_component};
use crate::magnet::{ParsedMagnet, normalize_magnet};
use crate::model::{
    AD_CODE_NONE, Availability, FileStatus, Torrent, TorrentFile, TorrentState, now,
};
use crate::net_guard::{fetch_torrent_url, resolve_public_target};
use crate::state::AppState;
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

fn apply_upload_success(t: &mut Torrent, uploaded: &crate::alldebrid::AdUploaded) {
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
fn upload_error_message(e: &crate::alldebrid::AdError) -> String {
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
fn magnet_from_hash(hash: &str, name: &str) -> Option<String> {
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

/// Calcul local de l'info-hash BitTorrent v1 (SHA-1 du dictionnaire `info`
/// bencodé) d'un fichier .torrent.
mod torrent_info {
    /// Chaîne bencodée `<longueur>:<octets>` commençant à `i` : (début, longueur).
    fn string_at(b: &[u8], i: usize) -> Option<(usize, usize)> {
        let colon = b.get(i..)?.iter().position(|&c| c == b':')?;
        let digits = &b[i..i + colon];
        if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
            return None;
        }
        let len: usize = std::str::from_utf8(digits).ok()?.parse().ok()?;
        let start = i + colon + 1;
        (start.checked_add(len)? <= b.len()).then_some((start, len))
    }

    /// Fin (exclue) de la valeur bencodée commençant à `i`.
    fn skip(b: &[u8], i: usize, depth: usize) -> Option<usize> {
        if depth > 64 {
            return None;
        }
        match *b.get(i)? {
            b'i' => Some(i + b.get(i..)?.iter().position(|&c| c == b'e')? + 1),
            b'l' | b'd' => {
                let mut j = i + 1;
                while *b.get(j)? != b'e' {
                    j = skip(b, j, depth + 1)?;
                }
                Some(j + 1)
            }
            b'0'..=b'9' => string_at(b, i).map(|(start, len)| start + len),
            _ => None,
        }
    }

    /// Info-hash hexadécimal (minuscules), ou `None` si le fichier est illisible.
    pub(super) fn info_hash(b: &[u8]) -> Option<String> {
        if b.first() != Some(&b'd') {
            return None;
        }
        let mut j = 1;
        while *b.get(j)? != b'e' {
            let (key_start, key_len) = string_at(b, j)?;
            let value_start = key_start + key_len;
            let value_end = skip(b, value_start, 0)?;
            if &b[key_start..value_start] == b"info" {
                if b.get(value_start) != Some(&b'd') {
                    return None;
                }
                let digest = sha1(&b[value_start..value_end]);
                return Some(digest.iter().map(|x| format!("{x:02x}")).collect());
            }
            j = value_end;
        }
        None
    }

    /// SHA-1 (FIPS 180-4), suffisant pour l'identification des torrents.
    pub(super) fn sha1(data: &[u8]) -> [u8; 20] {
        let mut h: [u32; 5] = [
            0x6745_2301,
            0xEFCD_AB89,
            0x98BA_DCFE,
            0x1032_5476,
            0xC3D2_E1F0,
        ];
        let mut msg = data.to_vec();
        let bit_len = (data.len() as u64).wrapping_mul(8);
        msg.push(0x80);
        while msg.len() % 64 != 56 {
            msg.push(0);
        }
        msg.extend_from_slice(&bit_len.to_be_bytes());
        for chunk in msg.chunks(64) {
            let mut w = [0u32; 80];
            for (slot, word) in w.iter_mut().zip(chunk.chunks(4)) {
                *slot = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
            }
            for i in 16..80 {
                w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
            }
            let [mut a, mut b, mut c, mut d, mut e] = h;
            for (i, wi) in w.iter().enumerate() {
                let (f, k) = match i {
                    0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                    20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                    40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                    _ => (b ^ c ^ d, 0xCA62_C1D6),
                };
                let temp = a
                    .rotate_left(5)
                    .wrapping_add(f)
                    .wrapping_add(e)
                    .wrapping_add(k)
                    .wrapping_add(*wi);
                e = d;
                d = c;
                c = b.rotate_left(30);
                b = a;
                a = temp;
            }
            for (hv, v) in h.iter_mut().zip([a, b, c, d, e]) {
                *hv = hv.wrapping_add(v);
            }
        }
        let mut out = [0u8; 20];
        for (dst, v) in out.chunks_mut(4).zip(h) {
            dst.copy_from_slice(&v.to_be_bytes());
        }
        out
    }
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

/// Supprime du disque les fichiers d'un torrent : uniquement les fichiers
/// listés (et leurs `.part`), les dossiers de staging d'extraction propres au
/// torrent, puis les dossiers devenus vides en remontant jusqu'au
/// `save_path` (exclu). Un dossier partagé avec d'autres torrents (ou
/// contenant des fichiers étrangers) n'est jamais supprimé.
async fn delete_torrent_files(t: &Torrent) {
    if t.save_path.trim().is_empty() {
        return;
    }
    let save = crate::config::clean_path(&PathBuf::from(&t.save_path));
    let base = crate::config::clean_path(&PathBuf::from(if t.base_dir.is_empty() {
        &t.save_path
    } else {
        &t.base_dir
    }));
    // Sécurité : ne supprimer que sous le dossier de destination du torrent.
    let inside = |p: &std::path::Path| p != save && p.starts_with(&save);
    let mut dirs: std::collections::BTreeSet<PathBuf> = std::collections::BTreeSet::new();
    for f in &t.files {
        if f.rel_path.is_empty() {
            continue;
        }
        let Some(joined) = crate::config::safe_join(&base, &f.rel_path) else {
            continue;
        };
        let p = crate::config::clean_path(&joined);
        if !inside(&p) {
            continue;
        }
        let _ = tokio::fs::remove_file(&p).await;
        let _ = tokio::fs::remove_file(crate::downloader::part_path(&p, &t.uid)).await;
        let _ = tokio::fs::remove_file(crate::downloader::legacy_part_path(&p)).await;
        if let Some(parent) = p.parent() {
            dirs.insert(parent.to_path_buf());
        }
    }
    if inside(&base) {
        dirs.insert(base.clone());
    }
    if base.starts_with(&save) {
        crate::extract::remove_stale_staging(&base, &t.uid).await;
    }
    let content = crate::config::clean_path(&PathBuf::from(&t.content_path));
    if inside(&content) {
        if content.is_file() {
            let _ = tokio::fs::remove_file(&content).await;
            if let Some(parent) = content.parent() {
                dirs.insert(parent.to_path_buf());
            }
        } else if content.is_dir() {
            dirs.insert(content);
        }
    }
    // Les plus profonds d'abord ; `remove_dir` échoue sur un dossier non vide.
    let mut ordered: Vec<PathBuf> = dirs.into_iter().collect();
    ordered.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for dir in ordered {
        let mut current = dir;
        while inside(&current) {
            if tokio::fs::remove_dir(&current).await.is_err() {
                break;
            }
            if !current.pop() {
                break;
            }
        }
    }
}

/// Délai maximal d'attente de la fin des tâches annulées avant de supprimer
/// leurs fichiers.
const CANCEL_WAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

pub async fn delete_torrents(state: &Arc<AppState>, hashes: &[String], delete_files: bool) {
    let targets = resolve_hashes(state, hashes).await;
    let removed = state.torrents.remove_many(&targets).await;
    let removed_hashes: Vec<String> = removed.iter().map(|t| t.hash.clone()).collect();
    let freed_ad_slot = removed.iter().any(|t| t.alldebrid_id.is_some());
    // Attendre la fin réelle des tâches annulées : sinon elles pourraient
    // encore écrire (ou déplacer un extrait) après la suppression des fichiers.
    if !state
        .downloads
        .cancel_and_wait(&removed_hashes, CANCEL_WAIT_TIMEOUT)
        .await
    {
        state.log(
            "WARN",
            "Un téléchargement annulé ne s'est pas arrêté à temps ; suppression des fichiers quand même",
        );
    }
    let token = state
        .config
        .read(|c| c.alldebrid_token.trim().to_string())
        .await;
    for t in removed {
        if let Some(id) = t.alldebrid_id
            && !token.is_empty()
        {
            let ad = state.alldebrid(token.clone());
            let state2 = state.clone();
            let hash = t.hash.clone();
            tokio::spawn(async move {
                if let Err(e) = ad.magnet_delete(id).await {
                    state2.log(
                        "WARN",
                        format!("Suppression AllDebrid impossible pour {hash} : {e}"),
                    );
                }
            });
        }
        if delete_files {
            delete_torrent_files(&t).await;
        }
        state.log(
            "INFO",
            format!(
                "Torrent supprimé : {} ({})",
                t.name,
                if delete_files {
                    "fichiers supprimés"
                } else {
                    "fichiers conservés"
                }
            ),
        );
    }
    if freed_ad_slot {
        let pending: Vec<String> = state
            .torrents
            .read(|ts| {
                ts.filter(|t| {
                    t.ad_upload_pending && t.alldebrid_id.is_none() && t.next_retry_at.is_some()
                })
                .map(|t| t.hash.clone())
                .collect()
            })
            .await;
        if !pending.is_empty() {
            state
                .torrents
                .update_many(&pending, |t| {
                    t.next_retry_at = None;
                    true
                })
                .await;
        }
    }
}

/// Hashes visés par une opération groupée (`all` désigne tous les torrents).
pub async fn resolve_hashes(state: &Arc<AppState>, hashes: &[String]) -> Vec<String> {
    if hashes.iter().any(|h| h.trim().eq_ignore_ascii_case("all")) {
        state.torrents.hashes().await
    } else {
        hashes
            .iter()
            .map(|h| h.trim().to_lowercase())
            .filter(|h| !h.is_empty())
            .collect()
    }
}

/// Catégorie inconnue passée à [`set_category`].
#[derive(Debug, PartialEq, Eq)]
pub struct UnknownCategory;

/// Affecte une catégorie aux torrents désignés (`all` accepté). Comme
/// qBittorrent, la catégorie doit exister ; la chaîne vide retire la catégorie.
pub async fn set_category(
    state: &Arc<AppState>,
    hashes: &[String],
    category: &str,
) -> Result<(), UnknownCategory> {
    let category = category.trim();
    if !category.is_empty()
        && !state
            .config
            .read(|cfg| cfg.categories.contains_key(category))
            .await
    {
        return Err(UnknownCategory);
    }
    let list = resolve_hashes(state, hashes).await;
    state
        .torrents
        .update_many(&list, |t| {
            if t.category == category {
                return false;
            }
            t.category = category.to_string();
            true
        })
        .await;
    Ok(())
}

pub async fn pause_torrents(state: &Arc<AppState>, hashes: &[String]) {
    let list = resolve_hashes(state, hashes).await;
    // La pause est appliquée d'abord : le planificateur (`can_start` exige
    // `!paused`) ne peut plus redémarrer le torrent entre l'interruption et la
    // mise en pause. La tâche interrompue libère elle-même son créneau.
    let changed = state.torrents.update_many(&list, Torrent::pause).await;
    state.downloads.interrupt_many(&list);
    if changed {
        state.log("INFO", "Torrent(s) mis en pause");
    }
}

pub async fn resume_torrents(state: &Arc<AppState>, hashes: &[String]) {
    let list = resolve_hashes(state, hashes).await;
    if state.torrents.update_many(&list, Torrent::resume).await {
        state.log("INFO", "Torrent(s) repris");
    }
}

/// Relance manuelle (bouton « Réessayer ») d'un torrent en erreur.
pub async fn retry_torrent(state: &Arc<AppState>, raw_hash: &str) -> Result<(), String> {
    retry(state, raw_hash, false).await
}

/// Relance automatique d'un torrent indisponible (compte dans le plafond d'auto-retry).
pub async fn auto_retry_torrent(state: &Arc<AppState>, raw_hash: &str) -> Result<(), String> {
    retry(state, raw_hash, true).await
}

async fn retry(state: &Arc<AppState>, raw_hash: &str, auto: bool) -> Result<(), String> {
    let hash = raw_hash.trim().to_lowercase();
    let not_found = || "Torrent introuvable".to_string();
    let handle = state.torrents.handle(&hash).await.ok_or_else(not_found)?;
    // Réservation atomique : l'état Error et l'absence d'autre relance sont
    // vérifiés sous le verrou du registre (bouton et auto-retry concurrents).
    let t = state
        .torrents
        .update_deferred(&handle, |t| t.begin_retry(auto).map(|()| t.clone()))
        .await
        .ok_or_else(not_found)??;
    let result = run_retry(state, &handle, &t).await;
    // Un nouvel envoi peut changer le hash : la libération suit l'instance (uid).
    let current_hash = result.as_deref().unwrap_or(&hash).to_string();
    if let Some(h) = state.torrents.handle(&current_hash).await
        && h.uid() == handle.uid()
    {
        state.torrents.update_deferred(&h, Torrent::end_retry).await;
    }
    result.map(|_| ())
}

/// Relance par escalade : téléchargement local, puis listage des fichiers,
/// puis relance du magnet chez AllDebrid, puis nouvel envoi du magnet.
/// Renvoie le hash courant du torrent.
async fn run_retry(
    state: &Arc<AppState>,
    handle: &TorrentHandle,
    t: &Torrent,
) -> Result<String, String> {
    // Liens AllDebrid morts : relancer le téléchargement local réutiliserait
    // les mêmes liens ; on remonte vers le magnet quand il est connu.
    let debrid_links_dead =
        t.failed_on_debrid_links() && (t.alldebrid_id.is_some() || t.magnet.is_some());

    // Erreur côté téléchargement local : on relance simplement la file.
    if t.ad_ready && t.files_fetched && !debrid_links_dead {
        state.torrents.update(handle, Torrent::retry_download).await;
        state.log(
            "INFO",
            format!("Nouvelle tentative de téléchargement : {}", t.name),
        );
        return Ok(t.hash.clone());
    }

    if t.ad_ready && !t.files_fetched {
        state
            .torrents
            .update(handle, Torrent::retry_file_listing)
            .await;
        return Ok(t.hash.clone());
    }

    let token = state
        .config
        .read(|c| c.alldebrid_token.trim().to_string())
        .await;
    if token.is_empty() {
        return Err("Clé API AllDebrid non configurée".to_string());
    }
    let ad = state.alldebrid(token);
    if debrid_links_dead {
        state.log(
            "WARN",
            format!(
                "Liens AllDebrid refusés pour « {} » : relance du magnet",
                t.name
            ),
        );
    }

    if let Some(id) = t.alldebrid_id {
        let restart_result = ad.magnet_restart(id).await;
        let restart_ok = match &restart_result {
            Ok(()) => true,
            // Déjà prêt ou en cours : on laisse le poller retrouver l'état.
            Err(e) if e.code == "MAGNET_PROCESSING" => true,
            // Magnet expiré/supprimé côté AllDebrid : on tentera un nouvel upload.
            Err(e) if e.code == "MAGNET_INVALID_ID" => false,
            Err(e) => return Err(format!("AllDebrid : {e}")),
        };
        if restart_ok {
            state
                .torrents
                .update(handle, Torrent::restart_on_debrid)
                .await;
            state.log(
                "INFO",
                format!("Relance du magnet sur AllDebrid : {}", t.name),
            );
            return Ok(t.hash.clone());
        }
        state.log(
            "WARN",
            format!(
                "Magnet expiré ou supprimé chez AllDebrid, nouvel envoi : {}",
                t.name
            ),
        );
    }

    // Pas d'ID AllDebrid valide : nouvel envoi du magnet (reconstruit depuis
    // l'info-hash pour un torrent ajouté par fichier .torrent).
    let Some(magnet) = t
        .magnet
        .clone()
        .or_else(|| magnet_from_hash(&t.hash, &t.name))
    else {
        return Err("Impossible de relancer : lien magnet absent".to_string());
    };
    reupload(state, handle, &ad, &magnet).await
}

/// Nouvel envoi du magnet en mettant à jour l'entrée existante : la date
/// d'ajout, le compteur de relances et la disponibilité sont conservés. En cas
/// d'échec (même transitoire, ex. trop de magnets actifs), le torrent reste en
/// erreur avec sa disponibilité : un torrent indisponible reste éligible à
/// l'auto-retry.
async fn reupload(
    state: &Arc<AppState>,
    handle: &TorrentHandle,
    ad: &crate::alldebrid::AllDebrid,
    magnet: &str,
) -> Result<String, String> {
    match ad.upload_magnet(magnet).await {
        Ok(uploaded) => {
            let applied = state
                .torrents
                .update(handle, |t| {
                    t.restart_on_debrid();
                    apply_upload_success(t, &uploaded);
                    (t.hash.clone(), t.name.clone())
                })
                .await;
            let Some((hash, name)) = applied else {
                // Supprimé pendant l'envoi : on retire le magnet orphelin.
                let _ = ad.magnet_delete(uploaded.id).await;
                return Err("Torrent introuvable".to_string());
            };
            state.log(
                "INFO",
                format!("Torrent renvoyé à AllDebrid : {name} (id {})", uploaded.id),
            );
            Ok(hash)
        }
        Err(e) => {
            let msg = upload_error_message(&e);
            state
                .torrents
                .update(handle, |t| t.error = Some(msg.clone()))
                .await;
            state.log("ERROR", format!("Nouvel envoi impossible : {msg}"));
            Err(msg)
        }
    }
}

#[cfg(test)]
mod ops_more_tests {
    use super::*;
    use crate::model::Torrent;
    use crate::test_support::{MockAd, TestApp};
    use std::time::Duration;
    use tokio_util::sync::CancellationToken;

    fn opts() -> AddOptions {
        AddOptions::default()
    }

    fn file(rel: &str, size: u64, selected: bool) -> TorrentFile {
        TorrentFile {
            name: rel.to_string(),
            rel_path: rel.to_string(),
            size,
            link: format!("https://alldebrid.com/f/{rel}"),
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

    async fn insert_torrent(app: &TestApp, t: Torrent) {
        app.state.torrents.insert(t).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn add_magnet_ready_fields_duplicate_and_options() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let custom_dir = app
            .dir
            .child("downloads/custom")
            .to_string_lossy()
            .to_string();
        let magnet = format!(
            "magnet:?xt=urn:btih:{}&dn=ready-add&tr=udp%3A%2F%2Ftracker.example%3A80",
            "1".repeat(40)
        );
        let o = AddOptions {
            category: "tv".into(),
            tags: " sonarr , auto,sonarr ".into(),
            save_path: custom_dir.clone(),
            paused: None,
        };
        let hash = add_magnet(&app.state, &magnet, o.clone()).await.unwrap();
        assert_eq!(hash, "1".repeat(40));
        let t = app.state.torrents.get(&hash).await.unwrap();
        assert_eq!(t.name, "ready-add");
        assert_eq!(t.magnet.as_deref(), Some(magnet.as_str()));
        assert_eq!(t.tracker, "udp://tracker.example:80");
        assert_eq!(t.category, "tv");
        assert_eq!(t.tags, "sonarr, auto");
        assert_eq!(t.save_path, custom_dir);
        assert!(t.alldebrid_id.is_some());
        assert!(t.ad_ready);
        assert_eq!(t.ad_status_code, 4);
        assert_eq!(t.availability, Availability::Available);
        assert_eq!(t.state, TorrentState::Fetching);
        assert!(!t.paused);
        assert!(t.error.is_none());
        assert_eq!(t.total_size, 200000);

        // Doublon : même hash, aucun nouvel upload.
        let again = add_magnet(&app.state, &magnet, o).await.unwrap();
        assert_eq!(again, hash);
        assert_eq!(mock.with_inner(|s| s.upload_count), 1);
        assert_eq!(app.state.torrents.list().await.len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn add_magnet_paused_slow_torrent() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let magnet = format!("magnet:?xt=urn:btih:{}&dn=slow-paused", "2".repeat(40));
        let o = AddOptions {
            paused: Some(true),
            ..Default::default()
        };
        let hash = add_magnet(&app.state, &magnet, o).await.unwrap();
        let t = app.state.torrents.get(&hash).await.unwrap();
        assert!(t.paused);
        assert!(!t.ad_ready);
        assert_eq!(t.state, TorrentState::Paused);
        assert_eq!(t.availability, Availability::DebridDownloading);
        assert_eq!(t.ad_status_code, 0);
        assert_eq!(t.name, "slow-paused");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn add_magnet_errors_missing_token_invalid_and_api() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let magnet = format!("magnet:?xt=urn:btih:{}&dn=err-add", "3".repeat(40));

        // Jeton manquant : l'entrée est créée en erreur pour l'interface.
        crate::test_support::clear_ad_token(&app.state).await;
        let err = add_magnet(&app.state, &magnet, opts()).await.unwrap_err();
        assert!(err.contains("Clé API AllDebrid non configurée"));
        let t = app.state.torrents.get(&"3".repeat(40)).await.unwrap();
        assert_eq!(t.state, TorrentState::Error);
        assert_eq!(t.availability, Availability::Error);
        assert!(t.error.unwrap().contains("Clé API"));
        assert_eq!(mock.with_inner(|s| s.upload_count), 0);

        // Jeton restauré, erreur API AllDebrid.
        crate::test_support::patch_config(
            &app.state,
            crate::config::ConfigPatch {
                alldebrid_token: Some(crate::config::TokenUpdate::Set("test-token".into())),
                ..Default::default()
            },
        )
        .await;
        mock.with_inner(|s| {
            s.upload_error = Some(("MAGNET_MUST_BE_PREMIUM".into(), "premium".into()));
        });
        let err = add_magnet(&app.state, &magnet, opts()).await.unwrap_err();
        assert!(err.contains("compte premium requis"));
        let t = app.state.torrents.get(&"3".repeat(40)).await.unwrap();
        assert_eq!(t.state, TorrentState::Error);
        assert_eq!(t.availability, Availability::Error);
        // Raison interne : pas de code AllDebrid (5 serait « erreur d'upload » AllDebrid).
        assert_eq!(t.ad_status_code, AD_CODE_NONE);

        // Nouvelle tentative après suppression de l'erreur : l'entrée en erreur est remplacée.
        mock.with_inner(|s| s.upload_error = None);
        let hash = add_magnet(&app.state, &magnet, opts()).await.unwrap();
        let t = app.state.torrents.get(&hash).await.unwrap();
        assert_ne!(t.state, TorrentState::Error);
        assert!(t.error.is_none());
        assert!(t.ad_ready);

        let err = add_magnet(&app.state, "pas-un-magnet", opts())
            .await
            .unwrap_err();
        assert_eq!(err, "Lien magnet invalide");
        assert_eq!(app.state.torrents.list().await.len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn add_torrent_file_success_duplicate_and_errors() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let o = AddOptions {
            category: "movies".into(),
            paused: Some(false),
            ..Default::default()
        };

        let hash = add_torrent_file(&app.state, "fake.torrent", b"abc".to_vec(), o.clone())
            .await
            .unwrap();
        assert_eq!(hash.len(), 40);
        let t = app.state.torrents.get(&hash).await.unwrap();
        assert_eq!(t.name, "file-torrent");
        assert!(t.magnet.is_none());
        assert!(t.ad_ready);
        assert_eq!(t.category, "movies");
        assert_eq!(t.availability, Availability::Available);
        assert_eq!(t.state, TorrentState::Fetching);

        // Doublon (hash non calculable localement) : renvoie le hash existant
        // sans créer une seconde entrée, et retire le magnet AllDebrid en trop.
        let first_id = t.alldebrid_id.unwrap();
        let again = add_torrent_file(&app.state, "fake.torrent", b"abc".to_vec(), o.clone())
            .await
            .unwrap();
        assert_eq!(again, hash);
        assert_eq!(app.state.torrents.list().await.len(), 1);
        let deleted = mock.with_inner(|s| s.deleted_ids.clone());
        assert_eq!(deleted.len(), 1);
        assert_ne!(deleted[0], first_id);
        assert_eq!(
            app.state.torrents.get(&hash).await.unwrap().alldebrid_id,
            Some(first_id)
        );

        mock.with_inner(|s| {
            s.file_upload_error = Some(("MAGNET_INVALID_FILE".into(), "bad torrent".into()));
        });
        let err = add_torrent_file(&app.state, "bad.torrent", vec![1, 2], o.clone())
            .await
            .unwrap_err();
        assert!(err.contains("bad torrent"));

        crate::test_support::clear_ad_token(&app.state).await;
        let err = add_torrent_file(&app.state, "x.torrent", vec![1], o)
            .await
            .unwrap_err();
        assert!(err.contains("Clé API AllDebrid non configurée"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn add_any_supports_hash_http_and_errors() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;

        let hash = add_any(&app.state, &"a".repeat(40), opts()).await.unwrap();
        assert_eq!(hash, "a".repeat(40));
        let t = app.state.torrents.get(&hash).await.unwrap();
        assert!(t.name.starts_with("Torrent aaaaaaaa"));
        assert!(t.magnet.unwrap().contains("urn:btih:aaaa"));

        let url = format!("{}/fake.torrent", mock.base);
        let hash = add_any(&app.state, &url, opts()).await.unwrap();
        let t = app.state.torrents.get(&hash).await.unwrap();
        assert_eq!(t.name, "file-torrent");

        let err = add_any(
            &app.state,
            &format!("{}/missing.torrent", mock.base),
            opts(),
        )
        .await
        .unwrap_err();
        assert!(err.contains("HTTP 404"));

        let err = add_any(&app.state, "   ", opts()).await.unwrap_err();
        assert_eq!(err, "Lien vide");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn delete_torrents_removes_files_only_inside_save_path() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let save = app.dir.child("downloads");
        let show_dir = save.join("Show");
        tokio::fs::create_dir_all(show_dir.join("sub"))
            .await
            .unwrap();
        let ep1 = show_dir.join("ep1.mkv");
        let ep2 = show_dir.join("sub/ep2.mkv");
        let part = show_dir.join("ep1.mkv.part");
        tokio::fs::write(&ep1, b"1").await.unwrap();
        tokio::fs::write(&ep2, b"2").await.unwrap();
        tokio::fs::write(&part, b"part").await.unwrap();
        mock.with_inner(|s| {
            s.insert_magnet(42, &"4".repeat(40), "show", 4, vec![]);
        });

        let mut t = Torrent::default();
        t.uid = "u1".into();
        t.hash = "4".repeat(40);
        t.name = "show".into();
        t.alldebrid_id = Some(42);
        t.save_path = save.to_string_lossy().to_string();
        t.base_dir = show_dir.to_string_lossy().to_string();
        t.content_path = show_dir.to_string_lossy().to_string();
        t.files = vec![file("ep1.mkv", 1, true), file("sub/ep2.mkv", 1, true)];
        t.state = TorrentState::Completed;
        insert_torrent(&app, t).await;

        delete_torrents(&app.state, &["4".repeat(40)], true).await;
        assert!(app.state.torrents.get(&"4".repeat(40)).await.is_none());
        assert!(!ep1.exists());
        assert!(!ep2.exists());
        assert!(!part.exists());
        assert!(!show_dir.exists());

        // La suppression du magnet AllDebrid est faite en tâche de fond.
        let mut deleted = false;
        for _ in 0..40 {
            if mock.with_inner(|s| s.deleted_ids.contains(&42)) {
                deleted = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(deleted);

        // deleteFiles=false conserve les fichiers.
        let keep = save.join("keep.mkv");
        tokio::fs::create_dir_all(&save).await.unwrap();
        tokio::fs::write(&keep, b"k").await.unwrap();
        let mut t = Torrent::default();
        t.uid = "u2".into();
        t.hash = "5".repeat(40);
        t.name = "keep".into();
        t.save_path = save.to_string_lossy().to_string();
        t.base_dir = save.to_string_lossy().to_string();
        t.content_path = keep.to_string_lossy().to_string();
        t.files = vec![file("keep.mkv", 1, true)];
        insert_torrent(&app, t).await;
        delete_torrents(&app.state, &["5".repeat(40)], false).await;
        assert!(keep.exists());

        // "all" supprime tout.
        for h in ["6".repeat(40), "7".repeat(40)] {
            let mut t = Torrent::default();
            t.uid = h.clone();
            t.hash = h.clone();
            t.name = "x".into();
            t.state = TorrentState::Completed;
            insert_torrent(&app, t).await;
        }
        delete_torrents(&app.state, &["all".to_string()], false).await;
        assert!(app.state.torrents.list().await.is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn delete_files_keeps_a_folder_shared_with_another_torrent() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let save = app.dir.child("downloads");
        let shared = save.join("Pack");
        tokio::fs::create_dir_all(shared.join("A")).await.unwrap();
        let a_file = shared.join("A/a.mkv");
        let b_file = shared.join("b.mkv");
        let foreign = shared.join("notes.txt");
        tokio::fs::write(&a_file, b"a").await.unwrap();
        tokio::fs::write(&b_file, b"b").await.unwrap();
        tokio::fs::write(&foreign, b"n").await.unwrap();
        // Fichier partiel propre au torrent A, et staging d'extraction orphelin.
        let a_part = crate::downloader::part_path(&shared.join("A/a2.mkv"), "uida");
        tokio::fs::write(&a_part, b"p").await.unwrap();
        let staging = shared.join(format!("{}x", crate::extract::staging_prefix("uida")));
        tokio::fs::create_dir_all(&staging).await.unwrap();

        let make = |uid: &str, hash: String, files: Vec<TorrentFile>| {
            let mut t = Torrent::default();
            t.uid = uid.into();
            t.hash = hash;
            t.name = "Pack".into();
            t.save_path = save.to_string_lossy().to_string();
            t.base_dir = shared.to_string_lossy().to_string();
            t.content_path = shared.to_string_lossy().to_string();
            t.files = files;
            t.state = TorrentState::Completed;
            t
        };
        insert_torrent(
            &app,
            make(
                "uida",
                "a".repeat(40),
                vec![file("A/a.mkv", 1, true), file("A/a2.mkv", 1, true)],
            ),
        )
        .await;
        insert_torrent(
            &app,
            make("uidb", "b".repeat(40), vec![file("b.mkv", 1, true)]),
        )
        .await;

        // Le dossier de contenu est partagé : seuls les fichiers de A partent.
        delete_torrents(&app.state, &["a".repeat(40)], true).await;
        assert!(!a_file.exists());
        assert!(!a_part.exists());
        assert!(!staging.exists());
        assert!(!shared.join("A").exists());
        assert!(b_file.exists());
        assert!(foreign.exists());

        // Un fichier étranger empêche la suppression du dossier.
        delete_torrents(&app.state, &["b".repeat(40)], true).await;
        assert!(!b_file.exists());
        assert!(foreign.exists());
        tokio::fs::remove_file(&foreign).await.unwrap();

        // Dossier devenu vide : supprimé, mais jamais le dossier de destination.
        tokio::fs::write(&b_file, b"b").await.unwrap();
        insert_torrent(
            &app,
            make("uidc", "c".repeat(40), vec![file("b.mkv", 1, true)]),
        )
        .await;
        delete_torrents(&app.state, &["c".repeat(40)], true).await;
        assert!(!shared.exists());
        assert!(save.exists());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn add_refuses_save_paths_outside_allowed_roots() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let outside = app.dir.child("outside").to_string_lossy().to_string();
        let o = AddOptions {
            save_path: outside.clone(),
            ..Default::default()
        };
        let err = add_direct(
            &app.state,
            "http://127.0.0.1:9/file.bin",
            "file.bin",
            10,
            "direct",
            o.clone(),
            false,
            Vec::new(),
        )
        .await
        .unwrap_err();
        assert!(err.contains("refusé"), "{err}");
        let magnet = format!("magnet:?xt=urn:btih:{}", "9".repeat(40));
        let err = add_magnet(&app.state, &magnet, o).await.unwrap_err();
        assert!(err.contains("refusé"), "{err}");
        assert!(app.state.torrents.list().await.is_empty());
        assert_eq!(mock.with_inner(|s| s.upload_count), 0);

        // Sous-dossier du dossier par défaut : accepté.
        let inside = app.dir.child("downloads/sub").to_string_lossy().to_string();
        let hash = add_direct(
            &app.state,
            "http://127.0.0.1:9/file.bin",
            "file.bin",
            10,
            "direct",
            AddOptions {
                save_path: inside.clone(),
                ..Default::default()
            },
            false,
            Vec::new(),
        )
        .await
        .unwrap();
        assert_eq!(
            app.state.torrents.get(&hash).await.unwrap().save_path,
            inside
        );
    }

    #[tokio::test]
    async fn delete_torrent_files_rejects_traversal() {
        let dir = crate::test_support::TempDir::new();
        let save = dir.child("save");
        tokio::fs::create_dir_all(&save).await.unwrap();
        let outside = dir.child("outside.txt");
        tokio::fs::write(&outside, b"secret").await.unwrap();

        let mut t = Torrent::default();
        t.uid = "u".into();
        t.hash = "8".repeat(40);
        t.save_path = save.to_string_lossy().to_string();
        t.base_dir = save.to_string_lossy().to_string();
        t.content_path = outside.to_string_lossy().to_string();
        t.files = vec![file("../outside.txt", 6, true)];
        delete_torrent_files(&t).await;
        assert!(outside.exists());

        // save_path vide : aucune suppression.
        t.save_path.clear();
        delete_torrent_files(&t).await;
        assert!(outside.exists());
    }

    #[tokio::test]
    async fn pause_and_resume_update_states_and_cancel_downloads() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        // Téléchargement factice qui attend son annulation.
        let token = CancellationToken::new();
        let observed = token.clone();
        app.state
            .downloads
            .reserve(&"d".repeat(40), 1)
            .unwrap()
            .start(|cancel| async move {
                cancel.cancelled().await;
                observed.cancel();
            });

        let mut downloading = Torrent::default();
        downloading.uid = "1".into();
        downloading.hash = "d".repeat(40);
        downloading.state = TorrentState::Downloading;
        downloading.dlspeed = 500;
        downloading.ad_ready = true;
        downloading.files_fetched = true;
        insert_torrent(&app, downloading).await;

        let mut waiting = Torrent::default();
        waiting.uid = "2".into();
        waiting.hash = "w".repeat(40);
        waiting.state = TorrentState::Fetching;
        waiting.alldebrid_id = Some(1);
        insert_torrent(&app, waiting).await;

        let mut completed = Torrent::default();
        completed.uid = "3".into();
        completed.hash = "c".repeat(40);
        completed.state = TorrentState::Completed;
        insert_torrent(&app, completed).await;

        let mut errored = Torrent::default();
        errored.uid = "4".into();
        errored.hash = "e".repeat(40);
        errored.state = TorrentState::Error;
        insert_torrent(&app, errored).await;

        pause_torrents(
            &app.state,
            &[
                "D".repeat(40),
                "w".repeat(40),
                "c".repeat(40),
                "e".repeat(40),
                "missing".into(),
            ],
        )
        .await;
        // La pause annule la tâche, qui libère ensuite son créneau.
        for _ in 0..200 {
            if token.is_cancelled() && !app.state.downloads.is_running(&"d".repeat(40)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(token.is_cancelled());
        assert!(!app.state.downloads.is_running(&"d".repeat(40)));
        let d = app.state.torrents.get(&"d".repeat(40)).await.unwrap();
        assert_eq!(d.state, TorrentState::Paused);
        assert!(d.paused);
        assert_eq!(d.dlspeed, 0);
        let w = app.state.torrents.get(&"w".repeat(40)).await.unwrap();
        assert_eq!(w.state, TorrentState::Paused);
        let c = app.state.torrents.get(&"c".repeat(40)).await.unwrap();
        assert_eq!(c.state, TorrentState::Completed);
        assert!(!c.paused);
        let e = app.state.torrents.get(&"e".repeat(40)).await.unwrap();
        assert_eq!(e.state, TorrentState::Error);
        assert!(e.paused);

        resume_torrents(
            &app.state,
            &["d".repeat(40), "w".repeat(40), "missing".into()],
        )
        .await;
        let d = app.state.torrents.get(&"d".repeat(40)).await.unwrap();
        assert_eq!(d.state, TorrentState::Queued);
        assert!(!d.paused);
        let w = app.state.torrents.get(&"w".repeat(40)).await.unwrap();
        assert_eq!(w.state, TorrentState::Fetching);
        assert!(!w.paused);

        // pause/resume "all"
        pause_torrents(&app.state, &["all".to_string()]).await;
        let w = app.state.torrents.get(&"w".repeat(40)).await.unwrap();
        assert!(w.paused);
        resume_torrents(&app.state, &["all".to_string()]).await;
        let w = app.state.torrents.get(&"w".repeat(40)).await.unwrap();
        assert!(!w.paused);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn retry_torrent_local_download_error_and_ready_without_files() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;

        let mut t = Torrent::default();
        t.uid = "11111111-1111-1111-1111-111111111111".into();
        t.hash = "a".repeat(40);
        t.name = "local-error".into();
        t.ad_ready = true;
        t.files_fetched = true;
        t.state = TorrentState::Error;
        t.availability = Availability::Available;
        t.error = Some("boom".into());
        t.files = vec![
            TorrentFile {
                name: "done.mkv".into(),
                rel_path: "done.mkv".into(),
                size: 100,
                selected: true,
                downloaded: 100,
                status: FileStatus::Done,
                link: "l1".into(),
                link_via: "alldebrid".into(),
                error: None,
            },
            TorrentFile {
                name: "todo.mkv".into(),
                rel_path: "todo.mkv".into(),
                size: 100,
                selected: true,
                downloaded: 10,
                status: FileStatus::Error,
                link: "l2".into(),
                link_via: "alldebrid".into(),
                error: Some("bad".into()),
            },
            file("skipped.txt", 10, false),
        ];
        insert_torrent(&app, t).await;

        retry_torrent(&app.state, &"a".repeat(40)).await.unwrap();
        let t = app.state.torrents.get(&"a".repeat(40)).await.unwrap();
        assert_eq!(t.state, TorrentState::Queued);
        assert!(t.error.is_none());
        assert_eq!(t.availability, Availability::Available);
        assert_eq!(t.files[0].status, FileStatus::Done);
        assert_eq!(t.files[1].status, FileStatus::Pending);
        assert!(t.files[1].error.is_none());
        assert_eq!(t.files[2].status, FileStatus::Skipped);

        // En pause, la relance reste en pause.
        app.state
            .torrents
            .edit(&"a".repeat(40), |t| {
                t.state = TorrentState::Error;
                t.paused = true;
                t.ad_ready = true;
                t.files_fetched = false;
            })
            .await;
        retry_torrent(&app.state, &"a".repeat(40)).await.unwrap();
        let t = app.state.torrents.get(&"a".repeat(40)).await.unwrap();
        assert_eq!(t.state, TorrentState::Paused);
        assert!(t.error.is_none());

        app.state
            .torrents
            .edit(&"a".repeat(40), |t| {
                t.paused = false;
                t.state = TorrentState::Error;
                t.ad_ready = true;
                t.files_fetched = false;
            })
            .await;
        retry_torrent(&app.state, &"a".repeat(40)).await.unwrap();
        let t = app.state.torrents.get(&"a".repeat(40)).await.unwrap();
        assert_eq!(t.state, TorrentState::Fetching);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn retry_torrent_ad_restart_processing_error_and_reupload() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        mock.with_inner(|s| {
            s.insert_magnet(500, &"b".repeat(40), "expired-one", 15, vec![]);
        });

        let mut t = Torrent::default();
        t.uid = "u1".into();
        t.hash = "b".repeat(40);
        t.name = "expired-one".into();
        t.magnet = Some(format!(
            "magnet:?xt=urn:btih:{}&dn=expired-one",
            "b".repeat(40)
        ));
        t.alldebrid_id = Some(500);
        t.state = TorrentState::Error;
        t.availability = Availability::Unavailable;
        t.error = Some("no peer".into());
        insert_torrent(&app, t).await;

        retry_torrent(&app.state, &"b".repeat(40)).await.unwrap();
        let t = app.state.torrents.get(&"b".repeat(40)).await.unwrap();
        assert_eq!(t.state, TorrentState::Fetching);
        assert_eq!(t.availability, Availability::DebridDownloading);
        assert!(t.error.is_none());
        assert_eq!(t.retry_count, 1);
        assert_eq!(t.ad_status_code, 0);
        assert!(mock.with_inner(|s| s.restarted_ids.contains(&500)));

        // MAGNET_PROCESSING est considéré comme un succès (le poller retrouvera l'état).
        mock.with_inner(|s| {
            s.restart_error = Some(("MAGNET_PROCESSING".into(), "processing".into()));
        });
        app.state
            .torrents
            .edit(&"b".repeat(40), |t| {
                t.state = TorrentState::Error;
            })
            .await;
        retry_torrent(&app.state, &"b".repeat(40)).await.unwrap();
        let t = app.state.torrents.get(&"b".repeat(40)).await.unwrap();
        assert_eq!(t.state, TorrentState::Fetching);
        assert_eq!(t.retry_count, 2);

        // Autre erreur : propagée sans modification.
        mock.with_inner(|s| {
            s.restart_error = Some(("MAGNET_BOOM".into(), "boom".into()));
        });
        app.state
            .torrents
            .edit(&"b".repeat(40), |t| {
                t.state = TorrentState::Error;
            })
            .await;
        let err = retry_torrent(&app.state, &"b".repeat(40))
            .await
            .unwrap_err();
        assert!(err.contains("AllDebrid : boom"));
        assert_eq!(
            app.state.torrents.get(&"b".repeat(40)).await.unwrap().state,
            TorrentState::Error
        );

        // Magnet expiré (MAGNET_INVALID_ID) : ré-upload du magnet.
        mock.with_inner(|s| {
            s.restart_error = Some(("MAGNET_INVALID_ID".into(), "invalid".into()));
        });
        let old_id = app
            .state
            .torrents
            .get(&"b".repeat(40))
            .await
            .unwrap()
            .alldebrid_id;
        retry_torrent(&app.state, &"b".repeat(40)).await.unwrap();
        let t = app.state.torrents.get(&"b".repeat(40)).await.unwrap();
        assert!(t.ad_ready);
        assert_eq!(t.availability, Availability::Available);
        assert_ne!(t.alldebrid_id, old_id);
        assert!(t.error.is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn retry_torrent_without_ad_id_and_missing_cases() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;

        assert!(retry_torrent(&app.state, "unknown").await.is_err());

        // Ni magnet ni info-hash exploitable : relance impossible.
        let mut t = Torrent::default();
        t.uid = "u0".into();
        t.hash = "not-an-infohash".into();
        t.name = "no-ad".into();
        t.state = TorrentState::Error;
        insert_torrent(&app, t).await;
        let err = retry_torrent(&app.state, "not-an-infohash")
            .await
            .unwrap_err();
        assert!(err.contains("lien magnet absent"));
        // La relance est libérée même en cas d'échec.
        assert!(
            !app.state
                .torrents
                .get("not-an-infohash")
                .await
                .unwrap()
                .retrying
        );

        // Sans ID mais avec magnet : nouvel envoi sur l'entrée existante.
        let mut t = Torrent::default();
        t.uid = "u".into();
        t.hash = "c".repeat(40);
        t.name = "no-ad".into();
        t.state = TorrentState::Error;
        t.magnet = Some(format!(
            "magnet:?xt=urn:btih:{}&dn=reupload",
            "c".repeat(40)
        ));
        insert_torrent(&app, t).await;
        retry_torrent(&app.state, &"c".repeat(40)).await.unwrap();
        let t = app.state.torrents.get(&"c".repeat(40)).await.unwrap();
        assert!(t.alldebrid_id.is_some());
        assert!(t.ad_ready);
        assert_eq!(t.name, "reupload");
        assert_eq!(t.uid, "u");
        assert!(!t.retrying);

        // Jeton manquant.
        crate::test_support::clear_ad_token(&app.state).await;
        app.state
            .torrents
            .edit(&"c".repeat(40), |t| {
                t.state = TorrentState::Error;
                t.ad_ready = false;
                t.files_fetched = false;
            })
            .await;
        let err = retry_torrent(&app.state, &"c".repeat(40))
            .await
            .unwrap_err();
        assert!(err.contains("Clé API AllDebrid non configurée"));
    }

    fn errored_unavailable(hash: &str, name: &str) -> Torrent {
        let mut t = Torrent::default();
        t.uid = format!("uid-{name}");
        t.hash = hash.to_string();
        t.name = name.to_string();
        t.magnet = Some(format!("magnet:?xt=urn:btih:{hash}&dn={name}"));
        t.alldebrid_id = Some(424_242);
        t.state = TorrentState::Error;
        t.availability = Availability::Unavailable;
        t.error = Some("Torrent introuvable".into());
        t.added_on = 1234;
        t.retry_count = 3;
        t
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reupload_updates_existing_entry_and_keeps_unavailable_on_failure() {
        // Audit M1 : un échec transitoire du nouvel envoi donnait availability=Error
        // (plus d'auto-retry) et remettait retry_count / added_on à zéro.
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let hash = "1".repeat(40);
        insert_torrent(&app, errored_unavailable(&hash, "expired")).await;
        mock.with_inner(|s| {
            s.upload_error = Some(("MAGNET_TOO_MANY_ACTIVE".into(), "Too many".into()));
        });

        let err = retry_torrent(&app.state, &hash).await.unwrap_err();
        assert!(err.contains("trop de magnets actifs"));
        let t = app.state.torrents.get(&hash).await.unwrap();
        assert_eq!(t.state, TorrentState::Error);
        assert_eq!(t.availability, Availability::Unavailable);
        assert_eq!((t.retry_count, t.added_on), (3, 1234));
        assert_eq!(t.uid, "uid-expired");
        assert!(!t.retrying);

        // Succès : même entrée, compteur incrémenté, date d'ajout conservée.
        mock.with_inner(|s| s.upload_error = None);
        retry_torrent(&app.state, &hash).await.unwrap();
        let t = app.state.torrents.get(&hash).await.unwrap();
        assert_eq!(t.uid, "uid-expired");
        assert_eq!((t.retry_count, t.added_on), (4, 1234));
        assert_ne!(t.alldebrid_id, Some(424_242));
        assert!(t.ad_ready);
        assert!(!t.files_fetched);
        assert_ne!(t.state, TorrentState::Error);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn torrent_file_entry_is_reuploaded_from_its_infohash() {
        // Audit M2 : un torrent ajouté par .torrent (sans magnet) n'était pas relançable.
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let hash = "2".repeat(40);
        let mut t = errored_unavailable(&hash, "from-file");
        t.magnet = None;
        insert_torrent(&app, t).await;

        retry_torrent(&app.state, &hash).await.unwrap();
        let t = app.state.torrents.get(&hash).await.unwrap();
        assert!(t.ad_ready);
        assert_eq!(t.name, "from-file");
        assert_eq!(mock.with_inner(|s| s.upload_count), 1);
        assert_eq!(
            magnet_from_hash(&hash, "a b").as_deref(),
            Some(format!("magnet:?xt=urn:btih:{hash}&dn=a+b").as_str())
        );
        assert!(magnet_from_hash("zz", "x").is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn retry_refuses_non_error_and_concurrent_retries() {
        // Audit M5 : relance d'un torrent terminé / en cours, relances concurrentes.
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let hash = "3".repeat(40);
        let mut t = Torrent::default();
        t.uid = "u3".into();
        t.hash = hash.clone();
        t.state = TorrentState::Completed;
        t.ad_ready = true;
        t.files_fetched = true;
        t.files = vec![file("a.mkv", 10, true)];
        t.files[0].status = FileStatus::Done;
        insert_torrent(&app, t).await;

        let err = retry_torrent(&app.state, &hash).await.unwrap_err();
        assert!(err.contains("en erreur"));
        let t = app.state.torrents.get(&hash).await.unwrap();
        assert_eq!(t.state, TorrentState::Completed);
        assert_eq!(t.files[0].status, FileStatus::Done);

        for state in [TorrentState::Downloading, TorrentState::Fetching] {
            app.state.torrents.edit(&hash, |t| t.state = state).await;
            assert!(retry_torrent(&app.state, &hash).await.is_err());
            assert_eq!(app.state.torrents.get(&hash).await.unwrap().state, state);
        }

        // Relance déjà en cours (ex. bouton pendant un auto-retry).
        app.state
            .torrents
            .edit(&hash, |t| {
                t.state = TorrentState::Error;
                t.retrying = true;
            })
            .await;
        let err = retry_torrent(&app.state, &hash).await.unwrap_err();
        assert!(err.contains("déjà en cours"));
        assert_eq!(
            app.state.torrents.get(&hash).await.unwrap().state,
            TorrentState::Error
        );

        // Deux relances simultanées : une seule relance le magnet.
        let hash2 = "4".repeat(40);
        mock.with_inner(|s| {
            s.insert_magnet(900, &hash2, "concurrent", 15, vec![]);
        });
        let mut t = errored_unavailable(&hash2, "concurrent");
        t.alldebrid_id = Some(900);
        insert_torrent(&app, t).await;
        let (a, b) = tokio::join!(
            retry_torrent(&app.state, &hash2),
            auto_retry_torrent(&app.state, &hash2)
        );
        assert_eq!(a.is_ok() as u8 + b.is_ok() as u8, 1);
        assert_eq!(mock.with_inner(|s| s.restarted_ids.clone()), vec![900]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dead_debrid_links_escalate_to_magnet_restart() {
        // Audit H2 : une erreur de liens AllDebrid morts relançait le
        // téléchargement local avec les mêmes liens.
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let hash = "5".repeat(40);
        mock.with_inner(|s| {
            s.insert_magnet(901, &hash, "dead-links", 4, vec![]);
        });
        let mut t = Torrent::default();
        t.uid = "u5".into();
        t.hash = hash.clone();
        t.name = "dead-links".into();
        t.alldebrid_id = Some(901);
        t.ad_ready = true;
        t.files_fetched = true;
        t.files = vec![file("a.mkv", 10, true)];
        t.state = TorrentState::Error;
        t.availability = Availability::Available;
        t.error = Some("Déverrouillage impossible pour a.mkv : lien mort (LINK_DOWN)".into());
        insert_torrent(&app, t).await;

        retry_torrent(&app.state, &hash).await.unwrap();
        assert_eq!(mock.with_inner(|s| s.restarted_ids.clone()), vec![901]);
        let t = app.state.torrents.get(&hash).await.unwrap();
        assert_eq!(t.state, TorrentState::Fetching);
        assert!(!t.ad_ready);
        assert!(!t.files_fetched);
    }

    /// Fichier .torrent minimal valide (bencode) dont l'info-hash est calculable.
    fn bencoded_torrent(name: &str) -> Vec<u8> {
        format!(
            "d8:announce14:http://tracker4:infod6:lengthi10e4:name{}:{}12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaaee",
            name.len(),
            name
        )
        .into_bytes()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn add_magnet_too_many_active_pauses_then_resumes_automatically() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        mock.with_inner(|s| {
            s.upload_error = Some(("MAGNET_TOO_MANY_ACTIVE".into(), "too many".into()));
        });
        let magnet = format!("magnet:?xt=urn:btih:{}&dn=queued-ad", "e".repeat(40));
        let hash = add_magnet(&app.state, &magnet, opts()).await.unwrap();
        let t = app.state.torrents.get(&hash).await.unwrap();
        assert!(t.ad_upload_pending);
        assert!(t.paused);
        assert_eq!(t.state, TorrentState::Paused);
        assert!(t.alldebrid_id.is_none());
        assert!(t.error.is_none());

        mock.with_inner(|s| s.upload_error = None);
        app.state
            .torrents
            .edit(&hash, |t| t.next_retry_at = None)
            .await;
        resume_pending_ad_uploads(&app.state).await;
        let t = app.state.torrents.get(&hash).await.unwrap();
        assert!(!t.ad_upload_pending);
        assert!(!t.paused);
        assert_eq!(t.state, TorrentState::Fetching);
        assert!(t.ad_ready);
        assert!(t.alldebrid_id.is_some());
        assert!(t.error.is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn add_torrent_file_too_many_active_pauses_then_resumes_automatically() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        mock.with_inner(|s| {
            s.file_upload_error = Some(("MAGNET_TOO_MANY_ACTIVE".into(), "too many".into()));
        });
        let bytes = bencoded_torrent("queued-file");
        let hash = torrent_info::info_hash(&bytes).unwrap();
        let got = add_torrent_file(&app.state, "queued-file.torrent", bytes, opts())
            .await
            .unwrap();
        assert_eq!(got, hash);
        let t = app.state.torrents.get(&hash).await.unwrap();
        assert!(t.ad_upload_pending);
        assert!(t.paused);
        assert_eq!(t.state, TorrentState::Paused);
        assert!(t.alldebrid_id.is_none());
        assert!(t.error.is_none());

        mock.with_inner(|s| s.file_upload_error = None);
        app.state
            .torrents
            .edit(&hash, |t| t.next_retry_at = None)
            .await;
        resume_pending_ad_uploads(&app.state).await;
        let t = app.state.torrents.get(&hash).await.unwrap();
        assert!(!t.ad_upload_pending);
        assert!(!t.paused);
        assert!(t.alldebrid_id.is_some());
        assert!(t.ad_ready);
        assert!(t.error.is_none());
    }

    #[test]
    fn sha1_and_info_hash_match_reference_values() {
        let hex = |d: [u8; 20]| d.iter().map(|x| format!("{x:02x}")).collect::<String>();
        assert_eq!(
            hex(torrent_info::sha1(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            hex(torrent_info::sha1(b"")),
            "da39a3ee5e6b4b0d3255bfef95601890afd80709"
        );
        let long = vec![b'a'; 1000];
        assert_eq!(
            hex(torrent_info::sha1(&long)),
            "291e9a6c66994949b57ba5e650361e98fc36b1ba"
        );
        let bytes = bencoded_torrent("movie");
        let start = bytes.windows(5).position(|w| w == b"infod").unwrap() + 4;
        let expected = hex(torrent_info::sha1(&bytes[start..bytes.len() - 1]));
        assert_eq!(torrent_info::info_hash(&bytes), Some(expected));
        assert_eq!(torrent_info::info_hash(b"abc"), None);
        assert_eq!(torrent_info::info_hash(b"d4:infoi1ee"), None);
        assert_eq!(torrent_info::info_hash(b"d4:info"), None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn add_torrent_file_detects_duplicates_before_upload() {
        // Audit M7 : l'upload précédait la détection du doublon (magnet orphelin).
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let bytes = bencoded_torrent("dup");
        let hash = torrent_info::info_hash(&bytes).unwrap();
        let mut t = Torrent::default();
        t.uid = "u-dup".into();
        t.hash = hash.clone();
        t.state = TorrentState::Downloading;
        insert_torrent(&app, t).await;

        let got = add_torrent_file(&app.state, "dup.torrent", bytes.clone(), opts())
            .await
            .unwrap();
        assert_eq!(got, hash);
        assert_eq!(mock.with_inner(|s| s.file_upload_count), 0);
        assert_eq!(app.state.torrents.get(&hash).await.unwrap().uid, "u-dup");

        // Doublon en erreur : remplacé, avec annulation d'un éventuel téléchargement.
        // Le mock renvoie toujours le même hash pour un .torrent : on aligne.
        let mock_hash = "abcd".repeat(10);
        let mut errored = Torrent::default();
        errored.uid = "u-err".into();
        errored.hash = mock_hash.clone();
        errored.state = TorrentState::Error;
        insert_torrent(&app, errored).await;
        app.state
            .downloads
            .reserve(&mock_hash, 1)
            .unwrap()
            .start(|cancel| async move {
                cancel.cancelled().await;
            });
        add_torrent_file(&app.state, "other.torrent", b"abc".to_vec(), opts())
            .await
            .unwrap();
        let t = app.state.torrents.get(&mock_hash).await.unwrap();
        assert_ne!(t.uid, "u-err");
        assert_ne!(t.state, TorrentState::Error);
        for _ in 0..200 {
            if !app.state.downloads.is_running(&mock_hash) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(!app.state.downloads.is_running(&mock_hash));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn add_torrent_file_without_token_creates_error_entry() {
        // Audit (bas) : aligné sur le magnet, une entrée en erreur est créée.
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        crate::test_support::clear_ad_token(&app.state).await;
        let bytes = bencoded_torrent("notoken");
        let hash = torrent_info::info_hash(&bytes).unwrap();
        let err = add_torrent_file(&app.state, "notoken.torrent", bytes, opts())
            .await
            .unwrap_err();
        assert!(err.contains("Clé API AllDebrid non configurée"));
        let t = app.state.torrents.get(&hash).await.unwrap();
        assert_eq!(t.state, TorrentState::Error);
        assert_eq!(t.availability, Availability::Error);
        assert_eq!(t.name, "notoken");
        assert_eq!(mock.with_inner(|s| s.file_upload_count), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pause_is_applied_before_interrupting_the_download() {
        // Audit M4 : interrompre avant de mettre en pause laissait le planificateur
        // redémarrer le torrent entre les deux. La tâche observe l'état au moment
        // de son annulation : il doit déjà être en pause.
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let hash = "6".repeat(40);
        let mut t = Torrent::default();
        t.uid = "u6".into();
        t.hash = hash.clone();
        t.state = TorrentState::Downloading;
        t.ad_ready = true;
        t.files_fetched = true;
        insert_torrent(&app, t).await;
        let seen = Arc::new(std::sync::Mutex::new(None));
        let (state2, hash2, seen2) = (app.state.clone(), hash.clone(), seen.clone());
        app.state
            .downloads
            .reserve(&hash, 1)
            .unwrap()
            .start(|cancel| async move {
                cancel.cancelled().await;
                let t = state2.torrents.get(&hash2).await.unwrap();
                *seen2.lock().unwrap() = Some((t.state, t.paused));
            });
        pause_torrents(&app.state, std::slice::from_ref(&hash)).await;
        for _ in 0..200 {
            if seen.lock().unwrap().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(*seen.lock().unwrap(), Some((TorrentState::Paused, true)));
    }
}

#[cfg(test)]
mod ssrf_tests {
    use super::*;
    use crate::test_support::{MockAd, TestApp};
    use std::sync::atomic::Ordering;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn add_any_fetches_url_torrents_and_rejects_private_targets() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;

        // Redirection relative acceptée (cible locale autorisée uniquement en test).
        let hash = add_any(
            &app.state,
            &format!("{}/redirect.torrent", mock.base),
            opts_for_test(),
        )
        .await
        .unwrap();
        assert!(app.state.torrents.get(&hash).await.is_some());

        // En production (allow_private=false), une cible loopback/privée est refusée.
        app.state
            .allow_private_url_fetch
            .store(false, Ordering::Relaxed);
        let uploads_before = mock.with_inner(|s| s.file_upload_count);
        let err = add_any(
            &app.state,
            &format!("{}/fake.torrent", mock.base),
            opts_for_test(),
        )
        .await
        .unwrap_err();
        assert!(err.contains("privée ou locale"), "erreur inattendue: {err}");
        assert_eq!(mock.with_inner(|s| s.file_upload_count), uploads_before);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn add_torrent_file_sanitizes_filename() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        add_torrent_file(
            &app.state,
            "../../evil.torrent",
            b"data".to_vec(),
            opts_for_test(),
        )
        .await
        .unwrap();
        let body = mock.with_inner(|s| s.file_upload_bodies.last().cloned().unwrap_or_default());
        let body_text = String::from_utf8_lossy(&body);
        assert!(body_text.contains("evil.torrent"));
        assert!(!body_text.contains("../"));
    }

    fn opts_for_test() -> AddOptions {
        AddOptions::default()
    }
}
