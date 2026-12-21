use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn torrents_add_multipart_magnets_file_and_errors() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = login(&router).await;
    let dest = app.dir.child("downloads/dest");
    let dest_str = dest.to_string_lossy().to_string();

    let ready = format!("magnet:?xt=urn:btih:{}&dn=ready-mp", "1".repeat(40));
    let slow = format!("magnet:?xt=urn:btih:{}&dn=slow-mp", "2".repeat(40));
    let urls = format!("{ready}\n{slow}\n");
    let resp = send(
        &router,
        post_multipart(
            "/api/v2/torrents/add",
            Some(&cookie),
            "boundary123",
            &[
                ("urls", None, urls.as_bytes()),
                ("category", None, b"tv"),
                ("tags", None, b"sonarr, auto"),
                ("savepath", None, dest_str.as_bytes()),
                ("paused", None, b"true"),
            ],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_text(resp).await, "Ok.");
    {
        assert_eq!(app.state.torrents.list().await.len(), 2);
        let t = app.state.torrents.get(&"1".repeat(40)).await.unwrap();
        assert!(t.paused);
        assert_eq!(t.state, TorrentState::Paused);
        assert_eq!(t.category, "tv");
        assert_eq!(t.tags, "sonarr, auto");
        assert_eq!(t.save_path, dest_str);
        let s = app.state.torrents.get(&"2".repeat(40)).await.unwrap();
        assert!(!s.ad_ready);
    }

    // Fichier .torrent via multipart
    let resp = send(
        &router,
        post_multipart(
            "/api/v2/torrents/add",
            Some(&cookie),
            "boundary456",
            &[
                ("torrents", Some("fake.torrent"), b"torrent-bytes-here"),
                ("category", None, b"movies"),
                ("stopped", None, b"false"),
            ],
        ),
    )
    .await;
    assert_eq!(body_text(resp).await, "Ok.");
    let has_file = app
        .state
        .torrents
        .read(|mut ts| ts.any(|t| t.name == "file-torrent" && t.category == "movies"))
        .await;
    assert!(has_file);
    assert_eq!(mock.with_inner(|s| s.file_upload_count), 1);
    assert!(mock.with_inner(|s| s.file_upload_bodies[0].len()) > 10);

    // Erreurs : aucun champ, magnet invalide, erreur AllDebrid
    let resp = send(
        &router,
        post_multipart("/api/v2/torrents/add", Some(&cookie), "b1", &[]),
    )
    .await;
    assert_eq!(body_text(resp).await, "Fails.");

    let resp = send(
        &router,
        post_multipart(
            "/api/v2/torrents/add",
            Some(&cookie),
            "b2",
            &[("urls", None, b"not-a-magnet")],
        ),
    )
    .await;
    assert_eq!(body_text(resp).await, "Fails.");

    // Limite AllDebrid atteinte : le torrent est accepté et mis en pause
    // en attendant qu'un créneau se libère.
    mock.with_inner(|s| {
        s.upload_error = Some(("MAGNET_TOO_MANY_ACTIVE".into(), "too many".into()));
    });
    let resp = send(
        &router,
        post_multipart(
            "/api/v2/torrents/add",
            Some(&cookie),
            "b3",
            &[(
                "urls",
                None,
                format!("magnet:?xt=urn:btih:{}&dn=other", "3".repeat(40)).as_bytes(),
            )],
        ),
    )
    .await;
    assert_eq!(body_text(resp).await, "Ok.");
    let other = app.state.torrents.get(&"3".repeat(40)).await.unwrap();
    assert!(other.ad_upload_pending);
    assert!(other.paused);
    assert_eq!(other.state, TorrentState::Paused);
    assert!(other.error.is_none());

    // Autre erreur AllDebrid : toujours refusée.
    mock.with_inner(|s| {
        s.upload_error = Some(("MAGNET_MUST_BE_PREMIUM".into(), "premium".into()));
    });
    let resp = send(
        &router,
        post_multipart(
            "/api/v2/torrents/add",
            Some(&cookie),
            "b4",
            &[(
                "urls",
                None,
                format!("magnet:?xt=urn:btih:{}&dn=premium", "4".repeat(40)).as_bytes(),
            )],
        ),
    )
    .await;
    assert_eq!(body_text(resp).await, "Fails.");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn torrents_add_accepts_sonarr_form_when_multipart_boundary_is_missing() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = login(&router).await;

    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/api/v2/torrents/add")
        .header("cookie", cookie)
        .header("content-type", "multipart/form-data")
        .body(axum::body::Body::from(format!(
            "urls=magnet%3A%3Fxt%3Durn%3Abtih%3A{}%26dn%3Dsonarr",
            "1".repeat(40)
        )))
        .unwrap();
    let resp = send(&router, req).await;

    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_text(resp).await, "Ok.");
    assert!(app.state.torrents.get(&"1".repeat(40)).await.is_some());
    let logs = app.state.logs.lock().unwrap();
    assert!(logs.iter().any(|entry| {
        entry
            .message
            .contains("boundary multipart absente, repli vers formulaire URL-encodé")
    }));
}

/// Constat 4 : une catégorie inconnue à l'ajout est créée (chemin vide).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn torrents_add_creates_unknown_category() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = login(&router).await;
    let rev = app.state.torrents.revision();

    let magnet = format!("magnet:?xt=urn:btih:{}&dn=newcat", "5".repeat(40));
    let resp = send(
        &router,
        post_form(
            "/api/v2/torrents/add",
            Some(&cookie),
            &[("urls", &magnet), ("category", "anime")],
        ),
    )
    .await;
    assert_eq!(body_text(resp).await, "Ok.");
    let cfg = app.state.config.get().await;
    assert_eq!(cfg.categories["anime"].save_path, "");
    assert_ne!(app.state.torrents.revision(), rev);
    let t = app.state.torrents.get(&"5".repeat(40)).await.unwrap();
    assert_eq!(t.category, "anime");
    assert_eq!(t.save_path, cfg.category_save_path("anime"));

    let cats = body_json(
        send(
            &router,
            get_req("/api/v2/torrents/categories", Some(&cookie)),
        )
        .await,
    )
    .await;
    assert_eq!(cats["anime"]["savePath"], t.save_path.as_str());
}
