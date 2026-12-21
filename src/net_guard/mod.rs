//! Garde réseau anti-SSRF : classification des adresses IP, résolution d'une
//! cible publique et téléchargement sécurisé d'un `.torrent` distant.

use crate::config::sanitize_component;
use futures_util::StreamExt;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::time::Duration;

const MAX_TORRENT_BYTES: usize = 16 * 1024 * 1024;
const MAX_TORRENT_REDIRECTS: usize = 3;

/// Vrai si l'adresse IP est publique (hors loopback, réseaux privés, lien-local,
/// CGNAT, multicast, documentation, etc.) — protection SSRF.
fn is_public_ip(ip: IpAddr) -> bool {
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
            // Mécanismes de transition qui encapsulent une IPv4 arbitraire
            // (éventuellement privée) : 6to4 (2002::/16) et Teredo (2001::/32).
            let six_to_four = seg[0] == 0x2002;
            let teredo = seg[0] == 0x2001 && seg[1] == 0x0000;
            // Site-local (fec0::/10), obsolète mais encore routé en interne.
            let site_local = (seg[0] & 0xffc0) == 0xfec0;
            // Préfixe « discard-only » (100::/64).
            let discard = seg[0] == 0x0100 && seg[1..4].iter().all(|s| *s == 0);
            !(unspecified
                || loopback
                || multicast
                || link_local
                || unique_local
                || doc
                || ipv4_compatible
                || six_to_four
                || teredo
                || site_local
                || discard)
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
pub(crate) async fn fetch_torrent_url(
    input: &str,
    allow_private: bool,
) -> Result<(String, Vec<u8>), String> {
    let mut current = url::Url::parse(input).map_err(|e| format!("URL invalide : {e}"))?;
    for attempt in 0..=MAX_TORRENT_REDIRECTS {
        let (host, addrs) = resolve_public_target(&current, allow_private).await?;
        let mut builder = reqwest::Client::builder()
            .user_agent(format!(
                "alldebrid-downloader/{}",
                env!("CARGO_PKG_VERSION")
            ))
            .redirect(reqwest::redirect::Policy::none())
            // Ignore HTTP(S)_PROXY : un proxy contournerait la résolution
            // épinglée et donc la protection SSRF.
            .no_proxy()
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

#[cfg(test)]
mod tests;
