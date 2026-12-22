use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn me_public_endpoint_reflects_session() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();

    let resp = send(&router, get_req("/api/ui/me", None)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    assert_eq!(v["authenticated"], false);
    assert!(v["username"].is_null());
    assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));

    let cookie = app.session_cookie().await;
    let resp = send(&router, get_req("/api/ui/me", Some(&cookie))).await;
    let v = body_json(resp).await;
    assert_eq!(v["authenticated"], true);
    assert_eq!(v["username"], "admin");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_get_masks_secrets_and_update_validates() {
    let mock = MockAd::start().await;
    let mut cfg = crate::config::Config::default();
    cfg.alldebrid_token = "abcdef123456".into();
    cfg.categories.insert(
        "tv".into(),
        CategoryConfig {
            save_path: "/downloads/tv".into(),
        },
    );
    let app = TestApp::with_config(&mock, Some(cfg)).await;
    let router = app.router();
    let cookie = app.session_cookie().await;

    let resp = send(&router, get_req("/api/ui/settings", Some(&cookie))).await;
    let v = body_json(resp).await;
    assert_eq!(v["alldebrid_token_set"], true);
    assert_eq!(v["alldebrid_token_hint"], "••••••3456");
    assert!(!v.to_string().contains("abcdef123456"));
    assert!(v.get("web_password").is_none());
    assert_eq!(v["web_password_set"], true);
    assert_eq!(v["web_username"], "admin");
    assert_eq!(v["categories"][0]["name"], "tv");
    assert_eq!(v["categories"][0]["save_path"], "/downloads/tv");
    assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(v["data_dir"], app.state.data_dir.to_string_lossy().as_ref());

    let payload = json!({
        "alldebrid_token": "new-token",
        "web_username": "  root  ",
        "web_password": "",
        "default_save_path": "relative-downloads",
        "categories": [
            {"name": "tv", "save_path": "relative/tv"},
            {"name": "movies", "save_path": ""},
            {"name": "   ", "save_path": "ignored"}
        ],
        "max_concurrent_downloads": 999,
        "download_parallelism": 0,
        "ad_poll_interval_secs": 0,
        "auto_retry_interval_secs": 1,
        "allowed_extensions": [".MKV, mp4", "mkv"],
        "exclude_samples": true,
        "add_paused_default": true,
        "auto_retry_unavailable": true,
        "listen_addr": "127.0.0.1",
        "listen_port": 4000
    });
    let resp = send(
        &router,
        post_json("/api/ui/settings", Some(&cookie), &payload),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    assert_eq!(v["alldebrid_token_set"], true);
    assert_eq!(v["alldebrid_token_hint"], "••••••oken");
    assert_eq!(v["alldebrid_user"]["username"], "mockuser");
    assert_eq!(v["web_username"], "root");
    assert_eq!(v["web_password_set"], true);
    assert!(
        v["default_save_path"]
            .as_str()
            .unwrap()
            .ends_with("relative-downloads")
    );
    assert_eq!(v["categories"].as_array().unwrap().len(), 2);
    assert_eq!(v["categories"][0]["name"], "movies");
    assert_eq!(v["categories"][0]["save_path"], "");
    assert!(
        v["categories"][1]["save_path"]
            .as_str()
            .unwrap()
            .ends_with("relative/tv")
    );
    assert_eq!(v["max_concurrent_downloads"], 20);
    assert_eq!(v["download_parallelism"], 1);
    assert_eq!(v["ad_poll_interval_secs"], 1);
    assert_eq!(v["auto_retry_interval_secs"], 60);
    assert_eq!(v["allowed_extensions"], json!(["mkv", "mp4"]));
    assert_eq!(v["exclude_samples"], true);
    assert_eq!(v["add_paused_default"], true);
    assert_eq!(v["auto_retry_unavailable"], true);
    assert_eq!(v["listen_addr"], "127.0.0.1");
    assert_eq!(v["listen_port"], 4000);
    {
        let cfg = app.state.config.get().await;
        assert!(cfg.web_password.is_empty());
        assert!(cfg.verify_web_password(test_password()));
        assert_eq!(cfg.alldebrid_token, "new-token");
    }
    let persisted = crate::config::Config::load(&app.dir.child("config.json"));
    assert_eq!(persisted.alldebrid_token, "new-token");
    assert_eq!(persisted.listen_port, 4000);
    let logs = app.state.logs.lock().unwrap().clone();
    assert!(
        logs.iter()
            .any(|l| l.message.contains("Réglages mis à jour"))
    );
    assert!(
        logs.iter()
            .any(|l| l.message.contains("Jeton API AllDebrid mis à jour"))
    );

    // Suppression du jeton, mot de passe et valeurs ignorées
    let new_password = format!("{}-nouveau", test_password());
    let payload = json!({
        "clear_alldebrid_token": true,
        "web_password": new_password,
        "current_password": test_password(),
        "listen_addr": "   ",
        "listen_port": 0
    });
    let resp = send(
        &router,
        post_json("/api/ui/settings", Some(&cookie), &payload),
    )
    .await;
    let v = body_json(resp).await;
    assert_eq!(v["alldebrid_token_set"], false);
    assert_eq!(v["alldebrid_token_hint"], "");
    assert!(v["alldebrid_user"].is_null());
    assert_eq!(v["listen_addr"], "127.0.0.1");
    assert_eq!(v["listen_port"], 4000);
    {
        let cfg = app.state.config.get().await;
        assert!(cfg.alldebrid_token.is_empty());
        assert!(cfg.web_password.is_empty());
        assert!(cfg.verify_web_password(&new_password));
        assert!(!cfg.verify_web_password(test_password()));
    }
    let raw_config = std::fs::read_to_string(app.dir.child("config.json")).unwrap();
    assert!(!raw_config.contains(&new_password));
    assert!(raw_config.contains("$argon2"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changing_password_revokes_other_sessions_but_keeps_current() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let current_cookie = app.session_cookie().await;
    let other_cookie = app.session_cookie().await;
    assert_ne!(current_cookie, other_cookie);
    let new_password = format!("{}-nouveau", test_password());
    // Avant changement : les deux sessions sont valides.
    assert_eq!(
        send(&router, get_req("/api/ui/me", Some(&other_cookie)))
            .await
            .status(),
        StatusCode::OK
    );

    let resp = send(
        &router,
        post_json(
            "/api/ui/settings",
            Some(&current_cookie),
            &json!({"web_password": new_password, "current_password": test_password()}),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = body_json(resp).await;

    // La session courante reste valide, l'autre est révoquée.
    let resp = send(&router, get_req("/api/ui/me", Some(&current_cookie))).await;
    assert_eq!(body_json(resp).await["authenticated"], true);
    let resp = send(&router, get_req("/api/ui/me", Some(&other_cookie))).await;
    assert_eq!(body_json(resp).await["authenticated"], false);
    let logs = app.state.logs.lock().unwrap().clone();
    assert!(
        logs.iter()
            .any(|l| l.message.contains("sessions ont été révoquées"))
    );
    // Le nouveau mot de passe est exigé pour se connecter.
    let resp = send(
        &router,
        post_form(
            "/api/v2/auth/login",
            None,
            &[("username", "admin"), ("password", test_password())],
        ),
    )
    .await;
    assert_eq!(body_text(resp).await, "Fails.");
    let resp = send(
        &router,
        post_form(
            "/api/v2/auth/login",
            None,
            &[("username", "admin"), ("password", new_password.as_str())],
        ),
    )
    .await;
    assert_eq!(body_text(resp).await, "Ok.");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn password_change_requires_current_password_and_min_length() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = app.session_cookie().await;
    let new_password = format!("{}-nouveau", test_password());
    let wrong = format!("{}-faux", test_password());
    let short: String = "z".repeat(crate::config::MIN_PASSWORD_LEN - 1);

    let cases = [
        (json!({"web_password": new_password}), "mot de passe actuel"),
        (
            json!({"web_password": new_password, "current_password": wrong}),
            "Mot de passe actuel incorrect",
        ),
        (
            json!({"web_password": short, "current_password": test_password()}),
            "au moins",
        ),
    ];
    for (payload, expected) in cases {
        let resp = send(
            &router,
            post_json("/api/ui/settings", Some(&cookie), &payload),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{payload}");
        let v = body_json(resp).await;
        assert!(v["error"].as_str().unwrap().contains(expected), "{v}");
    }
    assert!(
        app.state
            .config
            .read(|c| c.verify_web_password(test_password()))
            .await
    );

    let resp = send(
        &router,
        post_json(
            "/api/ui/settings",
            Some(&cookie),
            &json!({"web_password": new_password, "current_password": test_password()}),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        app.state
            .config
            .read(|c| c.verify_web_password(&new_password))
            .await
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn credentials_managed_by_env_are_locked_in_settings() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = app.session_cookie().await;
    let resp = send(&router, get_req("/api/ui/settings", Some(&cookie))).await;
    assert_eq!(body_json(resp).await["credentials_managed_by_env"], false);

    app.state.config.set_credentials_locked(true);
    let resp = send(&router, get_req("/api/ui/settings", Some(&cookie))).await;
    assert_eq!(body_json(resp).await["credentials_managed_by_env"], true);

    let new_password = format!("{}-nouveau", test_password());
    for payload in [
        json!({"web_username": "root"}),
        json!({"web_password": new_password, "current_password": test_password()}),
    ] {
        let resp = send(
            &router,
            post_json("/api/ui/settings", Some(&cookie), &payload),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        let v = body_json(resp).await;
        assert!(v["error"].as_str().unwrap().contains("AD_ADMIN_USERNAME"));
    }
    let cfg = app.state.config.get().await;
    assert_eq!(cfg.web_username, "admin");
    assert!(cfg.verify_web_password(test_password()));

    // Le formulaire complet (identifiant inchangé, sans mot de passe) passe.
    let resp = send(
        &router,
        post_json(
            "/api/ui/settings",
            Some(&cookie),
            &json!({"web_username": "admin", "exclude_samples": true}),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await["exclude_samples"], true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_listen_addr_is_rejected_with_clear_error() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = app.session_cookie().await;
    let resp = send(
        &router,
        post_json(
            "/api/ui/settings",
            Some(&cookie),
            &json!({"listen_addr": "mon-serveur", "listen_port": 4000}),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let v = body_json(resp).await;
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .contains("Adresse d'écoute invalide")
    );
    let cfg = app.state.config.get().await;
    assert_eq!(cfg.listen_addr, "127.0.0.1");
    assert_eq!(cfg.listen_port, crate::config::DEFAULT_LISTEN_PORT);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_update_lowering_and_raising_download_limit_reconciles_torrents() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = app.session_cookie().await;
    let hashes: Vec<String> = (1..=4).map(|i| i.to_string().repeat(40)).collect();
    for (idx, hash) in hashes.iter().enumerate() {
        let mut t = torrent(hash, &format!("t{idx}"));
        t.state = crate::model::TorrentState::Queued;
        t.ad_ready = true;
        t.files_fetched = true;
        t.added_on = 10 + idx as i64;
        insert(&app, t).await;
    }

    // Abaissement de 2 (défaut) à 1 : les trois plus récents passent en pause
    // limite.
    let resp = send(
        &router,
        post_json(
            "/api/ui/settings",
            Some(&cookie),
            &json!({"max_concurrent_downloads": 1}),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    assert_eq!(v["max_concurrent_downloads"], 1);
    let first = app.state.torrents.get(&hashes[0]).await.unwrap();
    assert_eq!(first.state, crate::model::TorrentState::Queued);
    assert!(!first.paused_by_limit);
    for hash in &hashes[1..] {
        let t = app.state.torrents.get(hash).await.unwrap();
        assert_eq!(t.state, crate::model::TorrentState::Paused);
        assert!(t.paused_by_limit);
    }

    // Un autre réglage ne déclenche pas de réconciliation.
    let resp = send(
        &router,
        post_json(
            "/api/ui/settings",
            Some(&cookie),
            &json!({"exclude_samples": true}),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    for hash in &hashes[1..] {
        assert!(app.state.torrents.get(hash).await.unwrap().paused_by_limit);
    }

    // Relèvement à 3 : les deux plus anciens en pause limite reprennent, pas
    // le dernier.
    let resp = send(
        &router,
        post_json(
            "/api/ui/settings",
            Some(&cookie),
            &json!({"max_concurrent_downloads": 3}),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    assert_eq!(v["max_concurrent_downloads"], 3);
    for hash in &hashes[..3] {
        let t = app.state.torrents.get(hash).await.unwrap();
        assert_eq!(t.state, crate::model::TorrentState::Queued);
        assert!(!t.paused);
        assert!(!t.paused_by_limit);
    }
    assert!(
        app.state
            .torrents
            .get(&hashes[3])
            .await
            .unwrap()
            .paused_by_limit
    );

    // Nouvel abaissement à 1 : les torrents repris au-dessus de la nouvelle
    // limite sont repausés par la limite.
    let resp = send(
        &router,
        post_json(
            "/api/ui/settings",
            Some(&cookie),
            &json!({"max_concurrent_downloads": 1}),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let first = app.state.torrents.get(&hashes[0]).await.unwrap();
    assert_eq!(first.state, crate::model::TorrentState::Queued);
    assert!(!first.paused);
    for hash in &hashes[1..] {
        let t = app.state.torrents.get(hash).await.unwrap();
        assert_eq!(t.state, crate::model::TorrentState::Paused);
        assert!(t.paused);
        assert!(t.paused_by_limit);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_update_reports_failures_and_keeps_absent_fields() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let tv_dir = app.dir.child("tv").to_string_lossy().to_string();
    app.state.config.set_category("tv", &tv_dir).await.unwrap();
    let router = app.router();
    let cookie = app.session_cookie().await;

    // Champ absent = inchangé : une modification isolée ne touche pas aux
    // catégories créées entre-temps (ex. par Sonarr via createCategory).
    let resp = send(
        &router,
        post_json(
            "/api/ui/settings",
            Some(&cookie),
            &json!({"exclude_samples": true}),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    assert_eq!(v["exclude_samples"], true);
    assert_eq!(v["categories"][0]["name"], "tv");

    // Échec de persistance : 500 + message, configuration inchangée.
    break_config_persistence(&app);
    let resp = send(
        &router,
        post_json(
            "/api/ui/settings",
            Some(&cookie),
            &json!({"exclude_samples": false, "categories": []}),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let v = body_json(resp).await;
    assert_eq!(v["ok"], false);
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .contains("Sauvegarde de la configuration impossible")
    );
    let cfg = app.state.config.get().await;
    assert!(cfg.exclude_samples);
    assert!(cfg.categories.contains_key("tv"));
    let logs = app.state.logs.lock().unwrap().clone();
    assert!(
        logs.iter()
            .any(|l| l.level == "ERROR" && l.message.contains("Enregistrement des réglages"))
    );
    assert_eq!(
        logs.iter()
            .filter(|l| l.message.contains("Réglages mis à jour"))
            .count(),
        1,
        "l'échec n'est pas journalisé comme un succès"
    );
}
