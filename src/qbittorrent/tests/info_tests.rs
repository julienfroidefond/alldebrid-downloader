use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn torrents_info_serialization_filters_sort_and_pagination() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = login(&router).await;

    let h = |c: char| c.to_string().repeat(40);
    let mut alpha = torrent(&h('1'), "Alpha");
    alpha.state = TorrentState::Downloading;
    alpha.ad_ready = true;
    alpha.files_fetched = true;
    alpha.availability = Availability::Available;
    alpha.size = 1000;
    alpha.total_size = 1000;
    alpha.downloaded = 250;
    alpha.dlspeed = 100;
    alpha.added_on = 100;
    alpha.category = "tv".into();
    alpha.tags = "sonarr, auto".into();
    alpha.tracker = "udp://tracker.example:80".into();
    alpha.magnet = Some("magnet:?xt=urn:btih:111".into());
    alpha.save_path = "/dl/tv".into();
    alpha.content_path = "/dl/tv/Alpha.mkv".into();
    alpha.seeders = Some(5);
    alpha.files = vec![
        file("Alpha.mkv", 1000, 250, FileStatus::Downloading, true),
        file("notes.txt", 10, 0, FileStatus::Skipped, false),
    ];
    insert(&app, alpha).await;

    let mut beta = torrent(&h('2'), "Beta");
    beta.state = TorrentState::Fetching;
    beta.ad_ready = false;
    beta.availability = Availability::DebridDownloading;
    beta.size = 2000;
    beta.total_size = 2000;
    beta.added_on = 200;
    beta.category = "tv".into();
    beta.tags = "sonarr".into();
    beta.seeders = Some(3);
    beta.ad_status = "Downloading".into();
    insert(&app, beta).await;

    let mut gamma = torrent(&h('3'), "Gamma");
    gamma.state = TorrentState::Queued;
    gamma.ad_ready = true;
    gamma.files_fetched = true;
    gamma.size = 3000;
    gamma.added_on = 300;
    gamma.category = "movies".into();
    insert(&app, gamma).await;

    let mut delta = torrent(&h('4'), "Delta");
    delta.state = TorrentState::Completed;
    delta.availability = Availability::Available;
    delta.size = 4000;
    delta.total_size = 4000;
    delta.downloaded = 4000;
    delta.added_on = 400;
    delta.completion_on = Some(450);
    delta.category = "tv".into();
    insert(&app, delta).await;

    let mut epsilon = torrent(&h('5'), "Epsilon");
    epsilon.state = TorrentState::Paused;
    epsilon.paused = true;
    epsilon.size = 5000;
    epsilon.downloaded = 100;
    epsilon.added_on = 500;
    epsilon.category = "movies".into();
    insert(&app, epsilon).await;

    let mut zeta = torrent(&h('6'), "Zeta");
    zeta.state = TorrentState::Error;
    zeta.availability = Availability::Unavailable;
    zeta.error = Some("no peer".into());
    zeta.added_on = 600;
    zeta.category = "tv".into();
    insert(&app, zeta).await;

    let mut eta = torrent(&h('7'), "Eta");
    eta.state = TorrentState::Error;
    eta.availability = Availability::Error;
    eta.added_on = 700;
    insert(&app, eta).await;

    // Tous les torrents, tri par défaut : added_on décroissant.
    let resp = send(&router, get_req("/api/v2/torrents/info", Some(&cookie))).await;
    let all = body_json(resp).await;
    assert_eq!(all.as_array().unwrap().len(), 7);
    assert_eq!(all[0]["name"], "Eta");

    let a = find(&all, &h('1'));
    assert_eq!(a["state"], "downloading");
    assert_eq!(a["progress"], 0.25);
    assert_eq!(a["size"], 1000);
    assert_eq!(a["downloaded"], 250);
    assert_eq!(a["amount_left"], 750);
    assert_eq!(a["dlspeed"], 100);
    assert_eq!(a["eta"], 7);
    assert_eq!(a["category"], "tv");
    assert_eq!(a["tags"], "sonarr, auto");
    assert_eq!(a["save_path"], "/dl/tv");
    assert_eq!(a["content_path"], "/dl/tv/Alpha.mkv");
    assert_eq!(a["tracker"], "udp://tracker.example:80");
    assert_eq!(a["magnet_uri"], "magnet:?xt=urn:btih:111");
    assert_eq!(a["infohash_v1"], h('1'));
    assert_eq!(a["num_seeds"], 5);
    assert_eq!(a["availability"], 1.0);
    assert_eq!(a["added_on"], 100);

    let b = find(&all, &h('2'));
    assert_eq!(b["state"], "downloading");
    assert_eq!(b["availability"], 0.0);
    assert_eq!(b["progress"], 0.0);
    assert_eq!(b["eta"], 8640000);

    let d = find(&all, &h('4'));
    assert_eq!(d["state"], "pausedUP");
    assert_eq!(d["progress"], 1.0);
    assert_eq!(d["amount_left"], 0);
    assert_eq!(d["completion_on"], 450);
    assert_eq!(d["eta"], 0);
    assert_eq!(d["downloaded"], 4000);
    assert_eq!(d["ratio"], 1.0);
    assert_eq!(d["ratio_limit"], 1.0);

    let z = find(&all, &h('6'));
    assert_eq!(z["state"], "error");
    let g = find(&all, &h('3'));
    assert_eq!(g["state"], "queuedDL");
    let e = find(&all, &h('5'));
    assert_eq!(e["state"], "pausedDL");

    // Filtres
    let names = |v: Value| -> Vec<String> {
        let mut n: Vec<String> = v
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        n.sort();
        n
    };
    for (query, expected) in [
        ("filter=downloading", vec!["Alpha", "Beta"]),
        ("filter=seeding", vec!["Delta"]),
        ("filter=completed", vec!["Delta"]),
        // `paused` inclut `pausedUP` (torrents terminés), comme qBittorrent.
        ("filter=paused", vec!["Delta", "Epsilon"]),
        ("filter=active", vec!["Alpha"]),
        // `inactive` est le complément exact de `active`.
        (
            "filter=inactive",
            vec!["Beta", "Delta", "Epsilon", "Eta", "Gamma", "Zeta"],
        ),
        ("filter=errored", vec!["Eta", "Zeta"]),
        ("filter=stalled", vec![]),
        (
            "filter=unknown",
            vec!["Alpha", "Beta", "Delta", "Epsilon", "Eta", "Gamma", "Zeta"],
        ),
        ("category=tv", vec!["Alpha", "Beta", "Delta", "Zeta"]),
        (
            "category=all",
            vec!["Alpha", "Beta", "Delta", "Epsilon", "Eta", "Gamma", "Zeta"],
        ),
        ("tag=sonarr", vec!["Alpha", "Beta"]),
        (
            &format!("hashes={}|{}", h('1'), h('4')),
            vec!["Alpha", "Delta"],
        ),
        ("hashes=unknown", vec![]),
    ] {
        let resp = send(
            &router,
            get_req(&format!("/api/v2/torrents/info?{query}"), Some(&cookie)),
        )
        .await;
        assert_eq!(names(body_json(resp).await), expected, "requête {query}");
    }

    // Tri et pagination
    let resp = send(
        &router,
        get_req(
            "/api/v2/torrents/info?sort=name&reverse=false",
            Some(&cookie),
        ),
    )
    .await;
    let v = body_json(resp).await;
    assert_eq!(v[0]["name"], "Alpha");
    assert_eq!(v[6]["name"], "Zeta");

    let resp = send(
        &router,
        get_req(
            "/api/v2/torrents/info?sort=size&reverse=true",
            Some(&cookie),
        ),
    )
    .await;
    let v = body_json(resp).await;
    assert_eq!(v[0]["name"], "Epsilon");
    assert_eq!(v[1]["name"], "Delta");
    assert_eq!(v[4]["name"], "Alpha");

    let resp = send(
        &router,
        get_req(
            "/api/v2/torrents/info?sort=dlspeed&reverse=true&limit=1",
            Some(&cookie),
        ),
    )
    .await;
    let v = body_json(resp).await;
    assert_eq!(v.as_array().unwrap().len(), 1);
    assert_eq!(v[0]["name"], "Alpha");

    let resp = send(
        &router,
        get_req(
            "/api/v2/torrents/info?sort=added_on&reverse=false&offset=1&limit=2",
            Some(&cookie),
        ),
    )
    .await;
    let v = body_json(resp).await;
    assert_eq!(v.as_array().unwrap().len(), 2);
    assert_eq!(v[0]["name"], "Beta");
    assert_eq!(v[1]["name"], "Gamma");

    let resp = send(
        &router,
        get_req(
            "/api/v2/torrents/info?sort=progress&reverse=false",
            Some(&cookie),
        ),
    )
    .await;
    assert_eq!(body_json(resp).await.as_array().unwrap().len(), 7);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn torrents_files_properties_and_trackers() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = login(&router).await;

    let hash = "d".repeat(40);
    let mut t = torrent(&hash, "details");
    t.state = TorrentState::Downloading;
    // Taille sélectionnée (200) = somme des fichiers sélectionnés.
    t.size = 200;
    t.total_size = 210;
    t.downloaded = 150;
    t.seeders = Some(4);
    t.tracker = "udp://tracker.test:1337".into();
    t.save_path = "/dl".into();
    t.content_path = "/dl/details.mkv".into();
    t.completion_on = Some(500);
    t.files = vec![
        file("ep1.mkv", 100, 100, FileStatus::Done, true),
        file("ep2.mkv", 100, 50, FileStatus::Downloading, true),
        file("sample.txt", 10, 0, FileStatus::Skipped, false),
    ];
    insert(&app, t).await;

    let resp = send(
        &router,
        get_req(
            &format!("/api/v2/torrents/files?hash={hash}"),
            Some(&cookie),
        ),
    )
    .await;
    let files = body_json(resp).await;
    assert_eq!(files.as_array().unwrap().len(), 3);
    assert_eq!(files[0]["index"], 0);
    assert_eq!(files[0]["name"], "ep1.mkv");
    assert_eq!(files[0]["size"], 100);
    assert_eq!(files[0]["progress"], 1.0);
    assert_eq!(files[0]["priority"], 1);
    assert_eq!(files[0]["is_seed"], false);
    assert_eq!(files[0]["availability"], 1.0);
    assert_eq!(files[1]["progress"], 0.5);
    assert_eq!(files[2]["priority"], 0);
    assert_eq!(files[2]["progress"], 0.0);

    let resp = send(
        &router,
        get_req("/api/v2/torrents/files?hash=unknown", Some(&cookie)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    let resp = send(
        &router,
        get_req(
            &format!("/api/v2/torrents/properties?hash={hash}"),
            Some(&cookie),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let props = body_json(resp).await;
    assert_eq!(props["hash"], hash);
    assert_eq!(props["name"], "details");
    assert_eq!(props["total_size"], 200);
    assert_eq!(props["total_downloaded"], 150);
    assert_eq!(props["dl_speed"], 0);
    assert_eq!(props["eta"], 8640000);
    assert_eq!(props["save_path"], "/dl");
    assert_eq!(props["completion_date"], 500);
    assert_eq!(props["seeds"], 4);
    assert_eq!(props["seeds_total"], 4);
    assert_eq!(props["peers"], 4);
    assert!((props["progress"].as_f64().unwrap() - 150.0 / 200.0).abs() < 1e-9);

    let resp = send(
        &router,
        get_req("/api/v2/torrents/properties?hash=unknown", Some(&cookie)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    let resp = send(
        &router,
        get_req(
            &format!("/api/v2/torrents/trackers?hash={hash}"),
            Some(&cookie),
        ),
    )
    .await;
    let trackers = body_json(resp).await;
    assert_eq!(trackers.as_array().unwrap().len(), 4);
    assert_eq!(trackers[0]["url"], "udp://tracker.test:1337");
    assert_eq!(trackers[0]["status"], 2);
    assert_eq!(trackers[1]["url"], "** [DHT] **");
    assert_eq!(trackers[2]["url"], "** [PeX] **");
    assert_eq!(trackers[3]["url"], "** [LSD] **");

    let resp = send(
        &router,
        get_req("/api/v2/torrents/trackers?hash=unknown", Some(&cookie)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

/// Constat 5 : mêmes valeurs d'un endpoint à l'autre (ratio, tri par taille).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn endpoints_report_consistent_ratio_and_size_sort() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = login(&router).await;

    let done_hash = "c".repeat(40);
    let mut done = torrent(&done_hash, "done");
    done.state = TorrentState::Completed;
    done.size = 10;
    insert(&app, done).await;
    // Taille sélectionnée inconnue : la taille exposée est `total_size`.
    let mut big = torrent(&"d".repeat(40), "big");
    big.total_size = 1_000;
    insert(&app, big).await;

    let info =
        body_json(send(&router, get_req("/api/v2/torrents/info", Some(&cookie))).await).await;
    let props = body_json(
        send(
            &router,
            get_req(
                &format!("/api/v2/torrents/properties?hash={done_hash}"),
                Some(&cookie),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(find(&info, &done_hash)["ratio"], 1.0);
    assert_eq!(props["share_ratio"], find(&info, &done_hash)["ratio"]);

    let sorted = body_json(
        send(
            &router,
            get_req(
                "/api/v2/torrents/info?sort=size&reverse=true",
                Some(&cookie),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(sorted[0]["name"], "big");
    assert_eq!(sorted[0]["size"], 1_000);
}

/// Constat 6 : filtres v4/v5 de `torrents/info`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn torrents_info_supports_v5_filters() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = login(&router).await;
    let h = |c: char| c.to_string().repeat(40);

    let mut local = torrent(&h('1'), "Local");
    local.state = TorrentState::Downloading;
    local.dlspeed = 10;
    insert(&app, local).await;
    // Phase cloud : AllDebrid télécharge (vitesse cloud non nulle).
    let mut cloud = torrent(&h('2'), "Cloud");
    cloud.state = TorrentState::Fetching;
    cloud.ad_speed = 500;
    cloud.ad_downloaded = 100;
    cloud.total_size = 1000;
    insert(&app, cloud).await;
    // Phase cloud bloquée : aucun seeder.
    let mut stalled = torrent(&h('3'), "Stalled");
    stalled.state = TorrentState::Fetching;
    stalled.ad_status_code = 1;
    stalled.seeders = Some(0);
    insert(&app, stalled).await;
    let mut paused = torrent(&h('4'), "Paused");
    paused.state = TorrentState::Paused;
    paused.paused = true;
    insert(&app, paused).await;
    let mut done = torrent(&h('5'), "Done");
    done.state = TorrentState::Completed;
    insert(&app, done).await;
    let mut failed = torrent(&h('6'), "Failed");
    failed.state = TorrentState::Error;
    insert(&app, failed).await;

    for (filter, expected) in [
        ("stopped", vec!["Done", "Paused"]),
        ("paused", vec!["Done", "Paused"]),
        ("running", vec!["Cloud", "Failed", "Local", "Stalled"]),
        ("resumed", vec!["Cloud", "Failed", "Local", "Stalled"]),
        ("active", vec!["Cloud", "Local"]),
        ("inactive", vec!["Done", "Failed", "Paused", "Stalled"]),
        ("stalled", vec!["Stalled"]),
        ("stalled_downloading", vec!["Stalled"]),
        ("stalled_uploading", vec![]),
        ("checking", vec![]),
        ("moving", vec![]),
        ("errored", vec!["Failed"]),
        ("completed", vec!["Done"]),
        ("seeding", vec!["Done"]),
        ("uploading", vec!["Done"]),
        ("downloading", vec!["Cloud", "Local", "Stalled"]),
    ] {
        let resp = send(
            &router,
            get_req(
                &format!("/api/v2/torrents/info?filter={filter}"),
                Some(&cookie),
            ),
        )
        .await;
        let mut names: Vec<String> = body_json(resp)
            .await
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        names.sort();
        assert_eq!(names, expected, "filtre {filter}");
    }
}

/// Constat 7 : hash inconnu = 404 ; noms de fichiers = chemins réels sur
/// disque ; `root_path` / `download_path` cohérents avec les chemins réels.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn files_and_paths_match_disk_layout() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();
    let cookie = login(&router).await;

    for ep in ["files", "properties", "trackers"] {
        let resp = send(
            &router,
            get_req(
                &format!("/api/v2/torrents/{ep}?hash={}", "f".repeat(40)),
                Some(&cookie),
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{ep}");
        assert_eq!(body_text(resp).await, "Torrent hash was not found");
    }

    // Plusieurs fichiers sans dossier commun : écrits dans save_path/<nom>.
    let multi_hash = "1".repeat(40);
    let mut multi = torrent(&multi_hash, "Show: S01");
    multi.save_path = "/dl".into();
    multi.base_dir = "/dl/Show_ S01".into();
    multi.content_path = "/dl/Show_ S01".into();
    let mut f1 = file("ep:1.mkv", 10, 0, FileStatus::Pending, true);
    f1.rel_path = "ep_1.mkv".into();
    multi.files = vec![f1, file("ep2.mkv", 10, 0, FileStatus::Pending, true)];
    insert(&app, multi).await;

    // Fichier unique à la racine : pas de dossier racine.
    let single_hash = "2".repeat(40);
    let mut single = torrent(&single_hash, "movie");
    single.save_path = "/dl".into();
    single.base_dir = "/dl".into();
    single.content_path = "/dl/movie.mkv".into();
    single.files = vec![file("movie.mkv", 10, 0, FileStatus::Pending, true)];
    insert(&app, single).await;

    let files = body_json(
        send(
            &router,
            get_req(
                &format!("/api/v2/torrents/files?hash={multi_hash}"),
                Some(&cookie),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(files[0]["name"], "Show_ S01/ep_1.mkv");
    assert_eq!(files[1]["name"], "Show_ S01/ep2.mkv");

    let info =
        body_json(send(&router, get_req("/api/v2/torrents/info", Some(&cookie))).await).await;
    let m = find(&info, &multi_hash);
    assert_eq!(m["content_path"], "/dl/Show_ S01");
    assert_eq!(m["root_path"], "/dl/Show_ S01");
    assert_eq!(m["download_path"], "");
    let s = find(&info, &single_hash);
    assert_eq!(s["content_path"], "/dl/movie.mkv");
    assert_eq!(s["root_path"], "");

    let props = body_json(
        send(
            &router,
            get_req(
                &format!("/api/v2/torrents/properties?hash={multi_hash}"),
                Some(&cookie),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(props["save_path"], "/dl");
    assert_eq!(props["download_path"], "");
}
