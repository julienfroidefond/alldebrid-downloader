use super::*;
use crate::test_support::{MockAd, TestApp, body_text, post_form, send, test_password};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_rate_limit_locks_after_five_failures() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();

    for i in 0..5 {
        let resp = send(
            &router,
            post_form(
                "/api/v2/auth/login",
                None,
                &[("username", "admin"), ("password", &format!("wrong-{i}"))],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK, "tentative {i}");
        assert_eq!(body_text(resp).await, "Fails.");
    }

    // Même le bon mot de passe est refusé pendant le verrouillage.
    let resp = send(
        &router,
        post_form(
            "/api/v2/auth/login",
            None,
            &[("username", "admin"), ("password", test_password())],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(resp.headers().get(header::RETRY_AFTER).is_some());
    assert_eq!(body_text(resp).await, "Fails.");
    let logs = app.state.logs.lock().unwrap().clone();
    assert!(
        logs.iter()
            .any(|l| l.message.contains("temporairement bloquée"))
    );

    // Après levée du verrouillage, la connexion redevient possible.
    app.state.sessions.record_login_success("unknown|admin");
    let resp = send(
        &router,
        post_form(
            "/api/v2/auth/login",
            None,
            &[("username", "admin"), ("password", test_password())],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_text(resp).await, "Ok.");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_preferences_ignores_username_when_managed_by_env() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    app.state.config.set_credentials_locked(true);
    let router = app.router();
    let cookie = app.session_cookie().await;
    let other = app.session_cookie().await;

    let json = r#"{"web_ui_username":"intrus","start_paused":true}"#;
    let resp = send(
        &router,
        post_form(
            "/api/v2/app/setPreferences",
            Some(&cookie),
            &[("json", json)],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let cfg = app.state.config.get().await;
    assert_eq!(cfg.web_username, "admin");
    // Les autres préférences sont appliquées.
    assert!(cfg.add_paused_default);
    // Aucune révocation : l'identifiant n'a pas changé.
    let resp = send(
        &router,
        crate::test_support::get_req("/api/v2/app/version", Some(&other)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let logs = app.state.logs.lock().unwrap().clone();
    assert!(
        logs.iter()
            .any(|l| l.message.contains("gérés par l'environnement"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_marks_cookie_secure_only_when_https_forwarded() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();

    let resp = send(
        &router,
        post_form(
            "/api/v2/auth/login",
            None,
            &[("username", "admin"), ("password", test_password())],
        ),
    )
    .await;
    let cookie = resp.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .to_string();
    assert!(cookie.contains("HttpOnly"));
    assert!(cookie.contains("SameSite=Lax"));
    assert!(!cookie.contains("Secure"));

    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/api/v2/auth/login")
        .header("content-type", "application/x-www-form-urlencoded")
        .header("x-forwarded-proto", "https")
        .body(axum::body::Body::from(format!(
            "username=admin&password={}",
            test_password()
        )))
        .unwrap();
    let resp = send(&router, req).await;
    let cookie = resp.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .to_string();
    assert!(cookie.contains("; Secure"));
}
