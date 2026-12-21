use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn schedule_respects_concurrency_order_and_completed_slots() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    crate::test_support::patch_config(
        &app.state,
        crate::config::ConfigPatch {
            max_concurrent_downloads: Some(1),
            ..Default::default()
        },
    )
    .await;
    mock.with_inner(|s| {
        s.register_link("https://alldebrid.com/f/s1", "s1.mkv", 1000, b'1');
        s.register_link("https://alldebrid.com/f/s2", "s2.mkv", 1000, b'2');
        s.register_link("https://alldebrid.com/f/s3", "s3.mkv", 1000, b'3');
    });
    let save = app.dir.child("downloads");
    let save_str = save.to_string_lossy().to_string();

    let make = |hash: &str, name: &str, link: &str, added_on: i64| {
        let mut t = torrent(hash, name);
        t.uid = format!("uid-{name}");
        t.state = TorrentState::Queued;
        t.ad_ready = true;
        t.files_fetched = true;
        t.added_on = added_on;
        t.save_path = save_str.clone();
        t.base_dir = save_str.clone();
        t.content_path = save
            .join(format!("{name}.mkv"))
            .to_string_lossy()
            .to_string();
        t.size = 1000;
        t.files = vec![TorrentFile {
            name: format!("{name}.mkv"),
            rel_path: format!("{name}.mkv"),
            size: 1000,
            link: link.to_string(),
            link_via: "alldebrid".to_string(),
            selected: true,
            status: FileStatus::Pending,
            ..Default::default()
        }];
        t
    };

    insert(
        &app,
        make(&"a".repeat(40), "first", "https://alldebrid.com/f/s1", 100),
    )
    .await;
    insert(
        &app,
        make(&"b".repeat(40), "second", "https://alldebrid.com/f/s2", 200),
    )
    .await;
    let mut paused = make(&"c".repeat(40), "paused", "https://alldebrid.com/f/s3", 50);
    paused.paused = true;
    paused.state = TorrentState::Paused;
    insert(&app, paused).await;
    let mut not_ready = make(
        &"d".repeat(40),
        "notready",
        "https://alldebrid.com/f/s3",
        10,
    );
    not_ready.ad_ready = false;
    not_ready.files_fetched = false;
    insert(&app, not_ready).await;

    schedule(&app.state).await;
    assert_eq!(app.state.downloads.running(), 1);
    assert!(app.state.downloads.is_running(&"a".repeat(40)));
    // The small mock file can complete before this assertion runs on a
    // fast CI worker. Both states prove that the oldest queued torrent
    // was selected and started; the completion path is checked below.
    assert!(matches!(
        app.state.torrents.get(&"a".repeat(40)).await.unwrap().state,
        TorrentState::Downloading | TorrentState::Completed
    ));
    assert_eq!(
        app.state.torrents.get(&"b".repeat(40)).await.unwrap().state,
        TorrentState::Queued
    );
    assert_eq!(
        app.state.torrents.get(&"c".repeat(40)).await.unwrap().state,
        TorrentState::Paused
    );
    assert_eq!(
        app.state.torrents.get(&"d".repeat(40)).await.unwrap().state,
        TorrentState::Queued
    );

    // Attendre la fin du premier téléchargement.
    let mut first_done = false;
    for _ in 0..300 {
        let st = app.state.torrents.get(&"a".repeat(40)).await.unwrap();
        if st.state == TorrentState::Completed && app.state.downloads.running() == 0 {
            first_done = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(first_done);

    // Le créneau libéré lance le deuxième torrent.
    schedule(&app.state).await;
    // As above, a fast worker may finish the second download before the
    // scheduler call returns. Its completed state is equally valid here.
    let second = app.state.torrents.get(&"b".repeat(40)).await.unwrap();
    assert!(second.state == TorrentState::Downloading || second.state == TorrentState::Completed);
    let mut second_done = false;
    for _ in 0..300 {
        let st = app.state.torrents.get(&"b".repeat(40)).await.unwrap();
        if st.state == TorrentState::Completed && app.state.downloads.running() == 0 {
            second_done = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(second_done);
    assert_eq!(
        app.state.torrents.get(&"c".repeat(40)).await.unwrap().state,
        TorrentState::Paused
    );
    assert_eq!(
        app.state.torrents.get(&"d".repeat(40)).await.unwrap().state,
        TorrentState::Queued
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn schedule_does_nothing_without_token() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    crate::test_support::clear_ad_token(&app.state).await;
    let mut t = torrent(&"e".repeat(40), "queued");
    t.state = TorrentState::Queued;
    t.ad_ready = true;
    t.files_fetched = true;
    insert(&app, t).await;
    schedule(&app.state).await;
    assert!(app.state.downloads.running() == 0);
    assert_eq!(
        app.state.torrents.get(&"e".repeat(40)).await.unwrap().state,
        TorrentState::Queued
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn update_speeds_computes_deltas_and_clears_inactive() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let mut t = torrent(&"f".repeat(40), "speedy");
    t.state = TorrentState::Downloading;
    t.downloaded = 1000;
    insert(&app, t).await;
    let mut last = HashMap::new();

    update_speeds(&app.state, 2.0, &mut last).await;
    assert_eq!(
        app.state
            .torrents
            .get(&"f".repeat(40))
            .await
            .unwrap()
            .dlspeed,
        0
    );
    assert_eq!(last.get(&"f".repeat(40)), Some(&1000));

    app.state
        .torrents
        .edit(&"f".repeat(40), |t| {
            t.downloaded = 3000;
            t.last_activity = 0;
        })
        .await;
    update_speeds(&app.state, 2.0, &mut last).await;
    let cur = app.state.torrents.get(&"f".repeat(40)).await.unwrap();
    assert_eq!(cur.dlspeed, 1000);
    assert!(cur.last_activity > 0);
    assert_eq!(last.get(&"f".repeat(40)), Some(&3000));

    update_speeds(&app.state, 1.0, &mut last).await;
    assert_eq!(
        app.state
            .torrents
            .get(&"f".repeat(40))
            .await
            .unwrap()
            .dlspeed,
        0
    );

    app.state
        .torrents
        .edit(&"f".repeat(40), |t| {
            t.state = TorrentState::Paused;
            t.downloaded = 4000;
        })
        .await;
    update_speeds(&app.state, 1.0, &mut last).await;
    assert!(!last.contains_key(&"f".repeat(40)));

    let mut done = torrent(&"0".repeat(40), "done");
    done.state = TorrentState::Completed;
    done.dlspeed = 50;
    insert(&app, done).await;
    update_speeds(&app.state, 1.0, &mut last).await;
    assert_eq!(
        app.state
            .torrents
            .get(&"0".repeat(40))
            .await
            .unwrap()
            .dlspeed,
        0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn schedule_without_token_starts_only_direct_jobs() {
    // Audit M3 : sans jeton, un seul job direct débloquait tous les jobs.
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    crate::test_support::clear_ad_token(&app.state).await;
    let save = app.dir.child("downloads").to_string_lossy().to_string();
    let job = |hash: &str, name: &str, link: String, via: &str, added_on: i64| {
        let mut t = torrent(hash, name);
        t.state = TorrentState::Queued;
        t.ad_ready = true;
        t.files_fetched = true;
        t.added_on = added_on;
        t.save_path = save.clone();
        t.base_dir = save.clone();
        t.files = vec![TorrentFile {
            name: format!("{name}.bin"),
            rel_path: format!("{name}.bin"),
            size: 10,
            link,
            link_via: via.to_string(),
            selected: true,
            ..Default::default()
        }];
        t
    };
    insert(
        &app,
        job(
            &"6".repeat(40),
            "via-ad",
            "https://alldebrid.com/f/x".into(),
            "alldebrid",
            1,
        ),
    )
    .await;
    insert(
        &app,
        job(
            &"7".repeat(40),
            "direct",
            format!("{}/dl/direct.bin?size=10&byte=65", mock.base),
            "direct",
            2,
        ),
    )
    .await;
    schedule(&app.state).await;
    assert_eq!(
        app.state.torrents.get(&"6".repeat(40)).await.unwrap().state,
        TorrentState::Queued
    );
    assert!(!app.state.downloads.is_running(&"6".repeat(40)));
    assert_ne!(
        app.state.torrents.get(&"7".repeat(40)).await.unwrap().state,
        TorrentState::Queued
    );
    assert_eq!(mock.with_inner(|s| s.unlock_calls), 0);
}
