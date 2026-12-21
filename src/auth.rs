use crate::config::{constant_time_eq, verify_password_hash};
use crate::sessions::{throttle_key, truncate_username};
use crate::state::AppState;
use axum::Json;
use axum::extract::{ConnectInfo, FromRequestParts, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use serde_json::json;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};
use tokio::sync::Semaphore;
use url::Url;

pub fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    for hv in headers.get_all(header::COOKIE) {
        if let Ok(s) = hv.to_str() {
            for part in s.split(';') {
                let part = part.trim();
                if let Some((k, v)) = part.split_once('=')
                    && k.trim() == name
                {
                    return Some(v.trim().trim_matches('"').to_string());
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// IP du client et proxys de confiance
// ---------------------------------------------------------------------------

/// Liste d'adresses ou de réseaux (CIDR) de proxys inverses de confiance
/// (`AD_TRUSTED_PROXIES`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrustedProxies(Vec<(IpAddr, u8)>);

/// Forme canonique : une IPv4 encapsulée (`::ffff:a.b.c.d`) redevient IPv4.
fn canonical(ip: IpAddr) -> IpAddr {
    ip.to_canonical()
}

impl TrustedProxies {
    /// Analyse une liste séparée par des virgules ou des espaces
    /// (`10.0.0.0/8, 192.168.1.2 ::1`). Les entrées invalides sont renvoyées
    /// à part pour être signalées.
    pub fn parse(raw: &str) -> (Self, Vec<String>) {
        let mut nets = Vec::new();
        let mut invalid = Vec::new();
        for item in raw.split([',', ' ', '\t', '\n']).map(str::trim) {
            if item.is_empty() {
                continue;
            }
            let (addr, prefix) = match item.split_once('/') {
                Some((a, p)) => (a, Some(p)),
                None => (item, None),
            };
            let Ok(ip) = addr.parse::<IpAddr>() else {
                invalid.push(item.to_string());
                continue;
            };
            let ip = canonical(ip);
            let max = if ip.is_ipv4() { 32 } else { 128 };
            let prefix = match prefix {
                None => max,
                Some(p) => match p.parse::<u8>() {
                    Ok(p) if p <= max => p,
                    _ => {
                        invalid.push(item.to_string());
                        continue;
                    }
                },
            };
            nets.push((ip, prefix));
        }
        (Self(nets), invalid)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        let ip = canonical(ip);
        self.0.iter().any(|(net, prefix)| match (net, ip) {
            (IpAddr::V4(n), IpAddr::V4(a)) => {
                let mask = u32::MAX.checked_shl(32 - u32::from(*prefix)).unwrap_or(0);
                u32::from(*n) & mask == u32::from(a) & mask
            }
            (IpAddr::V6(n), IpAddr::V6(a)) => {
                let mask = u128::MAX.checked_shl(128 - u32::from(*prefix)).unwrap_or(0);
                u128::from(*n) & mask == u128::from(a) & mask
            }
            _ => false,
        })
    }
}

/// Proxys de confiance lus une fois depuis `AD_TRUSTED_PROXIES`.
pub fn trusted_proxies() -> &'static TrustedProxies {
    static TRUSTED: OnceLock<TrustedProxies> = OnceLock::new();
    TRUSTED.get_or_init(|| {
        let raw = std::env::var("AD_TRUSTED_PROXIES").unwrap_or_default();
        let (trusted, invalid) = TrustedProxies::parse(&raw);
        if !invalid.is_empty() {
            eprintln!(
                "AD_TRUSTED_PROXIES : entrées ignorées (adresse IP ou CIDR attendu) : {}",
                invalid.join(", ")
            );
        }
        trusted
    })
}

/// Détermine l'IP du client. Si le pair TCP est un proxy de confiance,
/// `X-Forwarded-For` est parcouru de droite à gauche en sautant les proxys de
/// confiance : la première adresse non fiable est celle du client. Sinon (ou
/// si l'en-tête est absent ou invalide), l'IP du pair est utilisée.
pub fn resolve_client_ip(
    peer: Option<IpAddr>,
    headers: &HeaderMap,
    trusted: &TrustedProxies,
) -> String {
    let Some(peer) = peer.map(canonical) else {
        return "unknown".to_string();
    };
    if trusted.is_empty() || !trusted.contains(peer) {
        return peer.to_string();
    }
    let hops: Vec<&str> = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .collect();
    let mut client = peer;
    for hop in hops.iter().rev() {
        // Une valeur illisible interrompt la remontée : on garde le dernier saut sûr.
        let Some(ip) = parse_forwarded_ip(hop) else {
            break;
        };
        client = ip;
        if !trusted.contains(ip) {
            break;
        }
    }
    client.to_string()
}

/// Accepte `1.2.3.4`, `1.2.3.4:5678`, `::1` et `[::1]:5678`.
fn parse_forwarded_ip(hop: &str) -> Option<IpAddr> {
    if let Ok(ip) = hop.parse::<IpAddr>() {
        return Some(canonical(ip));
    }
    if let Ok(sa) = hop.parse::<SocketAddr>() {
        return Some(canonical(sa.ip()));
    }
    None
}

/// IP du client pour une requête (limitation des tentatives et journaux).
pub fn client_ip(extensions: &axum::http::Extensions, headers: &HeaderMap) -> String {
    let peer = extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip());
    resolve_client_ip(peer, headers, trusted_proxies())
}

/// Extracteur de l'IP du client (voir [`resolve_client_ip`]) ; "unknown" sans
/// `ConnectInfo` (tests).
pub struct ClientIp(pub String);

impl<S: Send + Sync> FromRequestParts<S> for ClientIp {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        Ok(ClientIp(client_ip(&parts.extensions, &parts.headers)))
    }
}

// ---------------------------------------------------------------------------
// Cookie de session
// ---------------------------------------------------------------------------

/// Politique de l'attribut `Secure` du cookie de session (`AD_COOKIE_SECURE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CookieSecure {
    /// `Secure` si la requête arrive en HTTPS (`X-Forwarded-Proto: https`).
    Auto,
    Always,
    Never,
}

impl CookieSecure {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Some(Self::Auto),
            "always" | "true" | "1" => Some(Self::Always),
            "never" | "false" | "0" => Some(Self::Never),
            _ => None,
        }
    }
}

pub fn cookie_secure_mode() -> CookieSecure {
    static MODE: OnceLock<CookieSecure> = OnceLock::new();
    *MODE.get_or_init(|| {
        let raw = std::env::var("AD_COOKIE_SECURE").unwrap_or_default();
        CookieSecure::parse(&raw).unwrap_or_else(|| {
            eprintln!("AD_COOKIE_SECURE invalide « {raw} » (auto|always|never) : auto utilisé");
            CookieSecure::Auto
        })
    })
}

/// La requête a été reçue en HTTPS par le proxy inverse (`X-Forwarded-Proto`).
pub fn request_is_https(headers: &HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("https"))
}

fn cookie_is_secure(mode: CookieSecure, headers: &HeaderMap) -> bool {
    match mode {
        CookieSecure::Always => true,
        CookieSecure::Never => false,
        CookieSecure::Auto => request_is_https(headers),
    }
}

/// En-tête `Set-Cookie` de session (connexion) ou d'effacement (`token` vide).
pub fn session_cookie_with(
    mode: CookieSecure,
    headers: &HeaderMap,
    token: &str,
    max_age: i64,
) -> String {
    format!(
        "SID={token}; HttpOnly; Path=/; SameSite=Lax; Max-Age={max_age}{}",
        if cookie_is_secure(mode, headers) {
            "; Secure"
        } else {
            ""
        }
    )
}

pub fn session_cookie(headers: &HeaderMap, token: &str, max_age: i64) -> String {
    session_cookie_with(cookie_secure_mode(), headers, token, max_age)
}

// ---------------------------------------------------------------------------
// Vérification des identifiants
// ---------------------------------------------------------------------------

/// Nombre maximal de vérifications Argon2 simultanées (coûteuses en CPU et en
/// mémoire) : au-delà, les requêtes attendent leur tour.
const MAX_CONCURRENT_PASSWORD_CHECKS: usize = 3;
static PASSWORD_CHECKS: Semaphore = Semaphore::const_new(MAX_CONCURRENT_PASSWORD_CHECKS);

/// Vérifie un mot de passe contre le hash fourni, hors des workers async
/// (`spawn_blocking`) et avec une concurrence bornée.
pub async fn verify_password_off_thread(
    hash: String,
    legacy_plain: String,
    password: String,
) -> bool {
    let Ok(_permit) = PASSWORD_CHECKS.acquire().await else {
        return false;
    };
    tokio::task::spawn_blocking(move || {
        if !hash.is_empty() {
            verify_password_hash(&hash, &password)
        } else if !legacy_plain.is_empty() {
            constant_time_eq(&legacy_plain, &password)
        } else {
            false
        }
    })
    .await
    .unwrap_or(false)
}

/// Vérifie le mot de passe web courant (copie du hash, verrou de configuration
/// relâché avant le calcul Argon2).
pub async fn verify_current_password(state: &AppState, password: &str) -> bool {
    let (hash, legacy) = state
        .config
        .read(|c| (c.web_password_hash.clone(), c.web_password.clone()))
        .await;
    verify_password_off_thread(hash, legacy, password.to_owned()).await
}

/// Vérifie un couple identifiant / mot de passe. Le hash est toujours vérifié,
/// même si l'identifiant est faux, pour ne pas révéler sa validité par le temps
/// de réponse.
pub async fn check_credentials(state: &AppState, username: &str, password: &str) -> bool {
    let user_ok = state
        .config
        .read(|c| constant_time_eq(username, &c.web_username))
        .await;
    let pass_ok = verify_current_password(state, password).await;
    user_ok && pass_ok
}

// ---------------------------------------------------------------------------
// Authentification des requêtes
// ---------------------------------------------------------------------------

/// Résultat de l'authentification d'une requête.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthOutcome {
    /// Cookie de session valide ou Basic valide.
    Authenticated,
    /// Aucun moyen d'authentification valide présenté (ou Basic refusé).
    Anonymous,
    /// Basic présenté alors que la clé ip|utilisateur est verrouillée :
    /// le mot de passe n'a pas été vérifié.
    Throttled(i64),
}

/// Décode un en-tête `Authorization: Basic` en (utilisateur, mot de passe).
fn basic_credentials(headers: &HeaderMap) -> Option<(String, String)> {
    let s = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let rest = s
        .strip_prefix("Basic ")
        .or_else(|| s.strip_prefix("basic "))?
        .trim();
    if rest.is_empty() || rest.len() > 4096 {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(rest)
        .ok()?;
    let text = String::from_utf8(decoded).ok()?;
    let (u, p) = text.split_once(':')?;
    Some((u.to_string(), p.to_string()))
}

/// Authentification Basic soumise à la même limitation que `/auth/login`
/// (clé ip|utilisateur, verrouillage progressif, journaux échantillonnés).
async fn authenticate_basic(state: &AppState, headers: &HeaderMap, ip: &str) -> AuthOutcome {
    let Some((username, password)) = basic_credentials(headers) else {
        return AuthOutcome::Anonymous;
    };
    let key = throttle_key(ip, &username);
    if let Some(retry_after) = state.sessions.login_retry_after(&key) {
        return AuthOutcome::Throttled(retry_after);
    }
    if check_credentials(state, &username, &password).await {
        state.sessions.record_login_success(&key);
        return AuthOutcome::Authenticated;
    }
    state.sessions.record_login_failure(&key);
    if state.sessions.should_log_login_failure(&key) {
        state.log(
            "WARN",
            format!(
                "Échec d'authentification Basic pour « {} » (ip {ip})",
                truncate_username(&username)
            ),
        );
    }
    match state.sessions.login_retry_after(&key) {
        Some(retry_after) => AuthOutcome::Throttled(retry_after),
        None => AuthOutcome::Anonymous,
    }
}

/// Authentifie une requête : cookie de session d'abord, puis Basic (limité).
pub async fn authenticate(state: &AppState, headers: &HeaderMap, ip: &str) -> AuthOutcome {
    if let Some(token) = cookie_value(headers, "SID")
        && state.sessions.is_session_valid(&token).await
    {
        return AuthOutcome::Authenticated;
    }
    authenticate_basic(state, headers, ip).await
}

pub async fn is_authenticated(state: &Arc<AppState>, headers: &HeaderMap, ip: &str) -> bool {
    authenticate(state, headers, ip).await == AuthOutcome::Authenticated
}

fn too_many_attempts(path: &str, retry_after: i64) -> Response {
    let mut resp = if path.starts_with("/api/ui/") {
        (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({"error": "too many attempts"})),
        )
            .into_response()
    } else {
        (StatusCode::TOO_MANY_REQUESTS, "Fails.").into_response()
    };
    if let Ok(v) = HeaderValue::from_str(&retry_after.max(1).to_string()) {
        resp.headers_mut().insert(header::RETRY_AFTER, v);
    }
    resp
}

pub async fn require_auth(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let ip = client_ip(req.extensions(), req.headers());
    let path = req.uri().path().to_string();
    match authenticate(&state, req.headers(), &ip).await {
        AuthOutcome::Authenticated => return next.run(req).await,
        AuthOutcome::Throttled(retry_after) => return too_many_attempts(&path, retry_after),
        AuthOutcome::Anonymous => {}
    }
    if path.starts_with("/api/ui/") {
        (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "unauthorized"})),
        )
            .into_response()
    } else {
        (StatusCode::FORBIDDEN, "Forbidden").into_response()
    }
}

#[cfg(test)]
mod tests;

// ---------------------------------------------------------------------------
// Durcissement HTTP : en-têtes de sécurité et protection CSRF
// ---------------------------------------------------------------------------

fn parse_authority(authority: &str, scheme: &str) -> Option<(String, u16)> {
    let authority = authority.trim();
    if authority.is_empty() {
        return None;
    }
    let default_port = if scheme.eq_ignore_ascii_case("https") {
        443
    } else {
        80
    };
    if let Some(rest) = authority.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = rest[..end].to_ascii_lowercase();
        let after = &rest[end + 1..];
        let port = match after.strip_prefix(':') {
            Some(p) if !p.is_empty() => p.parse().ok()?,
            _ => default_port,
        };
        Some((host, port))
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        if !host.is_empty() && port.chars().all(|c| c.is_ascii_digit()) && !port.is_empty() {
            Some((host.to_ascii_lowercase(), port.parse().ok()?))
        } else {
            Some((authority.to_ascii_lowercase(), default_port))
        }
    } else {
        Some((authority.to_ascii_lowercase(), default_port))
    }
}

fn origin_matches_host(headers: &HeaderMap, origin: &str) -> bool {
    let Ok(url) = Url::parse(origin) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let Some(origin_host) = url.host_str() else {
        return false;
    };
    let Some(origin_port) = url.port_or_known_default() else {
        return false;
    };
    let origin_host = origin_host.to_ascii_lowercase();
    let mut candidates: Vec<String> = Vec::new();
    if let Some(h) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) {
        candidates.push(h.to_string());
    }
    for v in headers.get_all("x-forwarded-host") {
        if let Ok(s) = v.to_str()
            && let Some(first) = s.split(',').next()
        {
            candidates.push(first.trim().to_string());
        }
    }
    candidates.iter().any(|candidate| {
        parse_authority(candidate, url.scheme())
            .map(|(h, p)| h == origin_host && p == origin_port)
            .unwrap_or(false)
    })
}

fn csrf_forbidden(path: &str) -> Response {
    if path.starts_with("/api/ui/") {
        (
            StatusCode::FORBIDDEN,
            Json(json!({"error": "cross-site request blocked"})),
        )
            .into_response()
    } else {
        (StatusCode::FORBIDDEN, "Forbidden").into_response()
    }
}

/// Vérifie l'origine des requêtes mutantes (POST/PUT/PATCH/DELETE) lorsqu'un
/// navigateur fournit `Origin`/`Referer`/`Sec-Fetch-Site`. Les clients non
/// navigateurs (Sonarr/Radarr) n'envoyant pas ces en-têtes restent acceptés.
pub async fn csrf_guard(req: Request, next: Next) -> Response {
    let method = req.method().clone();
    if matches!(
        method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    ) {
        let headers = req.headers();
        let path = req.uri().path().to_string();
        if let Some(site) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok())
            && site.eq_ignore_ascii_case("cross-site")
        {
            return csrf_forbidden(&path);
        }
        if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
            if !origin_matches_host(headers, origin) {
                return csrf_forbidden(&path);
            }
        } else if let Some(referer) = headers.get(header::REFERER).and_then(|v| v.to_str().ok())
            && !origin_matches_host(headers, referer)
        {
            return csrf_forbidden(&path);
        }
    }
    next.run(req).await
}

const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; font-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'";

/// Ajoute les en-têtes de sécurité et interdit la mise en cache des réponses API.
///
/// HSTS n'est envoyé que pour une requête reçue en HTTPS (`X-Forwarded-Proto`),
/// jamais en HTTP clair où il serait ignoré (ou bloquerait un accès local).
pub async fn security_headers(req: Request, next: Next) -> Response {
    let is_api = req.uri().path().starts_with("/api/");
    let https = request_is_https(req.headers());
    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    if https {
        headers.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000"),
        );
    }
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static(CSP),
    );
    headers.insert(
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("camera=(), microphone=(), geolocation=(), payment=()"),
    );
    headers.insert(
        HeaderName::from_static("cross-origin-opener-policy"),
        HeaderValue::from_static("same-origin"),
    );
    if is_api {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    resp
}

#[cfg(test)]
mod security_tests;
