use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ui_add_torrent_lines_category_paused_and_errors() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let tv_dir = app.dir.child("tv").to_string_lossy().to_string();
    app.state.config.set_category("tv", &tv_dir).await.unwrap();
    let router = app.router();
    let cookie = app.session_cookie().await;

    let h1 = "1".repeat(40);
    let payload = json!({
        "magnet": format!("magnet:?xt=urn:btih:{h1}&dn=ui-add"),
        "category": "tv",
        "tags": "a, b",
        "paused": false
    });
    let resp = send(
        &router,
        post_json("/api/ui/torrents/add", Some(&cookie), &payload),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    assert_eq!(v["ok"], true);
    assert_eq!(v["added"], 1);
    assert_eq!(v["hashes"][0], h1);
    assert_eq!(v["errors"].as_array().unwrap().len(), 0);
    assert!(v.get("error").is_none());
    let t = app.state.torrents.get(&h1).await.unwrap();
    assert_eq!(t.save_path, tv_dir);
    assert_eq!(t.category, "tv");
    assert_eq!(t.tags, "a, b");
    assert!(!t.paused);

    // Plusieurs lignes : une valide + une invalide, et pause
    let h2 = "2".repeat(40);
    let payload = json!({
        "magnet": format!("magnet:?xt=urn:btih:{h2}&dn=ui-slow\nnot-a-magnet"),
        "paused": true
    });
    let resp = send(
        &router,
        post_json("/api/ui/torrents/add", Some(&cookie), &payload),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    assert_eq!(v["ok"], true);
    assert_eq!(v["added"], 1);
    assert_eq!(v["errors"].as_array().unwrap().len(), 1);
    // Succès partiel : le motif de l'échec reste lisible.
    assert_eq!(v["error"], v["errors"][0]);
    let t = app.state.torrents.get(&h2).await.unwrap();
    assert!(t.paused);
    assert_eq!(t.state, TorrentState::Paused);

    let resp = send(
        &router,
        post_json(
            "/api/ui/torrents/add",
            Some(&cookie),
            &json!({"magnet": "invalid"}),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let v = body_json(resp).await;
    assert_eq!(v["ok"], false);
    assert_eq!(v["added"], 0);
    assert_eq!(v["errors"].as_array().unwrap().len(), 1);
    // `error` reprend le motif (lu par les clients qui ignorent `errors`).
    assert!(!v["error"].as_str().unwrap().is_empty());
    assert_eq!(v["error"], v["errors"][0]);

    let resp = send(
        &router,
        post_json(
            "/api/ui/torrents/add",
            Some(&cookie),
            &json!({"magnet": "   "}),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let v = body_json(resp).await;
    assert!(v["error"].as_str().unwrap().contains("Aucun lien"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ui_add_direct_accepts_form_payload_without_token() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    crate::test_support::clear_ad_token(&app.state).await;
    let router = app.router();
    let cookie = app.session_cookie().await;

    // Charge utile envoyée par le formulaire « Fichier direct ».
    let payload = json!({
        "url": "http://127.0.0.1:9/films/demo.mkv",
        "via": "direct",
        "category": "films",
        "save_path": "",
        "tags": "a, b",
        "paused": true
    });
    let resp = send(
        &router,
        post_json("/api/ui/direct/add", Some(&cookie), &payload),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    assert_eq!(v["ok"], true);
    let hash = v["hash"].as_str().unwrap().to_string();
    assert_eq!(hash.len(), 40);
    let t = app.state.torrents.get(&hash).await.unwrap();
    assert_eq!(t.files.len(), 1);
    assert_eq!(t.files[0].name, "demo.mkv");
    assert_eq!(t.files[0].link_via, "direct");
    assert_eq!(t.category, "films");
    assert_eq!(t.tags, "a, b");
    assert!(t.paused);
    // Aucun appel AllDebrid pour un lien direct.
    assert_eq!(mock.with_inner(|s| s.upload_count), 0);

    // via=alldebrid sans jeton : refus explicite.
    let resp = send(
        &router,
        post_json(
            "/api/ui/direct/add",
            Some(&cookie),
            &json!({"url": "http://127.0.0.1:9/demo.mkv", "via": "alldebrid"}),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let v = body_json(resp).await;
    assert_eq!(v["ok"], false);
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .contains("Clé API AllDebrid non configurée")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ui_retry_logs_and_auth_enforcement() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = app.session_cookie().await;

    // Authentification requise sur l'API UI
    let resp = send(&router, get_req("/api/ui/logs", None)).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let v = body_json(resp).await;
    assert_eq!(v["error"], "unauthorized");
    let resp = send(&router, get_req("/api/ui/dashboard", None)).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // Logs
    app.state.log("INFO", "événement de test");
    let resp = send(&router, get_req("/api/ui/logs", Some(&cookie))).await;
    let v = body_json(resp).await;
    assert!(v.as_array().unwrap().iter().any(|l| {
        l["message"] == "événement de test" && l["level"] == "INFO" && l["ts"].is_number()
    }));

    // Retry local
    let hash = "9".repeat(40);
    let mut t = torrent(&hash, "retry-me");
    t.state = TorrentState::Error;
    t.availability = Availability::Available;
    t.error = Some("err".into());
    t.ad_ready = true;
    t.files_fetched = true;
    insert(&app, t).await;
    let resp = send(
        &router,
        post_empty(&format!("/api/ui/torrents/{hash}/retry"), Some(&cookie)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    assert_eq!(v["ok"], true);
    assert_eq!(
        app.state.torrents.get(&hash).await.unwrap().state,
        TorrentState::Queued
    );

    let resp = send(
        &router,
        post_empty("/api/ui/torrents/unknown/retry", Some(&cookie)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let v = body_json(resp).await;
    assert_eq!(v["ok"], false);
    assert!(v["error"].is_string());
}
