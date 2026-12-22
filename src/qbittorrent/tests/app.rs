use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_failure_success_and_logout() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();

    // Sans authentification
    let resp = send(&router, get_req("/api/v2/app/version", None)).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(body_text(resp).await, "Forbidden");

    // Mauvais identifiants
    let resp = send(
        &router,
        post_form(
            "/api/v2/auth/login",
            None,
            &[("username", "admin"), ("password", "nope")],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp.headers().get(header::SET_COOKIE).is_none());
    assert_eq!(body_text(resp).await, "Fails.");

    let cookie = login(&router).await;
    let resp = send(&router, get_req("/api/v2/app/version", Some(&cookie))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_text(resp).await, "v4.6.7");

    let resp = send(&router, post_empty("/api/v2/auth/logout", Some(&cookie))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let clear = resp
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(clear.contains("Max-Age=0"));
    assert!(clear.contains("SameSite=Lax"));
    assert_eq!(body_text(resp).await, "Ok.");
    let resp = send(&router, get_req("/api/v2/app/version", Some(&cookie))).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn app_version_webapi_and_build_info() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = login(&router).await;

    let resp = send(&router, get_req("/api/v2/app/webapiVersion", Some(&cookie))).await;
    assert_eq!(body_text(resp).await, "2.9.3");

    let resp = send(&router, get_req("/api/v2/app/buildInfo", Some(&cookie))).await;
    let v = body_json(resp).await;
    assert_eq!(v["bitness"], 64);
    assert!(v["qt"].is_string());
    assert!(v["libtorrent"].is_string());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn preferences_get_and_set_preferences_validation() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = login(&router).await;

    let resp = send(&router, get_req("/api/v2/app/preferences", Some(&cookie))).await;
    let prefs = body_json(resp).await;
    assert_eq!(
        prefs["save_path"],
        app.state.config.get().await.default_save_path.as_str()
    );
    assert_eq!(prefs["max_active_downloads"], 2);
    assert_eq!(prefs["start_paused"], false);
    assert_eq!(prefs["web_ui_username"], "admin");
    assert_eq!(prefs["web_ui_port"], 3000);
    assert_eq!(prefs["dht"], true);
    assert_eq!(prefs["queueing_enabled"], true);

    let new_path = app.dir.child("new-downloads");
    let body = json!({
        "save_path": new_path.to_string_lossy(),
        "max_active_downloads": 7,
        "start_paused": true,
        "web_ui_username": "boss"
    })
    .to_string();
    let resp = send(
        &router,
        post_form(
            "/api/v2/app/setPreferences",
            Some(&cookie),
            &[("json", &body)],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_text(resp).await, "Ok.");
    {
        let cfg = app.state.config.get().await;
        assert_eq!(cfg.max_concurrent_downloads, 7);
        assert!(cfg.add_paused_default);
        assert_eq!(cfg.web_username, "boss");
        assert_eq!(cfg.default_save_path, new_path.to_string_lossy());
    }
    let resp = send(&router, get_req("/api/v2/app/preferences", Some(&cookie))).await;
    let prefs = body_json(resp).await;
    assert_eq!(prefs["max_active_downloads"], 7);
    assert_eq!(prefs["start_paused"], true);
    assert_eq!(prefs["web_ui_username"], "boss");

    let resp = send(
        &router,
        post_form("/api/v2/app/setPreferences", Some(&cookie), &[]),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let resp = send(
        &router,
        post_form(
            "/api/v2/app/setPreferences",
            Some(&cookie),
            &[("json", "{invalid")],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_preferences_username_change_revokes_other_sessions() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let current = login(&router).await;
    let other = login(&router).await;
    assert_ne!(current, other);

    let set_prefs = |cookie: String, body: String| {
        let router = router.clone();
        async move {
            send(
                &router,
                post_form(
                    "/api/v2/app/setPreferences",
                    Some(&cookie),
                    &[("json", &body)],
                ),
            )
            .await
        }
    };
    let status_of = |cookie: String| {
        let router = router.clone();
        async move {
            send(&router, get_req("/api/v2/app/version", Some(&cookie)))
                .await
                .status()
        }
    };

    // Un changement sans identifiant ne révoque rien.
    let resp = set_prefs(current.clone(), json!({"start_paused": true}).to_string()).await;
    assert_eq!(body_text(resp).await, "Ok.");
    assert_eq!(status_of(other.clone()).await, StatusCode::OK);

    // Changement d'identifiant : l'appelant reste connecté, l'autre session est révoquée.
    let resp = set_prefs(
        current.clone(),
        json!({"web_ui_username": "boss"}).to_string(),
    )
    .await;
    assert_eq!(body_text(resp).await, "Ok.");
    assert_eq!(status_of(current.clone()).await, StatusCode::OK);
    assert_eq!(status_of(other).await, StatusCode::FORBIDDEN);
    let logs = app.state.logs.lock().unwrap().clone();
    assert!(
        logs.iter()
            .any(|l| l.message.contains("API qBittorrent : les autres sessions"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_preferences_download_limit_reconciles_torrents() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = login(&router).await;
    let hashes: Vec<String> = (1..=3).map(|i| i.to_string().repeat(40)).collect();
    for (idx, hash) in hashes.iter().enumerate() {
        let mut t = torrent(hash, &format!("t{idx}"));
        t.state = TorrentState::Queued;
        t.ad_ready = true;
        t.files_fetched = true;
        t.added_on = 10 + idx as i64;
        insert(&app, t).await;
    }

    // Abaissement de 2 (défaut) à 1 via l'API qBittorrent.
    let body = json!({"max_active_downloads": 1}).to_string();
    let resp = send(
        &router,
        post_form(
            "/api/v2/app/setPreferences",
            Some(&cookie),
            &[("json", &body)],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_text(resp).await, "Ok.");
    let first = app.state.torrents.get(&hashes[0]).await.unwrap();
    assert_eq!(first.state, TorrentState::Queued);
    assert!(!first.paused_by_limit);
    for hash in &hashes[1..] {
        let t = app.state.torrents.get(hash).await.unwrap();
        assert_eq!(t.state, TorrentState::Paused);
        assert!(t.paused_by_limit);
    }

    // Une préférence sans effet sur la limite ne réconcilie pas.
    let body = json!({"start_paused": true}).to_string();
    let resp = send(
        &router,
        post_form(
            "/api/v2/app/setPreferences",
            Some(&cookie),
            &[("json", &body)],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    for hash in &hashes[1..] {
        assert!(app.state.torrents.get(hash).await.unwrap().paused_by_limit);
    }

    // Relèvement à 3 : tous les torrents en pause limite reprennent.
    let body = json!({"max_active_downloads": 3}).to_string();
    let resp = send(
        &router,
        post_form(
            "/api/v2/app/setPreferences",
            Some(&cookie),
            &[("json", &body)],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    for hash in &hashes {
        let t = app.state.torrents.get(hash).await.unwrap();
        assert_eq!(t.state, TorrentState::Queued);
        assert!(!t.paused);
        assert!(!t.paused_by_limit);
    }
}

/// Constat 8 : un échec d'application des préférences n'est pas masqué.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_preferences_reports_persistence_failure() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = login(&router).await;

    // Des déclencheurs refusant toute écriture de la configuration rendent la
    // sauvegarde impossible, sans toucher aux sessions (même base SQLite).
    let conn = rusqlite::Connection::open(app.dir.child("data.sqlite")).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER deny_config_insert BEFORE INSERT ON app_config
             BEGIN SELECT RAISE(FAIL, 'lecture seule'); END;
         CREATE TRIGGER deny_config_update BEFORE UPDATE ON app_config
             BEGIN SELECT RAISE(FAIL, 'lecture seule'); END;",
    )
    .unwrap();
    drop(conn);

    let body = json!({"max_active_downloads": 9}).to_string();
    let resp = send(
        &router,
        post_form(
            "/api/v2/app/setPreferences",
            Some(&cookie),
            &[("json", &body)],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_ne!(body_text(resp).await, "Ok.");
    assert_ne!(app.state.config.get().await.max_concurrent_downloads, 9);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn protected_routes_require_authentication() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    for path in [
        "/api/v2/app/preferences",
        "/api/v2/torrents/info",
        "/api/v2/torrents/categories",
        "/api/v2/transfer/info",
        "/api/v2/sync/maindata",
    ] {
        let resp = send(&router, get_req(path, None)).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "route {path}");
    }
    let resp = send(
        &router,
        post_form("/api/v2/torrents/delete", None, &[("hashes", "all")]),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}
