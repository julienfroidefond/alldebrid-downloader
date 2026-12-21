use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_retry_restarts_due_torrents_and_handles_failures() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    crate::test_support::patch_config(
        &app.state,
        crate::config::ConfigPatch {
            auto_retry_unavailable: Some(true),
            auto_retry_interval_secs: Some(60),
            ..Default::default()
        },
    )
    .await;
    mock.with_inner(|s| {
        s.insert_magnet(800, &"1".repeat(40), "dead-auto", 15, vec![]);
    });
    let mut t = torrent(&"1".repeat(40), "dead-auto");
    t.uid = "uid-1".into();
    t.alldebrid_id = Some(800);
    t.state = TorrentState::Error;
    t.availability = Availability::Unavailable;
    t.next_retry_at = Some(now() - 1);
    insert(&app, t).await;

    auto_retry(&app.state).await;
    let cur = app.state.torrents.get(&"1".repeat(40)).await.unwrap();
    assert_eq!(cur.state, TorrentState::Fetching);
    assert_eq!(cur.availability, Availability::DebridDownloading);
    assert_eq!(cur.retry_count, 1);
    assert!(mock.with_inner(|s| s.restarted_ids.contains(&800)));

    // Option désactivée : rien ne se passe.
    crate::test_support::patch_config(
        &app.state,
        crate::config::ConfigPatch {
            auto_retry_unavailable: Some(false),
            ..Default::default()
        },
    )
    .await;
    app.state
        .torrents
        .edit(&"1".repeat(40), |t| {
            t.state = TorrentState::Error;
            t.availability = Availability::Unavailable;
            t.next_retry_at = Some(now() - 1);
        })
        .await;
    auto_retry(&app.state).await;
    assert_eq!(
        app.state
            .torrents
            .get(&"1".repeat(40))
            .await
            .unwrap()
            .retry_count,
        1
    );

    // Échec de relance : prochaine tentative repoussée.
    crate::test_support::patch_config(
        &app.state,
        crate::config::ConfigPatch {
            auto_retry_unavailable: Some(true),
            ..Default::default()
        },
    )
    .await;
    mock.with_inner(|s| {
        s.restart_error = Some(("MAGNET_BOOM".into(), "boom".into()));
    });
    auto_retry(&app.state).await;
    let cur = app.state.torrents.get(&"1".repeat(40)).await.unwrap();
    assert_eq!(cur.retry_count, 1);
    assert!(cur.next_retry_at.unwrap() > now() + 30);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_retry_is_armed_without_deadline_and_after_resume() {
    // Audit H3 : sans `next_retry_at` (introuvable, échec en pause, échec
    // antérieur à l'option), l'auto-retry ne se déclenchait jamais.
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    mock.with_inner(|s| {
        s.insert_magnet(810, &"1".repeat(40), "no-deadline", 15, vec![]);
        s.insert_magnet(811, &"2".repeat(40), "paused-dead", 15, vec![]);
    });
    insert(&app, unavailable(&"1".repeat(40), "no-deadline", 810)).await;
    let mut paused = unavailable(&"2".repeat(40), "paused-dead", 811);
    paused.paused = true;
    insert(&app, paused).await;

    enable_auto_retry(&app).await;
    auto_retry(&app.state).await;
    let cur = app.state.torrents.get(&"1".repeat(40)).await.unwrap();
    assert_eq!(cur.state, TorrentState::Fetching);
    assert_eq!(cur.auto_retries, 1);
    assert!(!cur.retrying);
    assert_eq!(mock.with_inner(|s| s.restarted_ids.clone()), vec![810]);

    // En pause : pas de relance ; à la reprise, la relance est due.
    crate::ops::resume_torrents(&app.state, &["2".repeat(40)]).await;
    auto_retry(&app.state).await;
    assert_eq!(
        app.state.torrents.get(&"2".repeat(40)).await.unwrap().state,
        TorrentState::Fetching
    );
    assert_eq!(mock.with_inner(|s| s.restarted_ids.clone()), vec![810, 811]);

    // Torrent introuvable avec l'option active : l'échéance est posée.
    let mut gone = torrent(&"3".repeat(40), "gone");
    gone.uid = "uid-gone".into();
    gone.alldebrid_id = Some(812);
    gone.state = TorrentState::Fetching;
    gone.missing_ticks = 5;
    gone.missing_since = Some(now() - 100);
    insert(&app, gone).await;
    mark_missing_tick(&app.state, &TorrentHandle::new("3".repeat(40), "uid-gone")).await;
    let cur = app.state.torrents.get(&"3".repeat(40)).await.unwrap();
    assert_eq!(cur.availability, Availability::Unavailable);
    assert!(cur.next_retry_at.unwrap() > now() + 100);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_retry_stops_after_the_cap() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    enable_auto_retry(&app).await;
    mock.with_inner(|s| {
        s.insert_magnet(820, &"4".repeat(40), "capped", 15, vec![]);
    });
    let mut t = unavailable(&"4".repeat(40), "capped", 820);
    t.auto_retries = MAX_AUTO_RETRIES;
    t.next_retry_at = Some(now() - 1);
    insert(&app, t).await;
    auto_retry(&app.state).await;
    auto_retry(&app.state).await;
    let cur = app.state.torrents.get(&"4".repeat(40)).await.unwrap();
    assert_eq!(cur.state, TorrentState::Error);
    assert!(cur.auto_retry_exhausted);
    assert!(cur.next_retry_at.is_none());
    assert!(mock.with_inner(|s| s.restarted_ids.is_empty()));
    let warns = app
        .state
        .logs
        .lock()
        .unwrap()
        .iter()
        .filter(|l| l.message.contains("épuisées"))
        .count();
    assert_eq!(warns, 1);

    // Une relance manuelle remet le compteur à zéro.
    crate::ops::retry_torrent(&app.state, &"4".repeat(40))
        .await
        .unwrap();
    let cur = app.state.torrents.get(&"4".repeat(40)).await.unwrap();
    assert_eq!(cur.auto_retries, 0);
    assert!(!cur.auto_retry_exhausted);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_retry_skips_torrents_reported_to_arr() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    enable_auto_retry(&app).await;
    crate::test_support::patch_config(
        &app.state,
        crate::config::ConfigPatch {
            report_failures_to_arr: Some(true),
            report_failure_after: Some(2),
            ..Default::default()
        },
    )
    .await;
    mock.with_inner(|s| {
        s.insert_magnet(830, &"6".repeat(40), "below", 15, vec![]);
        s.insert_magnet(831, &"7".repeat(40), "reported", 15, vec![]);
    });
    let mut below = unavailable(&"6".repeat(40), "below", 830);
    below.auto_retries = 1;
    insert(&app, below).await;
    let mut reported = unavailable(&"7".repeat(40), "reported", 831);
    reported.auto_retries = 2;
    insert(&app, reported).await;

    auto_retry(&app.state).await;
    // Sous le seuil : relancé ; au seuil : signalé aux *arr, plus relancé.
    assert_eq!(mock.with_inner(|s| s.restarted_ids.clone()), vec![830]);
    let cur = app.state.torrents.get(&"7".repeat(40)).await.unwrap();
    assert_eq!(cur.state, TorrentState::Error);
    assert!(!cur.auto_retry_exhausted);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expired_magnet_listing_escalates_to_reupload() {
    // Audit H2 : après MAGNET_INVALID_ID au listage, « Réessayer » relistait
    // le même magnet expiré en boucle.
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let hash = "5".repeat(40);
    let mut t = torrent(&hash, "expired-list");
    t.uid = "uid-5".into();
    t.magnet = Some(format!("magnet:?xt=urn:btih:{hash}&dn=expired-list"));
    t.alldebrid_id = Some(999_123);
    t.ad_ready = true;
    t.state = TorrentState::Fetching;
    insert(&app, t).await;

    fetch_pending_files(&app.state).await;
    let cur = app.state.torrents.get(&hash).await.unwrap();
    assert_eq!(cur.state, TorrentState::Error);
    assert!(!cur.ad_ready);

    crate::ops::retry_torrent(&app.state, &hash).await.unwrap();
    let cur = app.state.torrents.get(&hash).await.unwrap();
    assert_ne!(cur.alldebrid_id, Some(999_123));
    assert_eq!(mock.with_inner(|s| s.upload_count), 1);
    assert!(cur.ad_ready);
    assert!(!cur.files_fetched);
}
