use crate::config::constant_time_eq;
use crate::state::AppState;
use axum::Json;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use serde_json::json;
use std::sync::Arc;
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

async fn basic_creds_valid(state: &AppState, headers: &HeaderMap) -> bool {
    let Some(hv) = headers.get(header::AUTHORIZATION) else {
        return false;
    };
    let Ok(s) = hv.to_str() else { return false };
    let rest = s
        .strip_prefix("Basic ")
        .or_else(|| s.strip_prefix("basic "))
        .unwrap_or("");
    if rest.is_empty() {
        return false;
    }
    let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(rest.trim()) else {
        return false;
    };
    let Ok(text) = String::from_utf8(decoded) else {
        return false;
    };
    let Some((u, p)) = text.split_once(':') else {
        return false;
    };
    state
        .config
        .read(|cfg| constant_time_eq(u, &cfg.web_username) && cfg.verify_web_password(p))
        .await
}

pub async fn is_authenticated(state: &Arc<AppState>, headers: &HeaderMap) -> bool {
    if let Some(token) = cookie_value(headers, "SID")
        && state.sessions.is_session_valid(&token).await
    {
        return true;
    }
    basic_creds_valid(state, headers).await
}

pub async fn require_auth(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    if is_authenticated(&state, req.headers()).await {
        return next.run(req).await;
    }
    let path = req.uri().path().to_string();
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

        assert!(!basic_creds_valid(state, &HeaderMap::new()).await);
        let mut h = HeaderMap::new();
        h.insert(
            header::AUTHORIZATION,
            auth_header_basic("admin", test_password()),
        );
        assert!(basic_creds_valid(state, &h).await);

        h.insert(header::AUTHORIZATION, auth_header_basic("admin", "wrong"));
        assert!(!basic_creds_valid(state, &h).await);
        h.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Basic !!!notbase64"),
        );
        assert!(!basic_creds_valid(state, &h).await);
        h.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer token"),
        );
        assert!(!basic_creds_valid(state, &h).await);
        h.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Basic dXNlcjpwYXNz"),
        );
        assert!(!basic_creds_valid(state, &h).await);

        assert!(!is_authenticated(state, &HeaderMap::new()).await);
        let mut hc = HeaderMap::new();
        let token = state.sessions.create_session().await;
        hc.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("SID={token}")).unwrap(),
        );
        assert!(is_authenticated(state, &hc).await);

        let mut hb = HeaderMap::new();
        hb.insert(
            header::AUTHORIZATION,
            auth_header_basic("admin", test_password()),
        );
        assert!(is_authenticated(state, &hb).await);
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
pub async fn security_headers(req: Request, next: Next) -> Response {
    let is_api = req.uri().path().starts_with("/api/");
    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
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
