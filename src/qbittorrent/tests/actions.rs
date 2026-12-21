use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn torrents_pause_resume_aliases_recheck_category_and_delete() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = login(&router).await;

    let hash = "a".repeat(40);
    let mut t = torrent(&hash, "pausable");
    t.state = TorrentState::Downloading;
    t.ad_ready = true;
    t.files_fetched = true;
    insert(&app, t).await;

    let resp = send(
        &router,
        post_form(
            "/api/v2/torrents/pause",
            Some(&cookie),
            &[("hashes", &hash)],
        ),
    )
    .await;
    assert_eq!(body_text(resp).await, "Ok.");
    let cur = app.state.torrents.get(&hash).await.unwrap();
    assert_eq!(cur.state, TorrentState::Paused);
    assert!(cur.paused);

    let resp = send(
        &router,
        post_form(
            "/api/v2/torrents/resume",
            Some(&cookie),
            &[("hashes", &hash)],
        ),
    )
    .await;
    assert_eq!(body_text(resp).await, "Ok.");
    assert_eq!(
        app.state.torrents.get(&hash).await.unwrap().state,
        TorrentState::Queued
    );

    let resp = send(
        &router,
        post_form("/api/v2/torrents/stop", Some(&cookie), &[("hashes", &hash)]),
    )
    .await;
    assert_eq!(body_text(resp).await, "Ok.");
    assert_eq!(
        app.state.torrents.get(&hash).await.unwrap().state,
        TorrentState::Paused
    );

    let resp = send(
        &router,
        post_form(
            "/api/v2/torrents/start",
            Some(&cookie),
            &[("hashes", &hash)],
        ),
    )
    .await;
    assert_eq!(body_text(resp).await, "Ok.");
    assert_eq!(
        app.state.torrents.get(&hash).await.unwrap().state,
        TorrentState::Queued
    );

    for ep in ["/api/v2/torrents/recheck", "/api/v2/torrents/reannounce"] {
        let resp = send(&router, post_empty(ep, Some(&cookie))).await;
        assert_eq!(body_text(resp).await, "Ok.");
    }

    app.state.config.set_category("anime", "").await.unwrap();
    let resp = send(
        &router,
        post_form(
            "/api/v2/torrents/setCategory",
            Some(&cookie),
            &[("hashes", &hash), ("category", "anime")],
        ),
    )
    .await;
    assert_eq!(body_text(resp).await, "Ok.");
    assert_eq!(
        app.state.torrents.get(&hash).await.unwrap().category,
        "anime"
    );

    // Suppression avec fichiers + magnet AllDebrid
    let save = app.dir.child("downloads");
    tokio::fs::create_dir_all(&save).await.unwrap();
    let f = save.join("episode.mkv");
    tokio::fs::write(&f, b"video").await.unwrap();
    let del_hash = "b".repeat(40);
    mock.with_inner(|s| {
        s.insert_magnet(42, &del_hash, "to-delete", 4, vec![]);
    });
    let mut td = torrent(&del_hash, "to-delete");
    td.state = TorrentState::Completed;
    td.alldebrid_id = Some(42);
    td.save_path = save.to_string_lossy().to_string();
    td.base_dir = save.to_string_lossy().to_string();
    td.content_path = f.to_string_lossy().to_string();
    td.files = vec![file("episode.mkv", 5, 5, FileStatus::Done, true)];
    insert(&app, td).await;

    let resp = send(
        &router,
        post_form(
            "/api/v2/torrents/delete",
            Some(&cookie),
            &[("hashes", &del_hash), ("deleteFiles", "true")],
        ),
    )
    .await;
    assert_eq!(body_text(resp).await, "Ok.");
    assert!(app.state.torrents.get(&del_hash).await.is_none());
    assert!(!f.exists());
    let mut deleted = false;
    for _ in 0..50 {
        if mock.with_inner(|s| s.deleted_ids.contains(&42)) {
            deleted = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(deleted);

    // Suppression sans fichiers
    let keep = save.join("keep.mkv");
    tokio::fs::write(&keep, b"keep").await.unwrap();
    let keep_hash = "c".repeat(40);
    let mut tk = torrent(&keep_hash, "keep");
    tk.save_path = save.to_string_lossy().to_string();
    tk.base_dir = save.to_string_lossy().to_string();
    tk.content_path = keep.to_string_lossy().to_string();
    tk.files = vec![file("keep.mkv", 4, 4, FileStatus::Done, true)];
    insert(&app, tk).await;
    let resp = send(
        &router,
        post_form(
            "/api/v2/torrents/delete",
            Some(&cookie),
            &[("hashes", &keep_hash), ("deleteFiles", "false")],
        ),
    )
    .await;
    assert_eq!(body_text(resp).await, "Ok.");
    assert!(keep.exists());

    let resp = send(
        &router,
        post_form("/api/v2/torrents/delete", Some(&cookie), &[]),
    )
    .await;
    assert_eq!(body_text(resp).await, "Ok.");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn categories_crud_persists_in_config() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = login(&router).await;

    let resp = send(
        &router,
        get_req("/api/v2/torrents/categories", Some(&cookie)),
    )
    .await;
    let cats = body_json(resp).await;
    // Pas de catégorie racine factice : qBittorrent n'en expose pas.
    assert_eq!(cats, json!({}));

    let tv_path = app.dir.child("tv").to_string_lossy().to_string();
    let resp = send(
        &router,
        post_form(
            "/api/v2/torrents/createCategory",
            Some(&cookie),
            &[("category", "tv"), ("savePath", &tv_path)],
        ),
    )
    .await;
    assert_eq!(body_text(resp).await, "Ok.");

    let resp = send(
        &router,
        get_req("/api/v2/torrents/categories", Some(&cookie)),
    )
    .await;
    let cats = body_json(resp).await;
    assert_eq!(cats["tv"]["name"], "tv");
    assert_eq!(cats["tv"]["savePath"], tv_path);

    let resp = send(
        &router,
        post_form(
            "/api/v2/torrents/createCategory",
            Some(&cookie),
            &[("category", "tv")],
        ),
    )
    .await;
    assert_eq!(body_text(resp).await, "Ok.");
    let resp = send(
        &router,
        post_form(
            "/api/v2/torrents/createCategory",
            Some(&cookie),
            &[("category", "  ")],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let new_path = app.dir.child("tv2").to_string_lossy().to_string();
    let resp = send(
        &router,
        post_form(
            "/api/v2/torrents/editCategory",
            Some(&cookie),
            &[("category", "tv"), ("savePath", &new_path)],
        ),
    )
    .await;
    assert_eq!(body_text(resp).await, "Ok.");
    assert_eq!(
        app.state.config.get().await.categories["tv"].save_path,
        new_path
    );

    // Crée aussi une seconde catégorie puis supprime les deux (séparateurs variés).
    let resp = send(
        &router,
        post_form(
            "/api/v2/torrents/createCategory",
            Some(&cookie),
            &[("category", "movies"), ("savePath", &new_path)],
        ),
    )
    .await;
    assert_eq!(body_text(resp).await, "Ok.");
    let resp = send(
        &router,
        post_form(
            "/api/v2/torrents/removeCategories",
            Some(&cookie),
            &[("categories", "tv\nmovies,other")],
        ),
    )
    .await;
    assert_eq!(body_text(resp).await, "Ok.");
    assert!(app.state.config.get().await.categories.is_empty());

    // La configuration a bien été sauvegardée sur disque.
    let loaded = crate::config::Config::load(&app.dir.child("config.json"));
    assert!(loaded.categories.is_empty());
}

/// Constat 1 : le `savePath` d'une catégorie sans dossier est le chemin
/// réellement utilisé (`default_save_path/<catégorie>`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn categories_expose_resolved_save_path() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = login(&router).await;

    let movies = app.dir.child("films").to_string_lossy().to_string();
    app.state.config.set_category("tv", "").await.unwrap();
    app.state
        .config
        .set_category("movies", &movies)
        .await
        .unwrap();
    let cfg = app.state.config.get().await;
    let tv_expected = cfg.resolve_save_path("tv", "");
    assert!(tv_expected.ends_with("/tv"));

    let cats = body_json(
        send(
            &router,
            get_req("/api/v2/torrents/categories", Some(&cookie)),
        )
        .await,
    )
    .await;
    assert_eq!(cats["tv"]["savePath"], tv_expected.as_str());
    assert_eq!(cats["movies"]["savePath"], movies.as_str());

    let sync =
        body_json(send(&router, get_req("/api/v2/sync/maindata", Some(&cookie))).await).await;
    assert_eq!(sync["categories"]["tv"]["savePath"], tv_expected.as_str());
    assert_eq!(sync["categories"]["movies"]["savePath"], movies.as_str());
}

/// Constat 2 : `addTags` / `removeTags` / `deleteTags` modifient réellement
/// les tags, visibles dans `tags`, `info` et `sync/maindata`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tags_routes_really_update_torrent_tags() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = login(&router).await;
    let h1 = "1".repeat(40);
    let h2 = "2".repeat(40);
    let mut t1 = torrent(&h1, "one");
    t1.tags = "sonarr".into();
    insert(&app, t1).await;
    insert(&app, torrent(&h2, "two")).await;
    let tags_of = |h: &str| {
        let state = app.state.clone();
        let h = h.to_string();
        async move { state.torrents.get(&h).await.unwrap().tags }
    };

    let resp = send(
        &router,
        post_form(
            "/api/v2/torrents/addTags",
            Some(&cookie),
            &[("hashes", &h1.to_uppercase()), ("tags", "a, b,sonarr")],
        ),
    )
    .await;
    assert_eq!(body_text(resp).await, "Ok.");
    assert_eq!(tags_of(&h1).await, "sonarr, a, b");
    assert_eq!(tags_of(&h2).await, "");

    let resp = send(
        &router,
        post_form(
            "/api/v2/torrents/addTags",
            Some(&cookie),
            &[("hashes", "all"), ("tags", "c")],
        ),
    )
    .await;
    assert_eq!(body_text(resp).await, "Ok.");
    assert_eq!(tags_of(&h2).await, "c");

    let resp = send(&router, get_req("/api/v2/torrents/tags", Some(&cookie))).await;
    assert_eq!(body_json(resp).await, json!(["a", "b", "c", "sonarr"]));
    let sync =
        body_json(send(&router, get_req("/api/v2/sync/maindata", Some(&cookie))).await).await;
    assert_eq!(sync["tags"], json!(["a", "b", "c", "sonarr"]));

    let resp = send(
        &router,
        post_form(
            "/api/v2/torrents/removeTags",
            Some(&cookie),
            &[("hashes", &h1), ("tags", "a")],
        ),
    )
    .await;
    assert_eq!(body_text(resp).await, "Ok.");
    assert_eq!(tags_of(&h1).await, "sonarr, b, c");

    let resp = send(
        &router,
        post_form(
            "/api/v2/torrents/deleteTags",
            Some(&cookie),
            &[("tags", "c")],
        ),
    )
    .await;
    assert_eq!(body_text(resp).await, "Ok.");
    assert_eq!(tags_of(&h1).await, "sonarr, b");
    assert_eq!(tags_of(&h2).await, "");

    // Sans liste de tags, `removeTags` retire tous les tags.
    let resp = send(
        &router,
        post_form(
            "/api/v2/torrents/removeTags",
            Some(&cookie),
            &[("hashes", &h1)],
        ),
    )
    .await;
    assert_eq!(body_text(resp).await, "Ok.");
    assert_eq!(tags_of(&h1).await, "");
    let resp = send(&router, get_req("/api/v2/torrents/tags", Some(&cookie))).await;
    assert_eq!(body_json(resp).await, json!([]));
}

/// Constat 3 : `setCategory` refuse une catégorie inconnue (409), accepte
/// `hashes=all` et les hashes en majuscules, et la chaîne vide retire la catégorie.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_category_validates_category_and_resolves_hashes() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = login(&router).await;
    let h1 = "a".repeat(40);
    let h2 = "b".repeat(40);
    insert(&app, torrent(&h1, "one")).await;
    insert(&app, torrent(&h2, "two")).await;
    let set = |hashes: String, category: &'static str| {
        let router = router.clone();
        let cookie = cookie.clone();
        async move {
            send(
                &router,
                post_form(
                    "/api/v2/torrents/setCategory",
                    Some(&cookie),
                    &[("hashes", &hashes), ("category", category)],
                ),
            )
            .await
        }
    };
    let category_of = |h: &str| {
        let state = app.state.clone();
        let h = h.to_string();
        async move { state.torrents.get(&h).await.unwrap().category }
    };

    let resp = set(h1.clone(), "missing").await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    assert_eq!(body_text(resp).await, "Incorrect category name");
    assert_eq!(category_of(&h1).await, "");

    app.state.config.set_category("tv", "").await.unwrap();
    let resp = set(h1.to_uppercase(), "tv").await;
    assert_eq!(body_text(resp).await, "Ok.");
    assert_eq!(category_of(&h1).await, "tv");

    let resp = set("all".into(), "tv").await;
    assert_eq!(body_text(resp).await, "Ok.");
    assert_eq!(category_of(&h2).await, "tv");

    let resp = set("all".into(), "").await;
    assert_eq!(body_text(resp).await, "Ok.");
    assert_eq!(category_of(&h1).await, "");
    assert_eq!(category_of(&h2).await, "");
}
