use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transfer_info_and_sync_maindata() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = login(&router).await;

    let mut t1 = torrent(&"1".repeat(40), "one");
    t1.state = TorrentState::Downloading;
    t1.dlspeed = 500;
    t1.downloaded = 1500;
    insert(&app, t1).await;

    let mut t2 = torrent(&"2".repeat(40), "two");
    t2.state = TorrentState::Downloading;
    t2.dlspeed = 200;
    t2.downloaded = 300;
    insert(&app, t2).await;

    let mut t3 = torrent(&"3".repeat(40), "three");
    t3.state = TorrentState::Completed;
    t3.downloaded = 9999;
    insert(&app, t3).await;

    let resp = send(&router, get_req("/api/v2/transfer/info", Some(&cookie))).await;
    let info = body_json(resp).await;
    assert_eq!(info["dl_info_speed"], 700);
    // Volume cumulé sur tous les torrents, terminés compris.
    assert_eq!(info["dl_info_data"], 1500 + 300 + 9999);
    assert_eq!(info["up_info_speed"], 0);
    assert_eq!(info["connection_status"], "connected");
    assert_eq!(info["queueing"], true);

    let rid = app.state.torrents.revision();
    let resp = send(&router, get_req("/api/v2/sync/maindata", Some(&cookie))).await;
    let sync = body_json(resp).await;
    assert_eq!(sync["rid"], rid);
    assert_eq!(sync["full_update"], true);
    assert_eq!(sync["torrents"]["1".repeat(40).as_str()]["name"], "one");
    assert_eq!(sync["torrents"].as_object().unwrap().len(), 3);
    assert!(sync["categories"].is_object());
    assert!(sync["tags"].is_array());
    assert_eq!(sync["server_state"]["dl_info_speed"], 700);

    // rid identique : réponse légère sans full_update.
    let resp = send(
        &router,
        get_req(&format!("/api/v2/sync/maindata?rid={rid}"), Some(&cookie)),
    )
    .await;
    let sync = body_json(resp).await;
    assert_eq!(sync["rid"], rid);
    assert!(sync.get("full_update").is_none());

    // rid différent : mise à jour complète.
    let resp = send(
        &router,
        get_req(
            &format!("/api/v2/sync/maindata?rid={}", rid - 1),
            Some(&cookie),
        ),
    )
    .await;
    let sync = body_json(resp).await;
    assert_eq!(sync["full_update"], true);
}

/// Option « signaler l'échec aux *arr » : un torrent en échec définitif
/// disparaît de l'API qBittorrent (nouvelle révision), reste dans le
/// registre, et réapparaît après une relance depuis l'interface.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn definitive_failures_are_hidden_from_arr_when_enabled() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = login(&router).await;

    let dead = "d".repeat(40);
    let alive = "a".repeat(40);
    mock.with_inner(|s| {
        s.insert_magnet(900, &dead, "dead", 15, vec![]);
    });
    let mut t = torrent(&dead, "dead");
    t.alldebrid_id = Some(900);
    t.state = TorrentState::Error;
    t.availability = Availability::Unavailable;
    t.error = Some("Introuvable".into());
    insert(&app, t).await;
    let mut t = torrent(&alive, "alive");
    t.state = TorrentState::Downloading;
    insert(&app, t).await;

    let info = || async {
        let resp = send(&router, get_req("/api/v2/torrents/info", Some(&cookie))).await;
        let list = body_json(resp).await;
        let mut hashes: Vec<String> = list
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["hash"].as_str().unwrap().to_string())
            .collect();
        hashes.sort();
        hashes
    };
    let status = |ep: &'static str| {
        let router = router.clone();
        let cookie = cookie.clone();
        let dead = dead.clone();
        async move {
            send(
                &router,
                get_req(&format!("/api/v2/torrents/{ep}?hash={dead}"), Some(&cookie)),
            )
            .await
            .status()
        }
    };

    // Option inactive (défaut) : le torrent en erreur reste visible.
    crate::manager::sync_arr_failure_reports(&app.state).await;
    assert_eq!(info().await, vec![alive.clone(), dead.clone()]);
    for ep in ["properties", "files", "trackers"] {
        assert_eq!(status(ep).await, StatusCode::OK, "{ep}");
    }

    // Option active (sans relance automatique : échec définitif immédiat).
    let rid = app.state.torrents.revision();
    crate::test_support::patch_config(
        &app.state,
        ConfigPatch {
            report_failures_to_arr: Some(true),
            ..Default::default()
        },
    )
    .await;
    crate::manager::sync_arr_failure_reports(&app.state).await;
    assert_ne!(app.state.torrents.revision(), rid);
    assert!(
        app.state
            .torrents
            .get(&dead)
            .await
            .unwrap()
            .arr_failure_reported
    );
    assert_eq!(info().await, vec![alive.clone()]);
    for ep in ["properties", "files", "trackers"] {
        assert_eq!(status(ep).await, StatusCode::NOT_FOUND, "{ep}");
    }
    let resp = send(
        &router,
        get_req(&format!("/api/v2/sync/maindata?rid={rid}"), Some(&cookie)),
    )
    .await;
    let sync = body_json(resp).await;
    assert_eq!(sync["full_update"], true);
    let map = sync["torrents"].as_object().unwrap();
    assert!(map.contains_key(&alive));
    assert!(!map.contains_key(&dead));

    // Journal : une seule fois.
    crate::manager::sync_arr_failure_reports(&app.state).await;
    let logged = app
        .state
        .logs
        .lock()
        .unwrap()
        .iter()
        .filter(|l| l.level == "INFO" && l.message.contains("signalé aux *arr"))
        .count();
    assert_eq!(logged, 1);

    // `hashes=all` ignore le torrent masqué (la pause le ferait réapparaître).
    let resp = send(
        &router,
        post_form(
            "/api/v2/torrents/pause",
            Some(&cookie),
            &[("hashes", "all")],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(!app.state.torrents.get(&dead).await.unwrap().paused);
    assert!(app.state.torrents.get(&alive).await.unwrap().paused);

    // Relance depuis l'interface : il n'est plus en échec définitif.
    ops::retry_torrent(&app.state, &dead).await.unwrap();
    assert_eq!(
        app.state.torrents.get(&dead).await.unwrap().state,
        TorrentState::Fetching
    );
    let rid = app.state.torrents.revision();
    crate::manager::sync_arr_failure_reports(&app.state).await;
    assert_ne!(app.state.torrents.revision(), rid);
    assert!(
        !app.state
            .torrents
            .get(&dead)
            .await
            .unwrap()
            .arr_failure_reported
    );
    assert_eq!(info().await, vec![alive.clone(), dead.clone()]);
    assert_eq!(status("properties").await, StatusCode::OK);

    // De nouveau masqué : une suppression explicite reste appliquée.
    app.state
        .torrents
        .edit(&dead, |t| {
            t.state = TorrentState::Error;
            t.availability = Availability::Unavailable;
        })
        .await;
    assert_eq!(info().await, vec![alive.clone()]);
    let resp = send(
        &router,
        post_form(
            "/api/v2/torrents/delete",
            Some(&cookie),
            &[("hashes", &dead)],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(app.state.torrents.get(&dead).await.is_none());
}

/// Non-régression : la progression d'un téléchargement (mutation déférée,
/// sans action utilisateur) doit changer le `rid` de `sync/maindata`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sync_maindata_reports_download_progress_and_category_changes() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = login(&router).await;

    let hash = "7".repeat(40);
    let mut t = torrent(&hash, "seven");
    t.state = TorrentState::Downloading;
    t.files = vec![file("a.mkv", 1000, 0, FileStatus::Downloading, true)];
    insert(&app, t).await;

    let maindata = |rid: u64| {
        let router = router.clone();
        let cookie = cookie.clone();
        async move {
            let uri = format!("/api/v2/sync/maindata?rid={rid}");
            body_json(send(&router, get_req(&uri, Some(&cookie))).await).await
        }
    };
    let rid = body_json(send(&router, get_req("/api/v2/sync/maindata", Some(&cookie))).await).await
        ["rid"]
        .as_u64()
        .unwrap();
    assert!(maindata(rid).await.get("torrents").is_none());

    // Progression d'un fichier, comme le fait la tâche de téléchargement.
    let h = app.state.torrents.handle(&hash).await.unwrap();
    app.state
        .torrents
        .update_deferred(&h, |t| t.record_file_progress(0, 400))
        .await
        .unwrap();
    let sync = maindata(rid).await;
    let new_rid = sync["rid"].as_u64().unwrap();
    assert_ne!(new_rid, rid);
    assert_eq!(sync["full_update"], true);
    assert_eq!(sync["torrents"][hash.as_str()]["downloaded"], 400);

    // Vitesses recalculées par le gestionnaire (`update_all`).
    app.state
        .torrents
        .update_all(|t| {
            t.dlspeed = 123;
            true
        })
        .await;
    let sync = maindata(new_rid).await;
    assert_eq!(sync["torrents"][hash.as_str()]["dlspeed"], 123);
    let rid = sync["rid"].as_u64().unwrap();

    // Catégorie créée : présente dans la réponse, donc nouvelle révision.
    let resp = send(
        &router,
        post_form(
            "/api/v2/torrents/createCategory",
            Some(&cookie),
            &[("category", "docs"), ("savePath", "/downloads/docs")],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let sync = maindata(rid).await;
    assert_ne!(sync["rid"].as_u64().unwrap(), rid);
    assert!(sync["categories"]["docs"].is_object());
}

/// Constat 2 : routes appelées par les *arr, sans 404 ni succès trompeur.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arr_routes_answer_without_misleading_success() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = login(&router).await;
    let hash = "e".repeat(40);
    let mut t = torrent(&hash, "arr");
    t.save_path = "/dl".into();
    insert(&app, t).await;

    let post = |path: &'static str, form: Vec<(&'static str, String)>| {
        let router = router.clone();
        let cookie = cookie.clone();
        async move {
            let form: Vec<(&str, &str)> = form.iter().map(|(k, v)| (*k, v.as_str())).collect();
            send(&router, post_form(path, Some(&cookie), &form)).await
        }
    };
    let hashes = || ("hashes", hash.clone());

    for path in [
        "/api/v2/torrents/topPrio",
        "/api/v2/torrents/bottomPrio",
        "/api/v2/torrents/increasePrio",
        "/api/v2/torrents/decreasePrio",
    ] {
        let resp = post(path, vec![hashes()]).await;
        assert_eq!(resp.status(), StatusCode::CONFLICT, "route {path}");
    }
    for (path, key) in [
        ("/api/v2/torrents/setForceStart", "value"),
        ("/api/v2/torrents/setSuperSeeding", "value"),
        ("/api/v2/torrents/setAutoManagement", "enable"),
    ] {
        let resp = post(path, vec![hashes(), (key, "false".into())]).await;
        assert_eq!(resp.status(), StatusCode::OK, "route {path} false");
        assert_eq!(body_text(resp).await, "Ok.");
        let resp = post(path, vec![hashes(), (key, "true".into())]).await;
        assert_eq!(resp.status(), StatusCode::CONFLICT, "route {path} true");
    }
    let resp = post(
        "/api/v2/torrents/setShareLimits",
        vec![
            hashes(),
            ("ratioLimit", "1".into()),
            ("seedingTimeLimit", "-1".into()),
        ],
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = post(
        "/api/v2/torrents/setLocation",
        vec![hashes(), ("location", "/elsewhere".into())],
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    assert_eq!(
        app.state.torrents.get(&hash).await.unwrap().save_path,
        "/dl"
    );
    let resp = post(
        "/api/v2/torrents/setLocation",
        vec![hashes(), ("location", " ".into())],
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let resp = post("/api/v2/torrents/createTags", vec![("tags", "x".into())]).await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
}
