use super::*;
use crate::test_support::{MockAd, TestApp, body_json, body_text, get_req, send, test_password};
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
    let (t, invalid) = TrustedProxies::parse("10.0.0.0/8, 192.168.1.2 fd00::/8,bad, 1.2.3.4/40");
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

mod security;
