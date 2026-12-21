use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn statistics_returns_history_and_bucketed_samples() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = app.session_cookie().await;

    let mut done = torrent(&"a".repeat(40), "finished");
    done.state = TorrentState::Completed;
    done.category = "tv".into();
    done.size = 4096;
    done.added_on = now() - 600;
    done.ready_on = Some(now() - 300);
    done.completion_on = Some(now() - 60);
    app.state.stats.record_completion(&done).await;
    // Idempotent : la même complétion n'est comptée qu'une fois.
    app.state.stats.record_completion(&done).await;
    // Un torrent non terminé n'entre pas dans l'historique.
    app.state
        .stats
        .record_completion(&torrent(&"b".repeat(40), "pending"))
        .await;
    app.state.record_stats_sample().await;

    let resp = send(
        &router,
        get_req("/api/ui/statistics?range=86400", Some(&cookie)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    assert_eq!(v["range"], 86400);
    assert_eq!(v["bucket"], 120);
    let history = v["history"].as_array().unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0]["name"], "finished");
    assert_eq!(history[0]["category"], "tv");
    assert_eq!(history[0]["size"], 4096);
    assert!(history[0]["ready_on"].as_i64().is_some());
    assert_eq!(v["totals"]["count"], 1);
    assert_eq!(v["totals"]["bytes"], 4096);
    let samples = v["samples"].as_array().unwrap();
    assert_eq!(samples.len(), 1);
    assert!(samples[0]["speed_max"].as_u64().is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn report_failures_settings_and_dashboard_flag() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = app.session_cookie().await;

    let resp = send(&router, get_req("/api/ui/settings", Some(&cookie))).await;
    let v = body_json(resp).await;
    assert_eq!(v["report_failures_to_arr"], false);
    assert_eq!(v["report_failure_after"], 3);

    let mut dead = torrent(&"d".repeat(40), "dead");
    dead.state = TorrentState::Error;
    dead.availability = Availability::Unavailable;
    app.state.torrents.insert(dead).await;
    let flag = || async {
        let resp = send(&router, get_req("/api/ui/dashboard", Some(&cookie))).await;
        body_json(resp).await["torrents"][0]["reported_to_arr"].clone()
    };
    assert_eq!(flag().await, false);

    // Bornes : 0 → 1 ; au-delà du plafond de relances → plafond.
    let rid = app.state.torrents.revision();
    let resp = send(
        &router,
        post_json(
            "/api/ui/settings",
            Some(&cookie),
            &json!({"report_failures_to_arr": true, "report_failure_after": 0}),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    assert_eq!(v["report_failures_to_arr"], true);
    assert_eq!(v["report_failure_after"], 1);
    // Changement de visibilité côté qBittorrent : nouvelle révision.
    assert_ne!(app.state.torrents.revision(), rid);
    // Relance automatique désactivée : échec définitif immédiat.
    assert_eq!(flag().await, true);

    let resp = send(
        &router,
        post_json(
            "/api/ui/settings",
            Some(&cookie),
            &json!({"report_failure_after": 999, "auto_retry_unavailable": true}),
        ),
    )
    .await;
    let v = body_json(resp).await;
    assert_eq!(v["report_failure_after"], crate::model::MAX_AUTO_RETRIES);
    // Relance automatique active, aucune relance encore tentée : visible.
    assert_eq!(flag().await, false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dashboard_overview_counts_stages_and_sorting() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = app.session_cookie().await;

    // Tableau de bord vide
    let resp = send(&router, get_req("/api/ui/dashboard", Some(&cookie))).await;
    let v = body_json(resp).await;
    assert_eq!(v["overview"]["total"], 0);
    assert_eq!(v["overview"]["active"], 0);
    assert_eq!(v["overview"]["ad_configured"], true);
    assert!(v["overview"]["ad_user"].is_null());
    assert_eq!(v["overview"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        v["overview"]["default_save_path"],
        app.state.config.get().await.default_save_path.as_str()
    );
    assert!(v["overview"]["free_space"].as_u64().is_some());
    assert!(v["overview"]["total_space"].as_u64().is_some());
    assert_eq!(v["torrents"].as_array().unwrap().len(), 0);

    // Torrents de tous états
    let h = |c: char| c.to_string().repeat(40);

    let mut fetching = torrent(&h('1'), "fetching");
    fetching.state = TorrentState::Fetching;
    fetching.availability = Availability::DebridDownloading;
    fetching.alldebrid_id = Some(100);
    fetching.ad_status = "Downloading".into();
    fetching.ad_downloaded = 50;
    fetching.total_size = 100;
    fetching.seeders = Some(7);
    fetching.added_on = 100;

    let mut downloading = torrent(&h('2'), "downloading");
    downloading.state = TorrentState::Downloading;
    downloading.availability = Availability::Available;
    downloading.size = 1000;
    downloading.total_size = 1000;
    downloading.downloaded = 600;
    downloading.dlspeed = 300;
    downloading.added_on = 200;
    downloading.files = vec![
        TorrentFile {
            name: "a".into(),
            rel_path: "a".into(),
            size: 600,
            selected: true,
            downloaded: 600,
            status: FileStatus::Done,
            link: "l".into(),
            link_via: "alldebrid".into(),
            error: None,
        },
        TorrentFile {
            name: "b".into(),
            rel_path: "b".into(),
            size: 400,
            selected: true,
            downloaded: 0,
            status: FileStatus::Downloading,
            link: "l".into(),
            link_via: "alldebrid".into(),
            error: None,
        },
        TorrentFile {
            name: "c".into(),
            rel_path: "c".into(),
            size: 10,
            selected: false,
            downloaded: 0,
            status: FileStatus::Skipped,
            link: "l".into(),
            link_via: "alldebrid".into(),
            error: None,
        },
    ];

    let mut queued = torrent(&h('3'), "queued");
    queued.state = TorrentState::Queued;
    queued.ad_ready = true;
    queued.files_fetched = true;
    queued.added_on = 300;

    let mut paused = torrent(&h('4'), "paused");
    paused.state = TorrentState::Paused;
    paused.paused = true;
    paused.added_on = 400;

    let mut completed = torrent(&h('5'), "completed");
    completed.state = TorrentState::Completed;
    completed.availability = Availability::Available;
    completed.size = 500;
    completed.downloaded = 500;
    completed.added_on = 500;

    let mut unavailable = torrent(&h('6'), "unavailable");
    unavailable.state = TorrentState::Error;
    unavailable.availability = Availability::Unavailable;
    unavailable.error = Some("no peer".into());
    unavailable.added_on = 600;

    let mut errored = torrent(&h('7'), "errored");
    errored.state = TorrentState::Error;
    errored.availability = Availability::Error;
    errored.error = Some("boom".into());
    errored.added_on = 700;

    for t in [
        fetching,
        downloading,
        queued,
        paused,
        completed,
        unavailable,
        errored,
    ] {
        insert(&app, t).await;
    }
    app.state.ad_account.set_user(Ok(AdUserInfo {
        username: "mockuser".into(),
        email: "mock@example.com".into(),
        is_premium: true,
        is_trial: false,
        premium_until: 1_999_999_999,
        fidelity_points: 42,
    }));

    let resp = send(&router, get_req("/api/ui/dashboard", Some(&cookie))).await;
    let v = body_json(resp).await;
    let ov = &v["overview"];
    assert_eq!(ov["total"], 7);
    assert_eq!(ov["active"], 2);
    assert_eq!(ov["downloading"], 1);
    assert_eq!(ov["fetching"], 1);
    assert_eq!(ov["queued"], 1);
    assert_eq!(ov["paused"], 1);
    assert_eq!(ov["completed"], 1);
    assert_eq!(ov["unavailable"], 1);
    assert_eq!(ov["errored"], 1);
    assert_eq!(ov["dl_speed"], 300);
    assert_eq!(ov["downloaded"], 600 + 500);
    assert_eq!(ov["ad_user"]["username"], "mockuser");
    assert_eq!(ov["ad_user"]["is_premium"], true);
    assert!(ov["ad_user_error"].is_null());

    let list = v["torrents"].as_array().unwrap();
    assert_eq!(list.len(), 7);
    // Tri added_on décroissant
    assert_eq!(list[0]["name"], "errored");
    assert_eq!(list[6]["name"], "fetching");

    let find = |name: &str| -> &Value { list.iter().find(|t| t["name"] == name).unwrap() };

    let f = find("fetching");
    assert_eq!(f["stage"], "AllDebrid : Downloading · 7 pair(s) · 50%");
    assert_eq!(f["qbit_state"], "downloading");
    assert_eq!(f["phase"], "cloud");
    assert!((f["cloud_progress"].as_f64().unwrap() - 0.5).abs() < 1e-9);
    assert_eq!(f["extracting"], false);
    assert!(f["eta_seconds"].is_null());
    assert!(f["age_seconds"].as_i64().unwrap() >= 0);

    let d = find("downloading");
    assert!((d["progress"].as_f64().unwrap() - 0.6).abs() < 1e-9);
    assert_eq!(d["eta_seconds"], 1);
    assert_eq!(d["qbit_state"], "downloading");
    assert_eq!(d["files_done"], 1);
    assert_eq!(d["files_total"], 2);
    assert_eq!(d["stage"], "Téléchargement des fichiers…");
    assert_eq!(d["phase"], "local");
    assert_eq!(d["cloud_progress"], 1.0);
    assert_eq!(find("queued")["phase"], "waiting");
    assert_eq!(find("paused")["phase"], "paused");
    assert_eq!(find("completed")["phase"], "done");
    assert_eq!(find("unavailable")["phase"], "problem");
    assert_eq!(find("errored")["phase"], "problem");

    assert_eq!(
        find("queued")["stage"],
        "En attente d'un créneau de téléchargement"
    );
    assert_eq!(find("paused")["stage"], "En pause");
    assert_eq!(find("completed")["stage"], "Terminé");
    assert_eq!(find("completed")["progress"], 1.0);
    assert_eq!(find("completed")["qbit_state"], "pausedUP");
    assert_eq!(find("unavailable")["stage"], "Indisponible");
    assert_eq!(find("errored")["stage"], "Erreur");
    assert_eq!(find("errored")["qbit_state"], "error");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn statistics_exposes_period_totals_and_downloading_samples() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = app.session_cookie().await;

    let mut old = torrent(&"c".repeat(40), "old");
    old.state = TorrentState::Completed;
    old.size = 10;
    old.completion_on = Some(now() - 10 * 86_400);
    app.state.stats.record_completion(&old).await;
    let mut recent = torrent(&"d".repeat(40), "recent");
    recent.state = TorrentState::Completed;
    recent.size = 20;
    recent.completion_on = Some(now() - 60);
    app.state.stats.record_completion(&recent).await;

    let mut dl = torrent(&"e".repeat(40), "dl");
    dl.state = TorrentState::Downloading;
    insert(&app, dl).await;
    let mut q = torrent(&"f".repeat(40), "queued");
    q.state = TorrentState::Queued;
    insert(&app, q).await;
    app.state.record_stats_sample().await;

    let resp = send(
        &router,
        get_req("/api/ui/statistics?range=86400", Some(&cookie)),
    )
    .await;
    let v = body_json(resp).await;
    assert_eq!(v["period"]["count"], 1);
    assert_eq!(v["period"]["bytes"], 20);
    assert_eq!(v["period"]["truncated"], false);
    assert_eq!(v["totals"]["count"], 2);
    let s = &v["samples"][0];
    assert_eq!(s["downloading"], 1);
    assert_eq!(s["queued"], 1);
    assert_eq!(s["active"], 1, "la file n'est pas comptée comme active");
}
