use crate::alldebrid::AdFileNode;
use crate::config::{normalize_extensions, normalize_tags, sanitize_component};
use crate::model::{Availability, FileStatus, Torrent, TorrentFile, TorrentState, now};
use crate::state::AppState;
use futures_util::StreamExt;
use std::collections::HashSet;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use uuid::Uuid;

const MAX_TORRENT_BYTES: usize = 16 * 1024 * 1024;
const MAX_TORRENT_REDIRECTS: usize = 3;

/// Vrai si l'adresse IP est publique (hors loopback, réseaux privés, lien-local,
/// CGNAT, multicast, documentation, etc.) — protection SSRF.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            let private = o[0] == 10
                || (o[0] == 172 && (16..=31).contains(&o[1]))
                || (o[0] == 192 && o[1] == 168);
            let cgnat = o[0] == 100 && (o[1] & 0xc0) == 64;
            let this_network = o[0] == 0;
            let loopback = o[0] == 127;
            let link_local = o[0] == 169 && o[1] == 254;
            let multicast = (224..=239).contains(&o[0]);
            let reserved = o[0] >= 240;
            let doc = (o[0] == 192 && o[1] == 0 && o[2] == 2)
                || (o[0] == 198 && o[1] == 51 && o[2] == 100)
                || (o[0] == 203 && o[1] == 0 && o[2] == 113);
            let bench = o[0] == 198 && (o[1] == 18 || o[1] == 19);
            let ietf = o[0] == 192 && o[1] == 0 && o[2] == 0;
            let broadcast = o == [255, 255, 255, 255];
            !(private
                || cgnat
                || this_network
                || loopback
                || link_local
                || multicast
                || reserved
                || doc
                || bench
                || ietf
                || broadcast)
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_ip(IpAddr::V4(v4));
            }
            let seg = v6.segments();
            let nat64 = seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2..6].iter().all(|s| *s == 0);
            if nat64 {
                let v4 = std::net::Ipv4Addr::new(
                    (seg[6] >> 8) as u8,
                    seg[6] as u8,
                    (seg[7] >> 8) as u8,
                    seg[7] as u8,
                );
                return is_public_ip(IpAddr::V4(v4));
            }
            let unspecified = seg.iter().all(|s| *s == 0);
            let loopback = v6 == Ipv6Addr::LOCALHOST;
            let multicast = (seg[0] & 0xff00) == 0xff00;
            let link_local = (seg[0] & 0xffc0) == 0xfe80;
            let unique_local = (seg[0] & 0xfe00) == 0xfc00;
            let doc = seg[0] == 0x2001 && seg[1] == 0x0db8;
            // IPv4-compatible (::a.b.c.d) : forme obsolète, refusée par prudence.
            let ipv4_compatible = seg[..6].iter().all(|s| *s == 0);
            !(unspecified
                || loopback
                || multicast
                || link_local
                || unique_local
                || doc
                || ipv4_compatible)
        }
    }
}

pub(crate) async fn resolve_public_target(
    url: &url::Url,
    allow_private: bool,
) -> Result<(String, Vec<SocketAddr>), String> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err("Seules les URLs http(s) sont autorisées".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URL contenant des identifiants refusée".to_string());
    }
    let host = url
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "URL sans hôte".to_string())?
        .to_string();
    let port = url
        .port_or_known_default()
        .ok_or_else(|| "Port invalide dans l'URL".to_string())?;
    let addrs: Vec<SocketAddr> = if let Ok(ip) = host.parse::<IpAddr>() {
        vec![SocketAddr::new(ip, port)]
    } else {
        tokio::net::lookup_host((host.as_str(), port))
            .await
            .map_err(|e| format!("Résolution DNS impossible pour {host} : {e}"))?
            .collect()
    };
    if addrs.is_empty() {
        return Err(format!("Aucune adresse trouvée pour {host}"));
    }
    if !allow_private && addrs.iter().any(|a| !is_public_ip(a.ip())) {
        return Err(format!(
            "Adresse réseau privée ou locale interdite pour {host}"
        ));
    }
    Ok((host, addrs))
}

/// Télécharge un `.torrent` depuis une URL en bloquant les cibles privées/locales
/// (SSRF), les redirections excessives et les réponses trop volumineuses.
async fn fetch_torrent_url(
    state: &Arc<AppState>,
    input: &str,
) -> Result<(String, Vec<u8>), String> {
    let mut current = url::Url::parse(input).map_err(|e| format!("URL invalide : {e}"))?;
    let allow_private = state.allow_private_url_fetch.load(Ordering::Relaxed);
    for attempt in 0..=MAX_TORRENT_REDIRECTS {
        let (host, addrs) = resolve_public_target(&current, allow_private).await?;
        let mut builder = reqwest::Client::builder()
            .user_agent(format!(
                "alldebrid-downloader/{}",
                env!("CARGO_PKG_VERSION")
            ))
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(25));
        if host.parse::<IpAddr>().is_err() {
            builder = builder.resolve_to_addrs(&host, &addrs);
        }
        let client = builder
            .build()
            .map_err(|e| format!("Client HTTP impossible : {e}"))?;
        let resp = client
            .get(current.clone())
            .header(
                reqwest::header::ACCEPT,
                "application/x-bittorrent, */*;q=0.8",
            )
            .send()
            .await
            .map_err(|e| format!("Téléchargement du .torrent impossible : {e}"))?;
        let status = resp.status();
        if status.is_redirection() {
            if attempt == MAX_TORRENT_REDIRECTS {
                return Err("Trop de redirections".to_string());
            }
            let location = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| "Redirection sans en-tête Location".to_string())?;
            current = current
                .join(location)
                .map_err(|e| format!("Redirection invalide : {e}"))?;
            continue;
        }
        if !status.is_success() {
            return Err(format!(
                "Téléchargement du .torrent impossible (HTTP {})",
                status.as_u16()
            ));
        }
        if let Some(len) = resp.content_length()
            && len > MAX_TORRENT_BYTES as u64
        {
            return Err("Fichier .torrent trop volumineux".to_string());
        }
        let mut data = Vec::new();
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| format!("Lecture du .torrent impossible : {e}"))?;
            if data.len() + chunk.len() > MAX_TORRENT_BYTES {
                return Err("Fichier .torrent trop volumineux".to_string());
            }
            data.extend_from_slice(&chunk);
        }
        let filename = current
            .path_segments()
            .and_then(|mut seg| seg.next_back())
            .map(sanitize_component)
            .filter(|s| !s.is_empty() && s != "_")
            .unwrap_or_else(|| "download.torrent".to_string());
        return Ok((filename, data));
    }
    Err("Trop de redirections".to_string())
}

#[derive(Clone, Default)]
pub struct AddOptions {
    pub category: String,
    pub tags: String,
    pub save_path: String,
    pub paused: Option<bool>,
}

#[derive(Clone, Debug, Default)]
pub struct ParsedMagnet {
    pub hash: String,
    pub name: Option<String>,
    pub tracker: String,
}

fn base32_to_hex(s: &str) -> Option<String> {
    const ALPHABET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    let mut out: Vec<u8> = Vec::new();
    for c in s.chars() {
        let idx = ALPHABET.find(c.to_ascii_uppercase())? as u32;
        buf = (buf << 5) | idx;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    if out.len() == 20 {
        Some(out.iter().map(|b| format!("{b:02x}")).collect())
    } else {
        None
    }
}

pub fn normalize_btih(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.len() == 40 && s.chars().all(|c| c.is_ascii_hexdigit()) {
        return Some(s.to_ascii_lowercase());
    }
    if s.len() == 32 {
        return base32_to_hex(s);
    }
    None
}

pub fn parse_magnet(input: &str) -> Option<ParsedMagnet> {
    let s = input.trim();
    if !s.to_ascii_lowercase().starts_with("magnet:") {
        return None;
    }
    let url = url::Url::parse(s).ok()?;
    let mut hash: Option<String> = None;
    let mut name: Option<String> = None;
    let mut tracker = String::new();
    for (k, v) in url.query_pairs() {
        match k.as_ref() {
            "xt" => {
                let value = v.as_ref();
                let lower = value.to_ascii_lowercase();
                if lower.starts_with("urn:btih:") {
                    hash = normalize_btih(&value[9..]);
                }
            }
            "dn" => {
                if name.is_none() && !v.trim().is_empty() {
                    name = Some(v.trim().to_string());
                }
            }
            "tr" if tracker.is_empty() && !v.trim().is_empty() => {
                tracker = v.trim().to_string();
            }
            _ => {}
        }
    }
    hash.map(|h| ParsedMagnet {
        hash: h,
        name,
        tracker,
    })
}

/// Accepte un lien magnet ou un infohash brut (40 hex / 32 base32).
pub fn normalize_magnet(input: &str) -> Option<(String, ParsedMagnet)> {
    let s = input.trim();
    if s.to_ascii_lowercase().starts_with("magnet:") {
        let parsed = parse_magnet(s)?;
        return Some((s.to_string(), parsed));
    }
    let h = normalize_btih(s)?;
    let magnet = format!("magnet:?xt=urn:btih:{h}");
    let parsed = parse_magnet(&magnet)?;
    Some((magnet, parsed))
}

pub fn flatten_ad_files(nodes: Vec<AdFileNode>, prefix: &str, out: &mut Vec<TorrentFile>) {
    for node in nodes {
        let clean = sanitize_component(&node.name);
        if clean == "_" && node.name.trim().is_empty() {
            continue;
        }
        let rel = if prefix.is_empty() {
            clean
        } else {
            format!("{prefix}/{clean}")
        };
        if let Some(entries) = node.entries {
            if !entries.is_empty() {
                flatten_ad_files(entries, &rel, out);
            }
        } else if let Some(link) = node.link {
            if link.trim().is_empty() {
                continue;
            }
            out.push(TorrentFile {
                name: rel.clone(),
                rel_path: rel,
                size: node.size.unwrap_or(0),
                link,
                link_via: "alldebrid".to_string(),
                selected: true,
                downloaded: 0,
                status: FileStatus::Pending,
                error: None,
            });
        }
    }
}

fn file_is_selected(name: &str, allowed: &[String], exclude_samples: bool) -> bool {
    let file_name = name.rsplit('/').next().unwrap_or(name);
    if exclude_samples {
        let lower = file_name.to_lowercase();
        if lower.contains("sample") {
            return false;
        }
    }
    if allowed.is_empty() {
        return true;
    }
    let ext = file_name
        .rsplit_once('.')
        .map(|(_, e)| e.to_lowercase())
        .unwrap_or_default();
    allowed.iter().any(|a| a == &ext)
}

pub fn apply_file_selection(
    files: &mut [TorrentFile],
    allowed_raw: &[String],
    exclude_samples: bool,
) {
    let allowed = normalize_extensions(allowed_raw);
    let mut any = false;
    for f in files.iter_mut() {
        let selected = file_is_selected(&f.name, &allowed, exclude_samples);
        f.selected = selected;
        f.status = if selected {
            FileStatus::Pending
        } else {
            FileStatus::Skipped
        };
        if selected {
            any = true;
        }
    }
    if !any && !files.is_empty() {
        for f in files.iter_mut() {
            f.selected = true;
            f.status = FileStatus::Pending;
        }
    }
}

/// Détermine le dossier racine (`base_dir`) et le `content_path` façon qBittorrent.
pub fn plan_paths(
    save_path: &str,
    torrent_name: &str,
    hash: &str,
    files: &[TorrentFile],
) -> (String, String) {
    let save = PathBuf::from(save_path);
    if files.is_empty() {
        return (save_path.to_string(), save_path.to_string());
    }
    if files.len() == 1 && !files[0].rel_path.contains('/') {
        let content = save.join(&files[0].rel_path);
        return (save_path.to_string(), content.to_string_lossy().to_string());
    }
    let all_nested = files.iter().all(|f| f.rel_path.contains('/'));
    if all_nested {
        let firsts: HashSet<&str> = files
            .iter()
            .filter_map(|f| f.rel_path.split_once('/').map(|(a, _)| a))
            .collect();
        if firsts.len() == 1 {
            let top = firsts.into_iter().next().unwrap_or("_");
            let content = save.join(top);
            return (save_path.to_string(), content.to_string_lossy().to_string());
        }
    }
    let folder = if torrent_name.trim().is_empty() || torrent_name.eq_ignore_ascii_case("noname") {
        format!("torrent-{}", &hash[..hash.len().min(8)])
    } else {
        sanitize_component(torrent_name)
    };
    let base = save.join(folder);
    (
        base.to_string_lossy().to_string(),
        base.to_string_lossy().to_string(),
    )
}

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
        ad_status_code: -1,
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
    t.state = if t.paused {
        TorrentState::Paused
    } else {
        TorrentState::Fetching
    };
    t.error = None;
    t.last_activity = now();
}

pub async fn add_magnet(
    state: &Arc<AppState>,
    raw_magnet: &str,
    opts: AddOptions,
) -> Result<String, String> {
    let (magnet, parsed) =
        normalize_magnet(raw_magnet).ok_or_else(|| "Lien magnet invalide".to_string())?;
    let cfg = state.config.read().await.clone();

    // Doublon : on renvoie le hash existant sauf si l'ancien est en erreur.
    {
        let mut map = state.torrents.write().await;
        if let Some(existing) = map.get(&parsed.hash) {
            if existing.state != TorrentState::Error {
                return Ok(parsed.hash.clone());
            }
            if let Some(old) = map.remove(&parsed.hash) {
                let mut controls = state.controls.lock().unwrap();
                if let Some(c) = controls.remove(&old.hash) {
                    c.cancel.cancel();
                }
            }
        }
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
        t.state = TorrentState::Error;
        t.availability = Availability::Error;
        t.error = Some("Clé API AllDebrid non configurée".to_string());
        t.ad_status = "Erreur".to_string();
        state.torrents.write().await.insert(t.hash.clone(), t);
        state.log("ERROR", "Ajout impossible : clé API AllDebrid manquante");
        state.save().await;
        return Err("Clé API AllDebrid non configurée".to_string());
    }

    state.torrents.write().await.insert(t.hash.clone(), t);
    state.rid.fetch_add(1, Ordering::Relaxed);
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
            let mut map = state.torrents.write().await;
            let Some(mut t) = map.remove(&parsed.hash) else {
                drop(map);
                let _ = ad.magnet_delete(uploaded.id).await;
                return Ok(uploaded.hash.to_lowercase());
            };
            if t.uid != uid {
                drop(map);
                let _ = ad.magnet_delete(uploaded.id).await;
                return Ok(uploaded.hash.to_lowercase());
            }
            apply_upload_success(&mut t, &uploaded);
            let hash = t.hash.clone();
            let name = t.name.clone();
            let id = uploaded.id;
            map.insert(hash.clone(), t);
            drop(map);
            state.rid.fetch_add(1, Ordering::Relaxed);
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
            state.notify_worker();
            state.save().await;
            Ok(hash)
        }
        Err(e) => {
            let msg = match e.code.as_str() {
                "MAGNET_TOO_MANY_ACTIVE" => {
                    "AllDebrid : trop de magnets actifs (30 maximum)".to_string()
                }
                "MAGNET_MUST_BE_PREMIUM" => "AllDebrid : compte premium requis".to_string(),
                "MAGNET_NO_SERVER" => "AllDebrid : serveur refusé (VPN ?)".to_string(),
                _ => format!("AllDebrid : {e}"),
            };
            {
                let mut map = state.torrents.write().await;
                if let Some(t) = map.get_mut(&parsed.hash)
                    && t.uid == uid
                {
                    t.state = TorrentState::Error;
                    t.availability = Availability::Error;
                    t.error = Some(msg.clone());
                    t.ad_status = "Erreur".to_string();
                    t.ad_status_code = 5;
                }
            }
            state.log("ERROR", format!("Échec de l'ajout du torrent : {msg}"));
            state.save().await;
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
    let cfg = state.config.read().await.clone();
    let token = cfg.alldebrid_token.trim().to_string();
    if token.is_empty() {
        return Err("Clé API AllDebrid non configurée".to_string());
    }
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
    let ad = state.alldebrid(token);
    let uploaded = ad
        .upload_torrent_file(&safe_filename, bytes)
        .await
        .map_err(|e| format!("AllDebrid : {e}"))?;
    let hash = uploaded.hash.trim().to_lowercase();
    if hash.is_empty() {
        return Err("AllDebrid n'a pas retourné de hash pour ce torrent".to_string());
    }
    {
        let map = state.torrents.read().await;
        if let Some(existing) = map.get(&hash)
            && existing.state != TorrentState::Error
        {
            return Ok(hash);
        }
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
    state.torrents.write().await.insert(hash.clone(), t);
    state.rid.fetch_add(1, Ordering::Relaxed);
    state.log(
        "INFO",
        format!(
            "Torrent ajouté depuis un fichier .torrent : {} (id {})",
            uploaded.name, uploaded.id
        ),
    );
    state.notify_worker();
    state.save().await;
    Ok(hash)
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
        let (filename, bytes) = fetch_torrent_url(state, s).await?;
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
    let allow_private = state.allow_private_url_fetch.load(Ordering::Relaxed);
    resolve_public_target(&parsed, allow_private).await?;
    let link_via = match via {
        "direct" | "alldebrid" => via,
        _ => return Err("Mode de lien invalide".to_string()),
    };
    if link_via == "alldebrid" && state.config.read().await.alldebrid_token.trim().is_empty() {
        return Err("Clé API AllDebrid non configurée".to_string());
    }
    let hash = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )[..40]
        .to_string();
    let cfg = state.config.read().await.clone();
    let category = opts.category.trim().to_string();
    let save_path = cfg.resolve_save_path(&category, &opts.save_path);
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
    state.torrents.write().await.insert(hash.clone(), torrent);
    state.rid.fetch_add(1, Ordering::Relaxed);
    let host = parsed.host_str().unwrap_or("hôte inconnu");
    state.log("INFO", format!("Lien direct ajouté vers {host}"));
    state.notify_worker();
    state.save().await;
    Ok(hash)
}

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
    for f in &t.files {
        if f.rel_path.is_empty() {
            continue;
        }
        let Some(joined) = crate::config::safe_join(&base, &f.rel_path) else {
            continue;
        };
        let p = crate::config::clean_path(&joined);
        // Sécurité : ne supprimer que sous le dossier de destination du torrent.
        if p == save || !p.starts_with(&save) {
            continue;
        }
        let _ = tokio::fs::remove_file(&p).await;
        let part = PathBuf::from(format!("{}.part", p.to_string_lossy()));
        let _ = tokio::fs::remove_file(part).await;
    }
    let content = crate::config::clean_path(&PathBuf::from(&t.content_path));
    if content != save && content.starts_with(&save) {
        if content.is_dir() {
            let _ = tokio::fs::remove_dir_all(&content).await;
        } else if content.is_file() {
            let _ = tokio::fs::remove_file(&content).await;
        }
    }
}

pub async fn delete_torrents(state: &Arc<AppState>, hashes: &[String], delete_files: bool) {
    let mut removed: Vec<Torrent> = Vec::new();
    {
        let mut map = state.torrents.write().await;
        for h in hashes {
            let h = h.trim().to_lowercase();
            if h == "all" {
                removed.extend(map.drain().map(|(_, t)| t));
                break;
            }
            if let Some(t) = map.remove(&h) {
                removed.push(t);
            }
        }
    }
    let token = state.config.read().await.alldebrid_token.clone();
    for t in removed {
        {
            let mut controls = state.controls.lock().unwrap();
            if let Some(c) = controls.remove(&t.hash) {
                c.cancel.cancel();
            }
        }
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
    state.rid.fetch_add(1, Ordering::Relaxed);
    state.notify_worker();
    state.save().await;
}

pub async fn pause_torrents(state: &Arc<AppState>, hashes: &[String]) {
    let list: Vec<String> = if hashes.iter().any(|h| h.trim().eq_ignore_ascii_case("all")) {
        state.torrents.read().await.keys().cloned().collect()
    } else {
        hashes
            .iter()
            .map(|h| h.trim().to_lowercase())
            .filter(|h| !h.is_empty())
            .collect()
    };
    let mut changed = false;
    for hash in list {
        {
            let controls = state.controls.lock().unwrap();
            if let Some(c) = controls.get(&hash) {
                c.cancel.cancel();
            }
        }
        let mut map = state.torrents.write().await;
        if let Some(t) = map.get_mut(&hash) {
            if t.state == TorrentState::Completed {
                continue;
            }
            t.paused = true;
            t.dlspeed = 0;
            if t.state != TorrentState::Error {
                t.state = TorrentState::Paused;
            }
            changed = true;
        }
    }
    if changed {
        state.rid.fetch_add(1, Ordering::Relaxed);
        state.log("INFO", "Torrent(s) mis en pause");
        state.notify_worker();
        state.save().await;
    }
}

pub async fn resume_torrents(state: &Arc<AppState>, hashes: &[String]) {
    let list: Vec<String> = if hashes.iter().any(|h| h.trim().eq_ignore_ascii_case("all")) {
        state.torrents.read().await.keys().cloned().collect()
    } else {
        hashes
            .iter()
            .map(|h| h.trim().to_lowercase())
            .filter(|h| !h.is_empty())
            .collect()
    };
    let mut changed = false;
    for hash in list {
        let mut map = state.torrents.write().await;
        if let Some(t) = map.get_mut(&hash) {
            if !t.paused {
                continue;
            }
            t.paused = false;
            if t.state == TorrentState::Paused {
                t.state = if t.ad_ready && t.files_fetched {
                    TorrentState::Queued
                } else {
                    TorrentState::Fetching
                };
            }
            changed = true;
        }
    }
    if changed {
        state.rid.fetch_add(1, Ordering::Relaxed);
        state.log("INFO", "Torrent(s) repris");
        state.notify_worker();
        state.save().await;
    }
}

pub async fn retry_torrent(state: &Arc<AppState>, raw_hash: &str) -> Result<(), String> {
    let hash = raw_hash.trim().to_lowercase();
    let t = state
        .snapshot(&hash)
        .await
        .ok_or_else(|| "Torrent introuvable".to_string())?;

    // Erreur côté téléchargement local : on relance simplement la file.
    if t.ad_ready && t.files_fetched {
        let mut map = state.torrents.write().await;
        if let Some(t) = map.get_mut(&hash) {
            for f in t.files.iter_mut() {
                if !f.selected {
                    continue;
                }
                if f.size > 0 && f.downloaded >= f.size {
                    f.status = FileStatus::Done;
                } else {
                    f.status = FileStatus::Pending;
                    f.error = None;
                }
            }
            t.error = None;
            t.dlspeed = 0;
            t.availability = Availability::Available;
            t.state = if t.paused {
                TorrentState::Paused
            } else {
                TorrentState::Queued
            };
        }
        drop(map);
        state.log(
            "INFO",
            format!("Nouvelle tentative de téléchargement : {}", t.name),
        );
        state.notify_worker();
        state.save().await;
        return Ok(());
    }

    if t.ad_ready && !t.files_fetched {
        let mut map = state.torrents.write().await;
        if let Some(t) = map.get_mut(&hash) {
            t.error = None;
            t.state = if t.paused {
                TorrentState::Paused
            } else {
                TorrentState::Fetching
            };
        }
        drop(map);
        state.notify_worker();
        state.save().await;
        return Ok(());
    }

    let token = state.config.read().await.alldebrid_token.trim().to_string();
    if token.is_empty() {
        return Err("Clé API AllDebrid non configurée".to_string());
    }

    if let Some(id) = t.alldebrid_id {
        let ad = state.alldebrid(token);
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
            let mut map = state.torrents.write().await;
            if let Some(t) = map.get_mut(&hash) {
                t.ad_ready = false;
                t.ad_status = "Queued".to_string();
                t.ad_status_code = 0;
                t.ad_downloaded = 0;
                t.ad_speed = 0;
                t.availability = Availability::DebridDownloading;
                t.error = None;
                t.retry_count = t.retry_count.saturating_add(1);
                t.next_retry_at = None;
                t.missing_ticks = 0;
                t.state = if t.paused {
                    TorrentState::Paused
                } else {
                    TorrentState::Fetching
                };
            }
            drop(map);
            state.log(
                "INFO",
                format!("Relance du magnet sur AllDebrid : {}", t.name),
            );
            state.notify_worker();
            state.save().await;
            return Ok(());
        }
        state.log(
            "WARN",
            format!(
                "Magnet expiré ou supprimé chez AllDebrid, nouvel envoi : {}",
                t.name
            ),
        );
    }

    // Pas d'ID AllDebrid valide : on retire l'entrée et on ré-ajoute le magnet.
    let Some(magnet) = t.magnet.clone() else {
        return Err("Impossible de relancer : lien magnet absent".to_string());
    };
    let opts = AddOptions {
        category: t.category.clone(),
        tags: t.tags.clone(),
        save_path: t.save_path.clone(),
        paused: Some(t.paused),
    };
    state.torrents.write().await.remove(&hash);
    add_magnet(state, &magnet, opts).await.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_and_base32_magnets() {
        let hex = "842783E3005495D5D1637F5364B59343C7844707";
        let (magnet, parsed) = normalize_magnet(hex).unwrap();
        assert_eq!(parsed.hash, hex.to_lowercase());
        assert!(magnet.starts_with("magnet:?xt=urn:btih:"));

        // Même hash encodé en base32 (32 caractères)
        let b32 = "QQTYHYYAKSK5LULDP5JWJNMTIPDYIRYH";
        let parsed_b32 = parse_magnet(&format!(
            "magnet:?xt=urn:btih:{b32}&dn=Test&tr=udp%3A%2F%2Ftracker.example%3A80"
        ))
        .unwrap();
        assert_eq!(parsed_b32.hash, hex.to_lowercase());
        assert_eq!(parsed_b32.name.as_deref(), Some("Test"));
        assert_eq!(parsed_b32.tracker, "udp://tracker.example:80");
    }

    #[test]
    fn rejects_invalid_magnets() {
        assert!(parse_magnet("http://example.com").is_none());
        assert!(normalize_magnet("not-a-hash").is_none());
        assert!(parse_magnet("magnet:?xt=urn:btih:zzzz").is_none());
    }

    #[test]
    fn plans_paths_like_qbittorrent() {
        let file = |rel: &str| TorrentFile {
            name: rel.to_string(),
            rel_path: rel.to_string(),
            selected: true,
            ..Default::default()
        };
        // Fichier unique à la racine
        let (base, content) = plan_paths("/dl", "movie", "abc", &[file("movie.mkv")]);
        assert_eq!(base, "/dl");
        assert_eq!(content, "/dl/movie.mkv");

        // Fichiers dans un dossier commun
        let (base, content) = plan_paths(
            "/dl",
            "series",
            "abc",
            &[file("Season 1/ep1.mkv"), file("Season 1/ep2.mkv")],
        );
        assert_eq!(base, "/dl");
        assert_eq!(content, "/dl/Season 1");

        // Fichiers multiples à la racine -> dossier au nom du torrent
        let (base, content) = plan_paths("/dl", "pack", "abc", &[file("a.mkv"), file("b.mkv")]);
        assert_eq!(base, "/dl/pack");
        assert_eq!(content, "/dl/pack");
    }

    #[test]
    fn file_selection_filters_and_falls_back() {
        let mut files = vec![
            TorrentFile {
                name: "ep.mkv".into(),
                rel_path: "ep.mkv".into(),
                selected: false,
                ..Default::default()
            },
            TorrentFile {
                name: "sample.mkv".into(),
                rel_path: "sample.mkv".into(),
                selected: false,
                ..Default::default()
            },
            TorrentFile {
                name: "notes.txt".into(),
                rel_path: "notes.txt".into(),
                selected: false,
                ..Default::default()
            },
        ];
        apply_file_selection(&mut files, &["mkv".to_string()], true);
        assert!(files[0].selected);
        assert!(!files[1].selected);
        assert!(!files[2].selected);
        assert_eq!(files[2].status, FileStatus::Skipped);

        // Aucun fichier ne correspond -> tout est sélectionné
        let mut files = vec![TorrentFile {
            name: "archive.rar".into(),
            rel_path: "archive.rar".into(),
            selected: false,
            ..Default::default()
        }];
        apply_file_selection(&mut files, &["mkv".to_string()], false);
        assert!(files[0].selected);
    }
}

#[cfg(test)]
mod ops_more_tests {
    use super::*;
    use crate::alldebrid::AdFileNode;
    use crate::model::Torrent;
    use crate::state::DownloadControl;
    use crate::test_support::{MockAd, TestApp};
    use std::time::Duration;
    use tokio_util::sync::CancellationToken;
    use uuid::Uuid;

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
        app.state.torrents.write().await.insert(t.hash.clone(), t);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn add_magnet_ready_fields_duplicate_and_options() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let custom_dir = app.dir.child("custom").to_string_lossy().to_string();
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
        let t = app.state.snapshot(&hash).await.unwrap();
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
        assert_eq!(app.state.torrents.read().await.len(), 1);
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
        let t = app.state.snapshot(&hash).await.unwrap();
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
        app.state.config.write().await.alldebrid_token.clear();
        let err = add_magnet(&app.state, &magnet, opts()).await.unwrap_err();
        assert!(err.contains("Clé API AllDebrid non configurée"));
        let t = app.state.snapshot(&"3".repeat(40)).await.unwrap();
        assert_eq!(t.state, TorrentState::Error);
        assert_eq!(t.availability, Availability::Error);
        assert!(t.error.unwrap().contains("Clé API"));
        assert_eq!(mock.with_inner(|s| s.upload_count), 0);

        // Jeton restauré, erreur API AllDebrid.
        app.state.config.write().await.alldebrid_token = "test-token".into();
        mock.with_inner(|s| {
            s.upload_error = Some(("MAGNET_TOO_MANY_ACTIVE".into(), "Too many".into()));
        });
        let err = add_magnet(&app.state, &magnet, opts()).await.unwrap_err();
        assert!(err.contains("trop de magnets actifs"));
        let t = app.state.snapshot(&"3".repeat(40)).await.unwrap();
        assert_eq!(t.state, TorrentState::Error);
        assert_eq!(t.availability, Availability::Error);
        assert_eq!(t.ad_status_code, 5);

        // Nouvelle tentative après suppression de l'erreur : l'entrée en erreur est remplacée.
        mock.with_inner(|s| s.upload_error = None);
        let hash = add_magnet(&app.state, &magnet, opts()).await.unwrap();
        let t = app.state.snapshot(&hash).await.unwrap();
        assert_ne!(t.state, TorrentState::Error);
        assert!(t.error.is_none());
        assert!(t.ad_ready);

        let err = add_magnet(&app.state, "pas-un-magnet", opts())
            .await
            .unwrap_err();
        assert_eq!(err, "Lien magnet invalide");
        assert_eq!(app.state.torrents.read().await.len(), 1);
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
        let t = app.state.snapshot(&hash).await.unwrap();
        assert_eq!(t.name, "file-torrent");
        assert!(t.magnet.is_none());
        assert!(t.ad_ready);
        assert_eq!(t.category, "movies");
        assert_eq!(t.availability, Availability::Available);
        assert_eq!(t.state, TorrentState::Fetching);

        // Doublon : renvoie le hash existant sans créer une seconde entrée.
        let again = add_torrent_file(&app.state, "fake.torrent", b"abc".to_vec(), o.clone())
            .await
            .unwrap();
        assert_eq!(again, hash);
        assert_eq!(app.state.torrents.read().await.len(), 1);

        mock.with_inner(|s| {
            s.file_upload_error = Some(("MAGNET_INVALID_FILE".into(), "bad torrent".into()));
        });
        let err = add_torrent_file(&app.state, "bad.torrent", vec![1, 2], o.clone())
            .await
            .unwrap_err();
        assert!(err.contains("bad torrent"));

        app.state.config.write().await.alldebrid_token.clear();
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
        let t = app.state.snapshot(&hash).await.unwrap();
        assert!(t.name.starts_with("Torrent aaaaaaaa"));
        assert!(t.magnet.unwrap().contains("urn:btih:aaaa"));

        let url = format!("{}/fake.torrent", mock.base);
        let hash = add_any(&app.state, &url, opts()).await.unwrap();
        let t = app.state.snapshot(&hash).await.unwrap();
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
        assert!(app.state.snapshot(&"4".repeat(40)).await.is_none());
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
        assert!(app.state.torrents.read().await.is_empty());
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
        let token = CancellationToken::new();
        app.state.controls.lock().unwrap().insert(
            "d".repeat(40),
            DownloadControl {
                id: Uuid::new_v4(),
                cancel: token.clone(),
            },
        );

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
        assert!(token.is_cancelled());
        let d = app.state.snapshot(&"d".repeat(40)).await.unwrap();
        assert_eq!(d.state, TorrentState::Paused);
        assert!(d.paused);
        assert_eq!(d.dlspeed, 0);
        let w = app.state.snapshot(&"w".repeat(40)).await.unwrap();
        assert_eq!(w.state, TorrentState::Paused);
        let c = app.state.snapshot(&"c".repeat(40)).await.unwrap();
        assert_eq!(c.state, TorrentState::Completed);
        assert!(!c.paused);
        let e = app.state.snapshot(&"e".repeat(40)).await.unwrap();
        assert_eq!(e.state, TorrentState::Error);
        assert!(e.paused);

        resume_torrents(
            &app.state,
            &["d".repeat(40), "w".repeat(40), "missing".into()],
        )
        .await;
        let d = app.state.snapshot(&"d".repeat(40)).await.unwrap();
        assert_eq!(d.state, TorrentState::Queued);
        assert!(!d.paused);
        let w = app.state.snapshot(&"w".repeat(40)).await.unwrap();
        assert_eq!(w.state, TorrentState::Fetching);
        assert!(!w.paused);

        // pause/resume "all"
        pause_torrents(&app.state, &["all".to_string()]).await;
        let w = app.state.snapshot(&"w".repeat(40)).await.unwrap();
        assert!(w.paused);
        resume_torrents(&app.state, &["all".to_string()]).await;
        let w = app.state.snapshot(&"w".repeat(40)).await.unwrap();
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
        let t = app.state.snapshot(&"a".repeat(40)).await.unwrap();
        assert_eq!(t.state, TorrentState::Queued);
        assert!(t.error.is_none());
        assert_eq!(t.availability, Availability::Available);
        assert_eq!(t.files[0].status, FileStatus::Done);
        assert_eq!(t.files[1].status, FileStatus::Pending);
        assert!(t.files[1].error.is_none());
        assert_eq!(t.files[2].status, FileStatus::Skipped);

        // En pause, la relance reste en pause.
        {
            let mut map = app.state.torrents.write().await;
            let t = map.get_mut(&"a".repeat(40)).unwrap();
            t.state = TorrentState::Error;
            t.paused = true;
            t.ad_ready = true;
            t.files_fetched = false;
        }
        retry_torrent(&app.state, &"a".repeat(40)).await.unwrap();
        let t = app.state.snapshot(&"a".repeat(40)).await.unwrap();
        assert_eq!(t.state, TorrentState::Paused);
        assert!(t.error.is_none());

        {
            let mut map = app.state.torrents.write().await;
            let t = map.get_mut(&"a".repeat(40)).unwrap();
            t.paused = false;
            t.state = TorrentState::Error;
            t.ad_ready = true;
            t.files_fetched = false;
        }
        retry_torrent(&app.state, &"a".repeat(40)).await.unwrap();
        let t = app.state.snapshot(&"a".repeat(40)).await.unwrap();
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
        let t = app.state.snapshot(&"b".repeat(40)).await.unwrap();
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
        {
            let mut map = app.state.torrents.write().await;
            let t = map.get_mut(&"b".repeat(40)).unwrap();
            t.state = TorrentState::Error;
        }
        retry_torrent(&app.state, &"b".repeat(40)).await.unwrap();
        let t = app.state.snapshot(&"b".repeat(40)).await.unwrap();
        assert_eq!(t.state, TorrentState::Fetching);
        assert_eq!(t.retry_count, 2);

        // Autre erreur : propagée sans modification.
        mock.with_inner(|s| {
            s.restart_error = Some(("MAGNET_BOOM".into(), "boom".into()));
        });
        {
            let mut map = app.state.torrents.write().await;
            let t = map.get_mut(&"b".repeat(40)).unwrap();
            t.state = TorrentState::Error;
        }
        let err = retry_torrent(&app.state, &"b".repeat(40))
            .await
            .unwrap_err();
        assert!(err.contains("AllDebrid : boom"));
        assert_eq!(
            app.state.snapshot(&"b".repeat(40)).await.unwrap().state,
            TorrentState::Error
        );

        // Magnet expiré (MAGNET_INVALID_ID) : ré-upload du magnet.
        mock.with_inner(|s| {
            s.restart_error = Some(("MAGNET_INVALID_ID".into(), "invalid".into()));
        });
        let old_id = app
            .state
            .snapshot(&"b".repeat(40))
            .await
            .unwrap()
            .alldebrid_id;
        retry_torrent(&app.state, &"b".repeat(40)).await.unwrap();
        let t = app.state.snapshot(&"b".repeat(40)).await.unwrap();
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

        let mut t = Torrent::default();
        t.uid = "u".into();
        t.hash = "c".repeat(40);
        t.name = "no-ad".into();
        t.state = TorrentState::Error;
        insert_torrent(&app, t).await;
        let err = retry_torrent(&app.state, &"c".repeat(40))
            .await
            .unwrap_err();
        assert!(err.contains("lien magnet absent"));

        // Sans ID mais avec magnet : ré-ajout complet.
        {
            let mut map = app.state.torrents.write().await;
            let t = map.get_mut(&"c".repeat(40)).unwrap();
            t.magnet = Some(format!(
                "magnet:?xt=urn:btih:{}&dn=reupload",
                "c".repeat(40)
            ));
        }
        retry_torrent(&app.state, &"c".repeat(40)).await.unwrap();
        let t = app.state.snapshot(&"c".repeat(40)).await.unwrap();
        assert!(t.alldebrid_id.is_some());
        assert!(t.ad_ready);
        assert_eq!(t.name, "reupload");

        // Jeton manquant.
        app.state.config.write().await.alldebrid_token.clear();
        {
            let mut map = app.state.torrents.write().await;
            let t = map.get_mut(&"c".repeat(40)).unwrap();
            t.state = TorrentState::Error;
            t.ad_ready = false;
            t.files_fetched = false;
        }
        let err = retry_torrent(&app.state, &"c".repeat(40))
            .await
            .unwrap_err();
        assert!(err.contains("Clé API AllDebrid non configurée"));
    }

    #[test]
    fn flatten_ad_files_handles_nested_folders_and_skips_empty_nodes() {
        let nodes = vec![AdFileNode {
            name: "Season 01".into(),
            size: None,
            link: None,
            entries: Some(vec![
                AdFileNode {
                    name: "ep1.mkv".into(),
                    size: Some(123),
                    link: Some("https://alldebrid.com/f/1".into()),
                    entries: None,
                },
                AdFileNode {
                    name: "Empty".into(),
                    size: None,
                    link: None,
                    entries: Some(vec![]),
                },
                AdFileNode {
                    name: "no-link.txt".into(),
                    size: Some(1),
                    link: None,
                    entries: None,
                },
                AdFileNode {
                    name: "sub/weird".into(),
                    size: None,
                    link: Some("https://alldebrid.com/f/2".into()),
                    entries: None,
                },
            ]),
        }];
        let mut out = Vec::new();
        flatten_ad_files(nodes, "", &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].rel_path, "Season 01/ep1.mkv");
        assert_eq!(out[0].size, 123);
        assert_eq!(out[0].status, FileStatus::Pending);
        assert_eq!(out[1].rel_path, "Season 01/sub_weird");
        assert_eq!(out[1].size, 0);
    }
}

#[cfg(test)]
mod ssrf_tests {
    use super::*;
    use crate::test_support::{MockAd, TestApp};
    use std::net::IpAddr;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn public_ip_classification() {
        assert!(is_public_ip(ip("8.8.8.8")));
        assert!(is_public_ip(ip("1.1.1.1")));
        assert!(is_public_ip(ip("2606:4700:4700::1111")));

        for blocked in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "255.255.255.255",
            "192.0.2.1",
            "198.51.100.1",
            "203.0.113.1",
            "198.18.0.1",
            "240.0.0.1",
            "::1",
            "::",
            "fc00::1",
            "fe80::1",
            "ff02::1",
            "2001:db8::1",
            "::ffff:127.0.0.1",
            "::ffff:192.168.0.1",
            "::127.0.0.1",
            "::8.8.8.8",
            "64:ff9b::c0a8:1",
        ] {
            assert!(!is_public_ip(ip(blocked)), "{blocked} devrait être bloquée");
        }
        assert!(is_public_ip(ip("172.32.0.1")));
        assert!(is_public_ip(ip("172.15.255.255")));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fetch_url_handles_redirects_limits_and_rejects_private_targets() {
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
        assert!(app.state.snapshot(&hash).await.is_some());

        // Boucle de redirections : bornée.
        let err = add_any(
            &app.state,
            &format!("{}/loop.torrent", mock.base),
            opts_for_test(),
        )
        .await
        .unwrap_err();
        assert!(err.contains("Trop de redirections"));

        // Content-Length énorme : refusé avant lecture du corps.
        let err = add_any(
            &app.state,
            &format!("{}/big.torrent", mock.base),
            opts_for_test(),
        )
        .await
        .unwrap_err();
        assert!(err.contains("trop volumineux"));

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

        // Nom d'hôte résolu vers une adresse locale (localhost) : refusé aussi.
        let local_base = mock.base.replace("127.0.0.1", "localhost");
        let err = fetch_torrent_url(&app.state, &format!("{local_base}/fake.torrent"))
            .await
            .unwrap_err();
        assert!(err.contains("privée ou locale"), "erreur inattendue: {err}");

        // Schéma non http(s) et identifiants dans l'URL refusés.
        let err = fetch_torrent_url(&app.state, "ftp://example.com/a.torrent")
            .await
            .unwrap_err();
        assert!(err.contains("http(s)"));
        let err = fetch_torrent_url(&app.state, "http://user:pass@example.com/a.torrent")
            .await
            .unwrap_err();
        assert!(err.contains("identifiants"));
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
