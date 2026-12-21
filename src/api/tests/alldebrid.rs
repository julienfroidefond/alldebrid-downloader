use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn alldebrid_test_endpoint_handles_tokens_and_errors() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = app.session_cookie().await;

    // Jeton enregistré (courant) : succès + cache utilisateur
    let resp = send(
        &router,
        post_json("/api/ui/alldebrid/test", Some(&cookie), &json!({})),
    )
    .await;
    let v = body_json(resp).await;
    assert_eq!(v["ok"], true);
    assert_eq!(v["user"]["username"], "mockuser");
    assert_eq!(v["user"]["is_premium"], true);
    assert_eq!(
        app.state.ad_account.user_status().0.unwrap().username,
        "mockuser"
    );

    // Jeton fourni invalide : erreur, sans écraser le cache courant
    let resp = send(
        &router,
        post_json(
            "/api/ui/alldebrid/test",
            Some(&cookie),
            &json!({"token": "bad-token"}),
        ),
    )
    .await;
    let v = body_json(resp).await;
    assert_eq!(v["ok"], false);
    assert!(v["error"].as_str().unwrap().contains("AUTH_BAD_APIKEY"));
    assert_eq!(
        app.state.ad_account.user_status().0.unwrap().username,
        "mockuser"
    );

    // Erreur AllDebrid sur le jeton courant
    mock.with_inner(|s| {
        s.user_error = Some(("AUTH_BLOCKED".into(), "email verification".into()));
    });
    let resp = send(
        &router,
        post_json("/api/ui/alldebrid/test", Some(&cookie), &json!({})),
    )
    .await;
    let v = body_json(resp).await;
    assert_eq!(v["ok"], false);
    assert!(v["error"].as_str().unwrap().contains("email verification"));
    assert!(app.state.ad_account.user_status().1.is_some());

    // Aucun jeton configuré
    crate::test_support::clear_ad_token(&app.state).await;
    let resp = send(
        &router,
        post_json("/api/ui/alldebrid/test", Some(&cookie), &json!({})),
    )
    .await;
    let v = body_json(resp).await;
    assert_eq!(v["ok"], false);
    assert!(v["error"].as_str().unwrap().contains("Aucun jeton"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pin_start_check_activation_and_errors() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    crate::test_support::clear_ad_token(&app.state).await;
    let router = app.router();
    let cookie = app.session_cookie().await;

    let resp = send(
        &router,
        post_empty("/api/ui/alldebrid/pin/start", Some(&cookie)),
    )
    .await;
    let v = body_json(resp).await;
    assert_eq!(v["ok"], true);
    assert_eq!(v["pin"], "ABCD");
    assert!(v["user_url"].as_str().unwrap().contains("ABCD"));
    assert_eq!(v["expires_in"], 600);
    assert_eq!(
        app.state.ad_account.pending_pin().unwrap().check,
        "check-123"
    );

    mock.with_inner(|s| s.pin_activated = false);
    let resp = send(
        &router,
        post_empty("/api/ui/alldebrid/pin/check", Some(&cookie)),
    )
    .await;
    let v = body_json(resp).await;
    assert_eq!(v["ok"], true);
    assert_eq!(v["activated"], false);
    assert_eq!(v["expires_in"], 500);
    assert!(app.state.config.get().await.alldebrid_token.is_empty());
    assert!(app.state.ad_account.pending_pin().is_some());

    mock.with_inner(|s| s.pin_activated = true);
    let resp = send(
        &router,
        post_empty("/api/ui/alldebrid/pin/check", Some(&cookie)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    assert_eq!(v["ok"], true);
    assert_eq!(v["activated"], true);
    assert_eq!(v["user"]["username"], "mockuser");
    assert_eq!(app.state.config.get().await.alldebrid_token, "pin-api-key");
    assert!(app.state.ad_account.pending_pin().is_none());
    let persisted = crate::config::Config::load(&app.dir.child("config.json"));
    assert_eq!(persisted.alldebrid_token, "pin-api-key");

    // Plus de PIN en attente
    let resp = send(
        &router,
        post_empty("/api/ui/alldebrid/pin/check", Some(&cookie)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let v = body_json(resp).await;
    assert!(v["error"].as_str().unwrap().contains("Aucun code PIN"));

    // Erreur PIN_EXPIRED : le PIN en attente est effacé
    let resp = send(
        &router,
        post_empty("/api/ui/alldebrid/pin/start", Some(&cookie)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    mock.with_inner(|s| {
        s.pin_error = Some(("PIN_EXPIRED".into(), "expired".into()));
    });
    let resp = send(
        &router,
        post_empty("/api/ui/alldebrid/pin/check", Some(&cookie)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let v = body_json(resp).await;
    assert!(v["error"].as_str().unwrap().contains("PIN_EXPIRED"));
    assert!(app.state.ad_account.pending_pin().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pin_check_distinguishes_transient_errors_and_failed_linking() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    crate::test_support::clear_ad_token(&app.state).await;
    let router = app.router();
    let cookie = app.session_cookie().await;

    let resp = send(
        &router,
        post_empty("/api/ui/alldebrid/pin/check", Some(&cookie)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let v = body_json(resp).await;
    assert_eq!(v["pending"], false);
    assert_eq!(v["code"], "NO_PENDING_PIN");

    let resp = send(
        &router,
        post_empty("/api/ui/alldebrid/pin/start", Some(&cookie)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    // Erreur passagère (hors PIN_*) : le code reste en attente.
    mock.with_inner(|s| {
        s.pin_error = Some(("MAINTENANCE".into(), "maintenance en cours".into()));
    });
    let resp = send(
        &router,
        post_empty("/api/ui/alldebrid/pin/check", Some(&cookie)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let v = body_json(resp).await;
    assert_eq!(v["ok"], false);
    assert_eq!(v["pending"], true);
    assert_eq!(v["code"], "MAINTENANCE");
    assert!(app.state.ad_account.pending_pin().is_some());

    // Code validé mais jeton impossible à enregistrer : échec explicite.
    mock.with_inner(|s| {
        s.pin_error = None;
        s.pin_activated = true;
    });
    break_config_persistence(&app);
    let resp = send(
        &router,
        post_empty("/api/ui/alldebrid/pin/check", Some(&cookie)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let v = body_json(resp).await;
    assert_eq!(v["ok"], false);
    assert_eq!(v["activated"], true);
    assert_eq!(v["pending"], false);
    assert!(v["error"].as_str().unwrap().contains("Sauvegarde"));
    assert!(app.state.config.get().await.alldebrid_token.is_empty());
    assert!(app.state.ad_account.pending_pin().is_none());
}
