use super::*;

#[tokio::test]
async fn pause_and_resume_update_states_and_cancel_downloads() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    // Téléchargement factice qui attend son annulation.
    let token = CancellationToken::new();
    let observed = token.clone();
    app.state
        .downloads
        .reserve(&"d".repeat(40), 1)
        .unwrap()
        .start(|cancel| async move {
            cancel.cancelled().await;
            observed.cancel();
        });

    let mut downloading = Torrent::default();
    downloading.uid = "1".into();
    downloading.hash = "d".repeat(40);
    downloading.state = TorrentState::Downloading;
    downloading.dlspeed = 500;
    downloading.ad_ready = true;
    downloading.files_fetched = true;
    insert_torrent(&app, downloading).await;

    let mut waiting = Torrent::default();
    waiting.uid = "2".into();
    waiting.hash = "w".repeat(40);
    waiting.state = TorrentState::Fetching;
    waiting.alldebrid_id = Some(1);
    insert_torrent(&app, waiting).await;

    let mut completed = Torrent::default();
    completed.uid = "3".into();
    completed.hash = "c".repeat(40);
    completed.state = TorrentState::Completed;
    insert_torrent(&app, completed).await;

    let mut errored = Torrent::default();
    errored.uid = "4".into();
    errored.hash = "e".repeat(40);
    errored.state = TorrentState::Error;
    insert_torrent(&app, errored).await;

    pause_torrents(
        &app.state,
        &[
            "D".repeat(40),
            "w".repeat(40),
            "c".repeat(40),
            "e".repeat(40),
            "missing".into(),
        ],
    )
    .await;
    // La pause annule la tâche, qui libère ensuite son créneau.
    for _ in 0..200 {
        if token.is_cancelled() && !app.state.downloads.is_running(&"d".repeat(40)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(token.is_cancelled());
    assert!(!app.state.downloads.is_running(&"d".repeat(40)));
    let d = app.state.torrents.get(&"d".repeat(40)).await.unwrap();
    assert_eq!(d.state, TorrentState::Paused);
    assert!(d.paused);
    assert_eq!(d.dlspeed, 0);
    let w = app.state.torrents.get(&"w".repeat(40)).await.unwrap();
    assert_eq!(w.state, TorrentState::Paused);
    let c = app.state.torrents.get(&"c".repeat(40)).await.unwrap();
    assert_eq!(c.state, TorrentState::Completed);
    assert!(!c.paused);
    let e = app.state.torrents.get(&"e".repeat(40)).await.unwrap();
    assert_eq!(e.state, TorrentState::Error);
    assert!(e.paused);

    resume_torrents(
        &app.state,
        &["d".repeat(40), "w".repeat(40), "missing".into()],
    )
    .await;
    let d = app.state.torrents.get(&"d".repeat(40)).await.unwrap();
    assert_eq!(d.state, TorrentState::Queued);
    assert!(!d.paused);
    let w = app.state.torrents.get(&"w".repeat(40)).await.unwrap();
    assert_eq!(w.state, TorrentState::Fetching);
    assert!(!w.paused);

    // pause/resume "all"
    pause_torrents(&app.state, &["all".to_string()]).await;
    let w = app.state.torrents.get(&"w".repeat(40)).await.unwrap();
    assert!(w.paused);
    resume_torrents(&app.state, &["all".to_string()]).await;
    let w = app.state.torrents.get(&"w".repeat(40)).await.unwrap();
    assert!(!w.paused);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retry_torrent_local_download_error_and_ready_without_files() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;

    let mut t = Torrent::default();
    t.uid = "11111111-1111-1111-1111-111111111111".into();
    t.hash = "a".repeat(40);
    t.name = "local-error".into();
    t.ad_ready = true;
    t.files_fetched = true;
    t.state = TorrentState::Error;
    t.availability = Availability::Available;
    t.error = Some("boom".into());
    t.files = vec![
        TorrentFile {
            name: "done.mkv".into(),
            rel_path: "done.mkv".into(),
            size: 100,
            selected: true,
            downloaded: 100,
            status: FileStatus::Done,
            link: "l1".into(),
            link_via: "alldebrid".into(),
            error: None,
        },
        TorrentFile {
            name: "todo.mkv".into(),
            rel_path: "todo.mkv".into(),
            size: 100,
            selected: true,
            downloaded: 10,
            status: FileStatus::Error,
            link: "l2".into(),
            link_via: "alldebrid".into(),
            error: Some("bad".into()),
        },
        file("skipped.txt", 10, false),
    ];
    insert_torrent(&app, t).await;

    retry_torrent(&app.state, &"a".repeat(40)).await.unwrap();
    let t = app.state.torrents.get(&"a".repeat(40)).await.unwrap();
    assert_eq!(t.state, TorrentState::Queued);
    assert!(t.error.is_none());
    assert_eq!(t.availability, Availability::Available);
    assert_eq!(t.files[0].status, FileStatus::Done);
    assert_eq!(t.files[1].status, FileStatus::Pending);
    assert!(t.files[1].error.is_none());
    assert_eq!(t.files[2].status, FileStatus::Skipped);

    // En pause, la relance reste en pause.
    app.state
        .torrents
        .edit(&"a".repeat(40), |t| {
            t.state = TorrentState::Error;
            t.paused = true;
            t.ad_ready = true;
            t.files_fetched = false;
        })
        .await;
    retry_torrent(&app.state, &"a".repeat(40)).await.unwrap();
    let t = app.state.torrents.get(&"a".repeat(40)).await.unwrap();
    assert_eq!(t.state, TorrentState::Paused);
    assert!(t.error.is_none());

    app.state
        .torrents
        .edit(&"a".repeat(40), |t| {
            t.paused = false;
            t.state = TorrentState::Error;
            t.ad_ready = true;
            t.files_fetched = false;
        })
        .await;
    retry_torrent(&app.state, &"a".repeat(40)).await.unwrap();
    let t = app.state.torrents.get(&"a".repeat(40)).await.unwrap();
    assert_eq!(t.state, TorrentState::Fetching);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retry_torrent_ad_restart_processing_error_and_reupload() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    mock.with_inner(|s| {
        s.insert_magnet(500, &"b".repeat(40), "expired-one", 15, vec![]);
    });

    let mut t = Torrent::default();
    t.uid = "u1".into();
    t.hash = "b".repeat(40);
    t.name = "expired-one".into();
    t.magnet = Some(format!(
        "magnet:?xt=urn:btih:{}&dn=expired-one",
        "b".repeat(40)
    ));
    t.alldebrid_id = Some(500);
    t.state = TorrentState::Error;
    t.availability = Availability::Unavailable;
    t.error = Some("no peer".into());
    insert_torrent(&app, t).await;

    retry_torrent(&app.state, &"b".repeat(40)).await.unwrap();
    let t = app.state.torrents.get(&"b".repeat(40)).await.unwrap();
    assert_eq!(t.state, TorrentState::Fetching);
    assert_eq!(t.availability, Availability::DebridDownloading);
    assert!(t.error.is_none());
    assert_eq!(t.retry_count, 1);
    assert_eq!(t.ad_status_code, 0);
    assert!(mock.with_inner(|s| s.restarted_ids.contains(&500)));

    // MAGNET_PROCESSING est considéré comme un succès (le poller retrouvera l'état).
    mock.with_inner(|s| {
        s.restart_error = Some(("MAGNET_PROCESSING".into(), "processing".into()));
    });
    app.state
        .torrents
        .edit(&"b".repeat(40), |t| {
            t.state = TorrentState::Error;
        })
        .await;
    retry_torrent(&app.state, &"b".repeat(40)).await.unwrap();
    let t = app.state.torrents.get(&"b".repeat(40)).await.unwrap();
    assert_eq!(t.state, TorrentState::Fetching);
    assert_eq!(t.retry_count, 2);

    // Autre erreur : propagée sans modification.
    mock.with_inner(|s| {
        s.restart_error = Some(("MAGNET_BOOM".into(), "boom".into()));
    });
    app.state
        .torrents
        .edit(&"b".repeat(40), |t| {
            t.state = TorrentState::Error;
        })
        .await;
    let err = retry_torrent(&app.state, &"b".repeat(40))
        .await
        .unwrap_err();
    assert!(err.contains("AllDebrid : boom"));
    assert_eq!(
        app.state.torrents.get(&"b".repeat(40)).await.unwrap().state,
        TorrentState::Error
    );

    // Magnet expiré (MAGNET_INVALID_ID) : ré-upload du magnet.
    mock.with_inner(|s| {
        s.restart_error = Some(("MAGNET_INVALID_ID".into(), "invalid".into()));
    });
    let old_id = app
        .state
        .torrents
        .get(&"b".repeat(40))
        .await
        .unwrap()
        .alldebrid_id;
    retry_torrent(&app.state, &"b".repeat(40)).await.unwrap();
    let t = app.state.torrents.get(&"b".repeat(40)).await.unwrap();
    assert!(t.ad_ready);
    assert_eq!(t.availability, Availability::Available);
    assert_ne!(t.alldebrid_id, old_id);
    assert!(t.error.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retry_torrent_without_ad_id_and_missing_cases() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;

    assert!(retry_torrent(&app.state, "unknown").await.is_err());

    // Ni magnet ni info-hash exploitable : relance impossible.
    let mut t = Torrent::default();
    t.uid = "u0".into();
    t.hash = "not-an-infohash".into();
    t.name = "no-ad".into();
    t.state = TorrentState::Error;
    insert_torrent(&app, t).await;
    let err = retry_torrent(&app.state, "not-an-infohash")
        .await
        .unwrap_err();
    assert!(err.contains("lien magnet absent"));
    // La relance est libérée même en cas d'échec.
    assert!(
        !app.state
            .torrents
            .get("not-an-infohash")
            .await
            .unwrap()
            .retrying
    );

    // Sans ID mais avec magnet : nouvel envoi sur l'entrée existante.
    let mut t = Torrent::default();
    t.uid = "u".into();
    t.hash = "c".repeat(40);
    t.name = "no-ad".into();
    t.state = TorrentState::Error;
    t.magnet = Some(format!(
        "magnet:?xt=urn:btih:{}&dn=reupload",
        "c".repeat(40)
    ));
    insert_torrent(&app, t).await;
    retry_torrent(&app.state, &"c".repeat(40)).await.unwrap();
    let t = app.state.torrents.get(&"c".repeat(40)).await.unwrap();
    assert!(t.alldebrid_id.is_some());
    assert!(t.ad_ready);
    assert_eq!(t.name, "reupload");
    assert_eq!(t.uid, "u");
    assert!(!t.retrying);

    // Jeton manquant.
    crate::test_support::clear_ad_token(&app.state).await;
    app.state
        .torrents
        .edit(&"c".repeat(40), |t| {
            t.state = TorrentState::Error;
            t.ad_ready = false;
            t.files_fetched = false;
        })
        .await;
    let err = retry_torrent(&app.state, &"c".repeat(40))
        .await
        .unwrap_err();
    assert!(err.contains("Clé API AllDebrid non configurée"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reupload_updates_existing_entry_and_keeps_unavailable_on_failure() {
    // Audit M1 : un échec transitoire du nouvel envoi donnait availability=Error
    // (plus d'auto-retry) et remettait retry_count / added_on à zéro.
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let hash = "1".repeat(40);
    insert_torrent(&app, errored_unavailable(&hash, "expired")).await;
    mock.with_inner(|s| {
        s.upload_error = Some(("MAGNET_TOO_MANY_ACTIVE".into(), "Too many".into()));
    });

    let err = retry_torrent(&app.state, &hash).await.unwrap_err();
    assert!(err.contains("trop de magnets actifs"));
    let t = app.state.torrents.get(&hash).await.unwrap();
    assert_eq!(t.state, TorrentState::Error);
    assert_eq!(t.availability, Availability::Unavailable);
    assert_eq!((t.retry_count, t.added_on), (3, 1234));
    assert_eq!(t.uid, "uid-expired");
    assert!(!t.retrying);

    // Succès : même entrée, compteur incrémenté, date d'ajout conservée.
    mock.with_inner(|s| s.upload_error = None);
    retry_torrent(&app.state, &hash).await.unwrap();
    let t = app.state.torrents.get(&hash).await.unwrap();
    assert_eq!(t.uid, "uid-expired");
    assert_eq!((t.retry_count, t.added_on), (4, 1234));
    assert_ne!(t.alldebrid_id, Some(424_242));
    assert!(t.ad_ready);
    assert!(!t.files_fetched);
    assert_ne!(t.state, TorrentState::Error);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn torrent_file_entry_is_reuploaded_from_its_infohash() {
    // Audit M2 : un torrent ajouté par .torrent (sans magnet) n'était pas relançable.
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let hash = "2".repeat(40);
    let mut t = errored_unavailable(&hash, "from-file");
    t.magnet = None;
    insert_torrent(&app, t).await;

    retry_torrent(&app.state, &hash).await.unwrap();
    let t = app.state.torrents.get(&hash).await.unwrap();
    assert!(t.ad_ready);
    assert_eq!(t.name, "from-file");
    assert_eq!(mock.with_inner(|s| s.upload_count), 1);
    assert_eq!(
        magnet_from_hash(&hash, "a b").as_deref(),
        Some(format!("magnet:?xt=urn:btih:{hash}&dn=a+b").as_str())
    );
    assert!(magnet_from_hash("zz", "x").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retry_refuses_non_error_and_concurrent_retries() {
    // Audit M5 : relance d'un torrent terminé / en cours, relances concurrentes.
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let hash = "3".repeat(40);
    let mut t = Torrent::default();
    t.uid = "u3".into();
    t.hash = hash.clone();
    t.state = TorrentState::Completed;
    t.ad_ready = true;
    t.files_fetched = true;
    t.files = vec![file("a.mkv", 10, true)];
    t.files[0].status = FileStatus::Done;
    insert_torrent(&app, t).await;

    let err = retry_torrent(&app.state, &hash).await.unwrap_err();
    assert!(err.contains("en erreur"));
    let t = app.state.torrents.get(&hash).await.unwrap();
    assert_eq!(t.state, TorrentState::Completed);
    assert_eq!(t.files[0].status, FileStatus::Done);

    for state in [TorrentState::Downloading, TorrentState::Fetching] {
        app.state.torrents.edit(&hash, |t| t.state = state).await;
        assert!(retry_torrent(&app.state, &hash).await.is_err());
        assert_eq!(app.state.torrents.get(&hash).await.unwrap().state, state);
    }

    // Relance déjà en cours (ex. bouton pendant un auto-retry).
    app.state
        .torrents
        .edit(&hash, |t| {
            t.state = TorrentState::Error;
            t.retrying = true;
        })
        .await;
    let err = retry_torrent(&app.state, &hash).await.unwrap_err();
    assert!(err.contains("déjà en cours"));
    assert_eq!(
        app.state.torrents.get(&hash).await.unwrap().state,
        TorrentState::Error
    );

    // Deux relances simultanées : une seule relance le magnet.
    let hash2 = "4".repeat(40);
    mock.with_inner(|s| {
        s.insert_magnet(900, &hash2, "concurrent", 15, vec![]);
    });
    let mut t = errored_unavailable(&hash2, "concurrent");
    t.alldebrid_id = Some(900);
    insert_torrent(&app, t).await;
    let (a, b) = tokio::join!(
        retry_torrent(&app.state, &hash2),
        auto_retry_torrent(&app.state, &hash2)
    );
    assert_eq!(a.is_ok() as u8 + b.is_ok() as u8, 1);
    assert_eq!(mock.with_inner(|s| s.restarted_ids.clone()), vec![900]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dead_debrid_links_escalate_to_magnet_restart() {
    // Audit H2 : une erreur de liens AllDebrid morts relançait le
    // téléchargement local avec les mêmes liens.
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let hash = "5".repeat(40);
    mock.with_inner(|s| {
        s.insert_magnet(901, &hash, "dead-links", 4, vec![]);
    });
    let mut t = Torrent::default();
    t.uid = "u5".into();
    t.hash = hash.clone();
    t.name = "dead-links".into();
    t.alldebrid_id = Some(901);
    t.ad_ready = true;
    t.files_fetched = true;
    t.files = vec![file("a.mkv", 10, true)];
    t.state = TorrentState::Error;
    t.availability = Availability::Available;
    t.error = Some("Déverrouillage impossible pour a.mkv : lien mort (LINK_DOWN)".into());
    insert_torrent(&app, t).await;

    retry_torrent(&app.state, &hash).await.unwrap();
    assert_eq!(mock.with_inner(|s| s.restarted_ids.clone()), vec![901]);
    let t = app.state.torrents.get(&hash).await.unwrap();
    assert_eq!(t.state, TorrentState::Fetching);
    assert!(!t.ad_ready);
    assert!(!t.files_fetched);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_is_applied_before_interrupting_the_download() {
    // Audit M4 : interrompre avant de mettre en pause laissait le planificateur
    // redémarrer le torrent entre les deux. La tâche observe l'état au moment
    // de son annulation : il doit déjà être en pause.
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let hash = "6".repeat(40);
    let mut t = Torrent::default();
    t.uid = "u6".into();
    t.hash = hash.clone();
    t.state = TorrentState::Downloading;
    t.ad_ready = true;
    t.files_fetched = true;
    insert_torrent(&app, t).await;
    let seen = Arc::new(std::sync::Mutex::new(None));
    let (state2, hash2, seen2) = (app.state.clone(), hash.clone(), seen.clone());
    app.state
        .downloads
        .reserve(&hash, 1)
        .unwrap()
        .start(|cancel| async move {
            cancel.cancelled().await;
            let t = state2.torrents.get(&hash2).await.unwrap();
            *seen2.lock().unwrap() = Some((t.state, t.paused));
        });
    pause_torrents(&app.state, std::slice::from_ref(&hash)).await;
    for _ in 0..200 {
        if seen.lock().unwrap().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(*seen.lock().unwrap(), Some((TorrentState::Paused, true)));
}
