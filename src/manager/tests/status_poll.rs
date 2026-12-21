use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refresh_alldebrid_user_success_error_and_clear() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;

    refresh_alldebrid_user(&app.state).await;
    let (user, err) = app.state.ad_account.user_status();
    let user = user.unwrap();
    assert_eq!(user.username, "mockuser");
    assert!(user.is_premium);
    assert!(err.is_none());

    mock.with_inner(|s| {
        s.user_error = Some(("AUTH_BLOCKED".into(), "email verification".into()));
    });
    refresh_alldebrid_user(&app.state).await;
    let (user, err) = app.state.ad_account.user_status();
    assert!(err.unwrap().contains("email verification"));
    assert_eq!(user.unwrap().username, "mockuser");

    crate::test_support::clear_ad_token(&app.state).await;
    refresh_alldebrid_user(&app.state).await;
    assert!(matches!(app.state.ad_account.user_status(), (None, None)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn apply_status_updates_fields_and_availability() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let mut t = torrent(&"1".repeat(40), "old-name");
    t.uid = "uid-1".into();
    t.alldebrid_id = Some(100);
    t.state = TorrentState::Fetching;
    insert(&app, t).await;

    // Code 1 : téléchargement côté AllDebrid
    apply_status(
        &app.state,
        &TorrentHandle::new("1".repeat(40), "uid-1"),
        &status(100, 1),
    )
    .await;
    let cur = app.state.torrents.get(&"1".repeat(40)).await.unwrap();
    assert_eq!(cur.name, "new-name");
    assert_eq!(cur.total_size, 999);
    assert_eq!(cur.ad_downloaded, 123);
    assert_eq!(cur.ad_speed, 45);
    assert_eq!(cur.seeders, Some(9));
    assert_eq!(cur.ad_status, "S1");
    assert_eq!(cur.ad_status_code, 1);
    assert_eq!(cur.availability, Availability::DebridDownloading);
    assert_eq!(cur.state, TorrentState::Fetching);
    assert!(!cur.ad_ready);

    // UID obsolète : aucune modification
    apply_status(
        &app.state,
        &TorrentHandle::new("1".repeat(40), "autre-uid"),
        &status(100, 4),
    )
    .await;
    assert!(
        !app.state
            .torrents
            .get(&"1".repeat(40))
            .await
            .unwrap()
            .ad_ready
    );

    // Code 4 : prêt, mais en pause on reste en pause
    app.state
        .torrents
        .edit(&"1".repeat(40), |t| {
            t.paused = true;
            t.state = TorrentState::Paused;
        })
        .await;
    apply_status(
        &app.state,
        &TorrentHandle::new("1".repeat(40), "uid-1"),
        &status(100, 4),
    )
    .await;
    let cur = app.state.torrents.get(&"1".repeat(40)).await.unwrap();
    assert!(cur.ad_ready);
    assert_eq!(cur.availability, Availability::Available);
    assert_eq!(cur.state, TorrentState::Paused);
    assert!(cur.error.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn apply_status_error_codes_and_auto_retry_scheduling() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    crate::test_support::patch_config(
        &app.state,
        crate::config::ConfigPatch {
            auto_retry_unavailable: Some(true),
            auto_retry_interval_secs: Some(120),
            ..Default::default()
        },
    )
    .await;

    let mut t = torrent(&"2".repeat(40), "dead");
    t.uid = "uid-2".into();
    t.alldebrid_id = Some(200);
    t.state = TorrentState::Fetching;
    insert(&app, t).await;
    apply_status(
        &app.state,
        &TorrentHandle::new("2".repeat(40), "uid-2"),
        &status(200, 15),
    )
    .await;
    let cur = app.state.torrents.get(&"2".repeat(40)).await.unwrap();
    assert_eq!(cur.state, TorrentState::Error);
    assert_eq!(cur.availability, Availability::Unavailable);
    assert!(cur.error.as_deref().unwrap().contains("aucun pair"));
    assert!(cur.next_retry_at.unwrap() > now() + 100);

    let mut t3 = torrent(&"3".repeat(40), "internal");
    t3.uid = "uid-3".into();
    t3.alldebrid_id = Some(300);
    t3.state = TorrentState::Fetching;
    insert(&app, t3).await;
    apply_status(
        &app.state,
        &TorrentHandle::new("3".repeat(40), "uid-3"),
        &status(300, 9),
    )
    .await;
    let cur = app.state.torrents.get(&"3".repeat(40)).await.unwrap();
    assert_eq!(cur.state, TorrentState::Error);
    assert_eq!(cur.availability, Availability::Error);
    assert!(cur.error.is_some());
    assert!(cur.next_retry_at.is_none());

    // Code 0..3 remet l'erreur à zéro et repasse en préparation.
    apply_status(
        &app.state,
        &TorrentHandle::new("3".repeat(40), "uid-3"),
        &status(300, 2),
    )
    .await;
    let cur = app.state.torrents.get(&"3".repeat(40)).await.unwrap();
    assert_eq!(cur.state, TorrentState::Fetching);
    assert_eq!(cur.availability, Availability::DebridDownloading);
    assert!(cur.error.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_ticks_mark_torrent_unavailable() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let mut t = torrent(&"4".repeat(40), "gone");
    t.uid = "uid-4".into();
    t.alldebrid_id = Some(400);
    t.state = TorrentState::Fetching;
    insert(&app, t).await;

    mark_missing_tick(&app.state, &TorrentHandle::new("4".repeat(40), "uid-4")).await;
    mark_missing_tick(&app.state, &TorrentHandle::new("4".repeat(40), "uid-4")).await;
    mark_missing_tick(&app.state, &TorrentHandle::new("4".repeat(40), "uid-4")).await;
    let cur = app.state.torrents.get(&"4".repeat(40)).await.unwrap();
    // Trois absences immédiates ne suffisent pas : il faut aussi 60 s.
    assert_eq!(cur.state, TorrentState::Fetching);
    assert_eq!(cur.missing_ticks, 3);
    app.state
        .torrents
        .edit(&"4".repeat(40), |t| t.missing_since = Some(now() - 61))
        .await;

    mark_missing_tick(&app.state, &TorrentHandle::new("4".repeat(40), "uid-4")).await;
    let cur = app.state.torrents.get(&"4".repeat(40)).await.unwrap();
    assert_eq!(cur.state, TorrentState::Error);
    assert_eq!(cur.availability, Availability::Unavailable);
    assert!(cur.error.as_deref().unwrap().contains("introuvable"));

    // UID différent : ignoré.
    mark_missing_tick(&app.state, &TorrentHandle::new("4".repeat(40), "other")).await;
    assert_eq!(
        app.state
            .torrents
            .get(&"4".repeat(40))
            .await
            .unwrap()
            .missing_ticks,
        4
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fetch_pending_files_applies_filters_paths_and_failures() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    crate::test_support::patch_config(
        &app.state,
        crate::config::ConfigPatch {
            allowed_extensions: Some(vec!["mkv".into()]),
            exclude_samples: Some(true),
            ..Default::default()
        },
    )
    .await;
    let save = app.dir.child("downloads").to_string_lossy().to_string();
    mock.with_inner(|s| {
        s.insert_magnet(600, &"5".repeat(40), "multi-show", 4, vec![]);
    });

    let mut t = torrent(&"5".repeat(40), "multi-show");
    t.uid = "uid-5".into();
    t.alldebrid_id = Some(600);
    t.ad_ready = true;
    t.files_fetched = false;
    t.save_path = save.clone();
    t.base_dir = save.clone();
    t.content_path = save.clone();
    t.state = TorrentState::Fetching;
    insert(&app, t).await;

    let mut paused = torrent(&"6".repeat(40), "multi-paused");
    paused.uid = "uid-6".into();
    paused.alldebrid_id = Some(600);
    paused.ad_ready = true;
    paused.files_fetched = false;
    paused.save_path = save.clone();
    paused.state = TorrentState::Paused;
    paused.paused = true;
    insert(&app, paused).await;

    fetch_pending_files(&app.state).await;
    let cur = app.state.torrents.get(&"5".repeat(40)).await.unwrap();
    assert!(cur.files_fetched);
    assert_eq!(cur.files.len(), 3);
    assert_eq!(cur.files.iter().filter(|f| f.selected).count(), 2);
    assert!(
        cur.files
            .iter()
            .any(|f| f.rel_path.ends_with("sample.txt") && !f.selected)
    );
    assert_eq!(cur.size, 300000);
    assert_eq!(cur.total_size, 305000);
    assert_eq!(cur.base_dir, save);
    assert_eq!(cur.content_path, format!("{save}/Season 01"));
    assert_eq!(cur.state, TorrentState::Queued);
    assert_eq!(cur.availability, Availability::Available);

    let cur_paused = app.state.torrents.get(&"6".repeat(40)).await.unwrap();
    assert!(cur_paused.files_fetched);
    assert_eq!(cur_paused.state, TorrentState::Paused);

    // ID inconnu -> erreur indisponible.
    let mut bad = torrent(&"7".repeat(40), "bad-id");
    bad.uid = "uid-7".into();
    bad.alldebrid_id = Some(999_999);
    bad.ad_ready = true;
    bad.files_fetched = false;
    bad.state = TorrentState::Fetching;
    insert(&app, bad).await;
    fetch_pending_files(&app.state).await;
    let cur = app.state.torrents.get(&"7".repeat(40)).await.unwrap();
    assert_eq!(cur.state, TorrentState::Error);
    assert_eq!(cur.availability, Availability::Unavailable);
    assert!(cur.error.as_deref().unwrap().contains("introuvable"));

    // Sans jeton : aucun traitement.
    crate::test_support::clear_ad_token(&app.state).await;
    let mut waiting = torrent(&"8".repeat(40), "no-token");
    waiting.uid = "uid-8".into();
    waiting.alldebrid_id = Some(600);
    waiting.ad_ready = true;
    waiting.files_fetched = false;
    waiting.state = TorrentState::Fetching;
    insert(&app, waiting).await;
    fetch_pending_files(&app.state).await;
    assert!(
        !app.state
            .torrents
            .get(&"8".repeat(40))
            .await
            .unwrap()
            .files_fetched
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn poll_ad_updates_grouped_and_fallback_statuses() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    mock.with_inner(|s| {
        s.insert_magnet(700, &"a".repeat(40), "ready-grouped", 1, vec![])
            .ready_after_calls = 1;
    });
    let mut t = torrent(&"a".repeat(40), "ready-grouped");
    t.uid = "uid-a".into();
    t.alldebrid_id = Some(700);
    t.state = TorrentState::Fetching;
    insert(&app, t).await;
    poll_ad(&app.state).await;
    let cur = app.state.torrents.get(&"a".repeat(40)).await.unwrap();
    assert!(cur.ad_ready);
    assert_eq!(cur.availability, Availability::Available);

    // Réponse groupée vide -> repli sur la requête individuelle.
    mock.with_inner(|s| {
        s.status_all_returns_empty = true;
        s.insert_magnet(701, &"b".repeat(40), "ready-single", 4, vec![]);
    });
    let mut t = torrent(&"b".repeat(40), "ready-single");
    t.uid = "uid-b".into();
    t.alldebrid_id = Some(701);
    t.state = TorrentState::Fetching;
    insert(&app, t).await;
    poll_ad(&app.state).await;
    assert!(
        app.state
            .torrents
            .get(&"b".repeat(40))
            .await
            .unwrap()
            .ad_ready
    );

    // Erreur d'API journalisée une seule fois, puis effacée au retour à la normale.
    mock.with_inner(|s| {
        s.status_error = Some(("RATE_LIMITED".into(), "slow down".into()));
    });
    let mut t = torrent(&"c".repeat(40), "waiting");
    t.uid = "uid-c".into();
    t.alldebrid_id = Some(702);
    t.state = TorrentState::Fetching;
    insert(&app, t).await;
    poll_ad(&app.state).await;
    poll_ad(&app.state).await;
    let warns: Vec<String> = app
        .state
        .logs
        .lock()
        .unwrap()
        .iter()
        .filter(|l| l.message.contains("slow down"))
        .map(|l| l.message.clone())
        .collect();
    assert_eq!(warns.len(), 1);
    // L'erreur est mémorisée : elle ne serait pas journalisée à nouveau.
    let last_err = warns[0].strip_prefix("AllDebrid: ").unwrap().to_string();
    assert!(!app.state.ad_account.should_log_error(&last_err));

    mock.with_inner(|s| {
        s.status_error = None;
        s.insert_magnet(702, &"c".repeat(40), "waiting", 4, vec![]);
    });
    poll_ad(&app.state).await;
    // Retour à la normale : la même erreur serait de nouveau journalisée.
    assert!(app.state.ad_account.should_log_error(&last_err));
    assert!(
        app.state
            .torrents
            .get(&"c".repeat(40))
            .await
            .unwrap()
            .ad_ready
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn poll_ad_marks_missing_magnets_after_three_ticks() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let mut t = torrent(&"d".repeat(40), "missing");
    t.uid = "uid-d".into();
    t.alldebrid_id = Some(999_000);
    t.state = TorrentState::Fetching;
    insert(&app, t).await;
    poll_ad(&app.state).await;
    poll_ad(&app.state).await;
    poll_ad(&app.state).await;
    assert_eq!(
        app.state.torrents.get(&"d".repeat(40)).await.unwrap().state,
        TorrentState::Fetching
    );
    app.state
        .torrents
        .edit(&"d".repeat(40), |t| t.missing_since = Some(now() - 61))
        .await;
    poll_ad(&app.state).await;
    let cur = app.state.torrents.get(&"d".repeat(40)).await.unwrap();
    assert_eq!(cur.state, TorrentState::Error);
    assert_eq!(cur.availability, Availability::Unavailable);
    assert!(cur.error.as_deref().unwrap().contains("introuvable"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auth_errors_flag_waiting_torrents_until_recovery() {
    // Audit M8 : jeton révoqué → erreur loguée une fois, aucun signal sur les torrents.
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    mock.with_inner(|s| {
        s.status_error = Some(("AUTH_BAD_APIKEY".into(), "bad key".into()));
    });
    let mut t = torrent(&"8".repeat(40), "waiting");
    t.uid = "uid-8".into();
    t.alldebrid_id = Some(830);
    t.state = TorrentState::Fetching;
    insert(&app, t).await;
    let mut done = torrent(&"9".repeat(40), "done");
    done.state = TorrentState::Completed;
    insert(&app, done).await;

    poll_ad(&app.state).await;
    let cur = app.state.torrents.get(&"8".repeat(40)).await.unwrap();
    assert_eq!(cur.state, TorrentState::Fetching);
    assert!(
        cur.ad_warning
            .as_deref()
            .unwrap()
            .contains("AUTH_BAD_APIKEY")
    );
    assert!(cur.stage_label().contains("Clé API AllDebrid refusée"));
    assert!(
        app.state
            .torrents
            .get(&"9".repeat(40))
            .await
            .unwrap()
            .ad_warning
            .is_none()
    );

    mock.with_inner(|s| {
        s.status_error = None;
        s.insert_magnet(830, &"8".repeat(40), "waiting", 4, vec![]);
    });
    poll_ad(&app.state).await;
    let cur = app.state.torrents.get(&"8".repeat(40)).await.unwrap();
    assert!(cur.ad_warning.is_none());
    assert!(cur.ad_ready);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_status_code_is_unknown_then_error() {
    // Audit (bas) : `statusCode` absent valait 0 (« en préparation » à vie).
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let mut t = torrent(&"a".repeat(40), "no-code");
    t.uid = "uid-a".into();
    t.alldebrid_id = Some(840);
    t.state = TorrentState::Fetching;
    t.ad_status_code = 1;
    insert(&app, t).await;
    let h = TorrentHandle::new("a".repeat(40), "uid-a");
    let mut st = status(840, 0);
    st.status_code = None;
    st.status = None;

    apply_status(&app.state, &h, &st).await;
    let cur = app.state.torrents.get(&"a".repeat(40)).await.unwrap();
    assert_eq!(cur.state, TorrentState::Fetching);
    assert_eq!(cur.ad_status, "Statut AllDebrid inconnu");
    assert_eq!(cur.ad_status_code, 1);

    app.state
        .torrents
        .edit(&"a".repeat(40), |t| {
            t.status_unknown_since = Some(now() - crate::model::UNKNOWN_STATUS_TIMEOUT_SECS)
        })
        .await;
    apply_status(&app.state, &h, &st).await;
    let cur = app.state.torrents.get(&"a".repeat(40)).await.unwrap();
    assert_eq!(cur.state, TorrentState::Error);
    assert_eq!(cur.availability, Availability::Error);
}
