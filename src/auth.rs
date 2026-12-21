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
mod tests {
    use super::*;
    use crate::test_support::{
        MockAd, TestApp, body_json, body_text, get_req, send, test_password,
    };
    use axum::http::HeaderValue;
    use axum::routing::get;
    use axum::{Router, middleware};

    async fn ok_handler() -> &'static str {
        "ok"
    }

    fn auth_header_basic(user: &str, pass: &str) -> HeaderValue {
        let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
        HeaderValue::from_str(&format!("Basic {encoded}")).unwrap()
    }

    #[test]
    fn cookie_value_parses_multiple_cookies_and_quotes() {
        let mut h = HeaderMap::new();
        h.insert(
            header::COOKIE,
            HeaderValue::from_static("a=1; SID=\"abc123\"; other=x=y"),
        );
        assert_eq!(cookie_value(&h, "SID").as_deref(), Some("abc123"));
        assert_eq!(cookie_value(&h, "a").as_deref(), Some("1"));
        assert_eq!(cookie_value(&h, "missing"), None);
        assert_eq!(cookie_value(&HeaderMap::new(), "SID"), None);

        h.insert(header::COOKIE, HeaderValue::from_static("SID=first"));
        h.append(header::COOKIE, HeaderValue::from_static("SID=second"));
        assert_eq!(cookie_value(&h, "SID").as_deref(), Some("first"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn basic_and_session_authentication_helpers() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let state = &app.state;
        let ip = "198.51.100.7";
        macro_rules! basic {
            ($h:expr) => {
                authenticate_basic(state, $h, ip)
            };
        }

        assert_eq!(basic!(&HeaderMap::new()).await, AuthOutcome::Anonymous);
        let mut h = HeaderMap::new();
        h.insert(
            header::AUTHORIZATION,
            auth_header_basic("admin", test_password()),
        );
        assert_eq!(basic!(&h).await, AuthOutcome::Authenticated);

        h.insert(header::AUTHORIZATION, auth_header_basic("admin", "wrong"));
        assert_eq!(basic!(&h).await, AuthOutcome::Anonymous);
        h.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Basic !!!notbase64"),
        );
        assert_eq!(basic!(&h).await, AuthOutcome::Anonymous);
        h.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer token"),
        );
        assert_eq!(basic!(&h).await, AuthOutcome::Anonymous);
        h.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Basic dXNlcjpwYXNz"),
        );
        assert_eq!(basic!(&h).await, AuthOutcome::Anonymous);

        assert!(!is_authenticated(state, &HeaderMap::new(), ip).await);
        let mut hc = HeaderMap::new();
        let token = state.sessions.create_session().await;
        hc.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("SID={token}")).unwrap(),
        );
        assert!(is_authenticated(state, &hc, ip).await);

        let mut hb = HeaderMap::new();
        hb.insert(
            header::AUTHORIZATION,
            auth_header_basic("admin", test_password()),
        );
        assert!(is_authenticated(state, &hb, ip).await);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn basic_auth_failures_are_rate_limited_like_login() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();
        let wrong = format!("{}-faux", test_password());
        let with_basic = |path: &str, pass: &str| {
            let mut req = get_req(path, None);
            req.headers_mut()
                .insert(header::AUTHORIZATION, auth_header_basic("admin", pass));
            req
        };

        // Les échecs Basic sur la route publique /api/ui/me comptent aussi.
        for _ in 0..4 {
            let resp = send(&router, with_basic("/api/ui/me", &wrong)).await;
            assert_eq!(body_json(resp).await["authenticated"], false);
        }
        let resp = send(&router, with_basic("/api/v2/app/version", &wrong)).await;
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(resp.headers().contains_key(header::RETRY_AFTER));

        // Verrouillé : même le bon mot de passe est refusé sans vérification,
        // et /api/ui/me ne sert pas d'oracle.
        let resp = send(&router, with_basic("/api/v2/app/version", test_password())).await;
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        let resp = send(&router, with_basic("/api/ui/dashboard", test_password())).await;
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(body_json(resp).await["error"], "too many attempts");
        let resp = send(&router, with_basic("/api/ui/me", test_password())).await;
        assert_eq!(body_json(resp).await["authenticated"], false);

        // Le cookie de session reste utilisable pendant le verrou Basic.
        let cookie = app.session_cookie().await;
        let resp = send(&router, get_req("/api/v2/app/version", Some(&cookie))).await;
        assert_eq!(resp.status(), StatusCode::OK);

        // Le verrou est partagé avec /auth/login (même clé ip|utilisateur).
        let resp = send(
            &router,
            crate::test_support::post_form(
                "/api/v2/auth/login",
                None,
                &[("username", "admin"), ("password", test_password())],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);

        // Journal échantillonné : un seul avertissement pour cette clé.
        let warns = app
            .state
            .logs
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.message.contains("Échec d'authentification Basic"))
            .count();
        assert_eq!(warns, 1);
    }

    #[test]
    fn trusted_proxies_parse_ips_and_cidrs() {
        let (t, invalid) =
            TrustedProxies::parse("10.0.0.0/8, 192.168.1.2 fd00::/8,bad, 1.2.3.4/40");
        assert_eq!(invalid, vec!["bad".to_string(), "1.2.3.4/40".to_string()]);
        assert!(t.contains("10.20.30.40".parse().unwrap()));
        assert!(t.contains("::ffff:10.1.1.1".parse().unwrap()));
        assert!(t.contains("192.168.1.2".parse().unwrap()));
        assert!(!t.contains("192.168.1.3".parse().unwrap()));
        assert!(t.contains("fd12::1".parse().unwrap()));
        assert!(!t.contains("2001:db8::1".parse().unwrap()));
        assert!(
            TrustedProxies::parse("0.0.0.0/0")
                .0
                .contains("8.8.8.8".parse().unwrap())
        );
        assert!(TrustedProxies::parse("").0.is_empty());
    }

    #[test]
    fn client_ip_uses_forwarded_for_only_from_trusted_proxy() {
        let (trusted, _) = TrustedProxies::parse("10.0.0.0/8");
        let mut h = HeaderMap::new();
        h.insert(
            "x-forwarded-for",
            HeaderValue::from_static("6.6.6.6, 203.0.113.9, 10.0.0.3"),
        );
        let proxy: IpAddr = "10.0.0.2".parse().unwrap();
        let outsider: IpAddr = "198.51.100.1".parse().unwrap();

        // Pair de confiance : premier saut non fiable en partant de la droite
        // (la valeur la plus à gauche, forgeable par le client, est ignorée).
        assert_eq!(resolve_client_ip(Some(proxy), &h, &trusted), "203.0.113.9");
        // Pair non fiable : X-Forwarded-For ignoré.
        assert_eq!(
            resolve_client_ip(Some(outsider), &h, &trusted),
            "198.51.100.1"
        );
        // Aucun proxy configuré : X-Forwarded-For ignoré.
        assert_eq!(
            resolve_client_ip(Some(proxy), &h, &TrustedProxies::default()),
            "10.0.0.2"
        );
        // Sans en-tête : IP du proxy.
        assert_eq!(
            resolve_client_ip(Some(proxy), &HeaderMap::new(), &trusted),
            "10.0.0.2"
        );
        // Valeur illisible : on s'arrête au dernier saut sûr.
        h.insert(
            "x-forwarded-for",
            HeaderValue::from_static("6.6.6.6, garbage, 10.0.0.3"),
        );
        assert_eq!(resolve_client_ip(Some(proxy), &h, &trusted), "10.0.0.3");
        // Ports et IPv6 entre crochets acceptés ; plusieurs en-têtes concaténés.
        let mut h = HeaderMap::new();
        h.append(
            "x-forwarded-for",
            HeaderValue::from_static("[2001:db8::5]:443"),
        );
        h.append("x-forwarded-for", HeaderValue::from_static("10.9.9.9:1234"));
        assert_eq!(resolve_client_ip(Some(proxy), &h, &trusted), "2001:db8::5");
        assert_eq!(resolve_client_ip(None, &h, &trusted), "unknown");
    }

    #[test]
    fn cookie_secure_modes() {
        assert_eq!(CookieSecure::parse("AUTO"), Some(CookieSecure::Auto));
        assert_eq!(CookieSecure::parse(""), Some(CookieSecure::Auto));
        assert_eq!(CookieSecure::parse("always"), Some(CookieSecure::Always));
        assert_eq!(CookieSecure::parse("never"), Some(CookieSecure::Never));
        assert_eq!(CookieSecure::parse("maybe"), None);

        let plain = HeaderMap::new();
        let mut https = HeaderMap::new();
        https.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        let c = |mode, h| session_cookie_with(mode, h, "tok", 10);
        assert!(!c(CookieSecure::Auto, &plain).contains("Secure"));
        assert!(c(CookieSecure::Auto, &https).ends_with("; Secure"));
        assert!(c(CookieSecure::Always, &plain).ends_with("; Secure"));
        assert!(!c(CookieSecure::Never, &https).contains("Secure"));
        assert!(c(CookieSecure::Never, &https).contains("SameSite=Lax"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn auth_middleware_allows_and_rejects_per_route_family() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let protected = Router::new()
            .route("/api/ui/secret", get(ok_handler))
            .route("/api/v2/secret", get(ok_handler))
            .route_layer(middleware::from_fn_with_state(
                app.state.clone(),
                require_auth,
            ));

        let resp = send(&protected, get_req("/api/ui/secret", None)).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        let v = body_json(resp).await;
        assert_eq!(v["error"], "unauthorized");

        let resp = send(&protected, get_req("/api/v2/secret", None)).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(body_text(resp).await, "Forbidden");

        let cookie = app.session_cookie().await;
        let resp = send(&protected, get_req("/api/v2/secret", Some(&cookie))).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(body_text(resp).await, "ok");

        let mut req = get_req("/api/ui/secret", None);
        req.headers_mut().insert(
            header::AUTHORIZATION,
            auth_header_basic("admin", test_password()),
        );
        let resp = send(&protected, req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(body_text(resp).await, "ok");

        let resp = send(&protected, get_req("/api/ui/secret", Some("SID=invalid"))).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }
}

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
mod security_tests {
    use super::*;
    use crate::test_support::{
        MockAd, TestApp, body_json, body_text, get_req, send, test_password,
    };
    use axum::Router;
    use axum::body::Body;
    use axum::middleware;
    use axum::routing::{get, post};

    async fn ok() -> &'static str {
        "ok"
    }

    fn post_req(path: &str, headers: &[(&str, &str)]) -> Request<Body> {
        let mut b = Request::builder().method(Method::POST).uri(path);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        b.body(Body::empty()).unwrap()
    }

    #[test]
    fn authority_parser_handles_ports_ipv6_and_defaults() {
        assert_eq!(
            parse_authority("example.com", "http"),
            Some(("example.com".into(), 80))
        );
        assert_eq!(
            parse_authority("example.com:8080", "https"),
            Some(("Example.COM".to_lowercase(), 8080))
        );
        assert_eq!(
            parse_authority("example.com", "https"),
            Some(("example.com".into(), 443))
        );
        assert_eq!(
            parse_authority("[::1]:3000", "http"),
            Some(("::1".into(), 3000))
        );
        assert_eq!(parse_authority("[::1]", "https"), Some(("::1".into(), 443)));
        assert_eq!(parse_authority("", "http"), None);
        assert_eq!(
            parse_authority("host:notaport", "http"),
            Some(("host:notaport".into(), 80))
        );
    }

    #[tokio::test]
    async fn csrf_guard_blocks_cross_site_mutations_and_allows_legit_clients() {
        let router = Router::new()
            .route("/api/ui/action", post(ok))
            .route("/api/v2/action", post(ok))
            .route("/api/ui/action", get(ok))
            .layer(middleware::from_fn(csrf_guard));

        // Client non-navigateur (Sonarr/curl) sans Origin : autorisé.
        let resp = send(&router, post_req("/api/v2/action", &[])).await;
        assert_eq!(resp.status(), StatusCode::OK);

        // Même origine : autorisé (Host + Origin).
        let resp = send(
            &router,
            post_req(
                "/api/ui/action",
                &[
                    ("host", "app.example:3000"),
                    ("origin", "http://app.example:3000"),
                ],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);

        // Origine croisée : refusée.
        let resp = send(
            &router,
            post_req(
                "/api/ui/action",
                &[
                    ("host", "app.example:3000"),
                    ("origin", "http://evil.example"),
                ],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let v = body_json(resp).await;
        assert_eq!(v["error"], "cross-site request blocked");

        // API qBittorrent : texte "Forbidden" comme le reste de l'API.
        let resp = send(
            &router,
            post_req(
                "/api/v2/action",
                &[
                    ("host", "app.example:3000"),
                    ("origin", "http://evil.example"),
                ],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(body_text(resp).await, "Forbidden");

        // Origine sans Host : refusée.
        let resp = send(
            &router,
            post_req("/api/ui/action", &[("origin", "http://app.example:3000")]),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // X-Forwarded-Host (reverse proxy) : autorisé si cohérent.
        let resp = send(
            &router,
            post_req(
                "/api/ui/action",
                &[
                    ("host", "backend:3000"),
                    ("x-forwarded-host", "public.example"),
                    ("origin", "https://public.example"),
                ],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);

        // Referer sans Origin.
        let resp = send(
            &router,
            post_req(
                "/api/ui/action",
                &[
                    ("host", "app.example:3000"),
                    ("referer", "http://app.example:3000/page"),
                ],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let resp = send(
            &router,
            post_req(
                "/api/ui/action",
                &[
                    ("host", "app.example:3000"),
                    ("referer", "http://evil.example/page"),
                ],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // Sec-Fetch-Site: cross-site refusé, same-origin accepté.
        let resp = send(
            &router,
            post_req(
                "/api/ui/action",
                &[
                    ("host", "app.example:3000"),
                    ("sec-fetch-site", "cross-site"),
                ],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let resp = send(
            &router,
            post_req(
                "/api/ui/action",
                &[
                    ("host", "app.example:3000"),
                    ("sec-fetch-site", "same-origin"),
                ],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);

        // GET n'est pas concerné par la protection CSRF.
        let get_router = Router::new()
            .route("/api/ui/action", get(ok))
            .layer(middleware::from_fn(csrf_guard));
        let req = Request::builder()
            .method(Method::GET)
            .uri("/api/ui/action")
            .header("origin", "http://evil.example")
            .body(Body::empty())
            .unwrap();
        let resp = send(&get_router, req).await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn security_headers_are_added_and_api_is_not_cacheable() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();

        let resp = send(&router, get_req("/", None)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let h = resp.headers();
        assert_eq!(h["x-content-type-options"], "nosniff");
        assert_eq!(h["x-frame-options"], "DENY");
        assert_eq!(h["referrer-policy"], "no-referrer");
        assert_eq!(h["cross-origin-opener-policy"], "same-origin");
        assert!(
            h["content-security-policy"]
                .to_str()
                .unwrap()
                .contains("default-src 'self'")
        );
        assert!(
            h["content-security-policy"]
                .to_str()
                .unwrap()
                .contains("frame-ancestors 'none'")
        );
        assert!(
            h["content-security-policy"]
                .to_str()
                .unwrap()
                .contains("object-src 'none'")
        );
        assert!(h.contains_key("permissions-policy"));

        let resp = send(&router, get_req("/api/ui/me", None)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()["cache-control"], "no-store");
        assert_eq!(resp.headers()["x-content-type-options"], "nosniff");

        // HSTS uniquement pour une requête reçue en HTTPS par le proxy.
        assert!(!resp.headers().contains_key("strict-transport-security"));
        let mut req = get_req("/api/ui/me", None);
        req.headers_mut()
            .insert("x-forwarded-proto", HeaderValue::from_static("https"));
        let resp = send(&router, req).await;
        assert_eq!(
            resp.headers()["strict-transport-security"],
            "max-age=31536000"
        );

        // Même les réponses d'erreur API reçoivent les en-têtes.
        let resp = send(&router, get_req("/api/v2/app/version", None)).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(resp.headers()["cache-control"], "no-store");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cross_site_login_is_rejected_on_real_router() {
        let mock = MockAd::start().await;
        let app = TestApp::new(&mock).await;
        let router = app.router();

        let body = format!("username=admin&password={}", test_password());
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/v2/auth/login")
            .header("content-type", "application/x-www-form-urlencoded")
            .header("host", "127.0.0.1:3000")
            .header("origin", "http://evil.example")
            .body(Body::from(body.clone()))
            .unwrap();
        let resp = send(&router, req).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/v2/auth/login")
            .header("content-type", "application/x-www-form-urlencoded")
            .header("host", "127.0.0.1:3000")
            .header("origin", "http://127.0.0.1:3000")
            .body(Body::from(body))
            .unwrap();
        let resp = send(&router, req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(body_text(resp).await, "Ok.");
    }
}
