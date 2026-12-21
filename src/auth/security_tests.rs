use super::*;
use crate::test_support::{MockAd, TestApp, body_json, body_text, get_req, send, test_password};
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
