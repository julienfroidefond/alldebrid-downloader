use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn post_download_extraction_runs_only_for_archives() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    mock.with_inner(|s| {
        s.register_link("https://alldebrid.com/f/plain", "plain.mkv", 1000, b'M');
        s.register_link("https://alldebrid.com/f/pack", "pack.zip", 1000, b'Z');
    });
    let save = app.dir.child("downloads");

    // Extraction demandée mais aucune archive : le job se termine normalement.
    let u1 = uid();
    let mut t1 = make_torrent(
        &"c".repeat(40),
        &u1,
        &save,
        &save,
        &save.join("plain.mkv"),
        vec![file(
            "plain.mkv",
            "https://alldebrid.com/f/plain",
            1000,
            true,
        )],
    );
    t1.extract = true;
    let h1 = insert(&app, t1).await;
    run_download(
        app.state.clone(),
        TorrentHandle::new(h1.clone(), u1),
        "test-token".into(),
        CancellationToken::new(),
    )
    .await;
    let s1 = app.state.torrents.get(&h1).await.unwrap();
    assert_eq!(s1.state, TorrentState::Completed);
    assert_eq!(s1.files.len(), 1);
    assert_eq!(s1.files[0].rel_path, "plain.mkv");

    // Archive illisible : l'étape d'extraction échoue après le téléchargement.
    let u2 = uid();
    let mut t2 = make_torrent(
        &"d".repeat(40),
        &u2,
        &save,
        &save,
        &save.join("pack.zip"),
        vec![file("pack.zip", "https://alldebrid.com/f/pack", 1000, true)],
    );
    t2.extract = true;
    t2.extract_extensions = vec!["mkv".into()];
    let h2 = insert(&app, t2).await;
    run_download(
        app.state.clone(),
        TorrentHandle::new(h2.clone(), u2),
        "test-token".into(),
        CancellationToken::new(),
    )
    .await;
    let s2 = app.state.torrents.get(&h2).await.unwrap();
    assert_eq!(s2.state, TorrentState::Error);
    // Le statut d'extraction est remis à zéro : plus « extracting » à vie.
    assert_eq!(s2.ad_status, crate::model::EXTRACTION_FAILED_STATUS);
    assert!(!s2.is_extracting());
    assert!(s2.error.unwrap().contains("Extraction impossible"));
    assert_eq!(s2.files[0].status, FileStatus::Done);
    assert!(save.join("pack.zip").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unlock_retries_retryable_errors_and_handles_cancellation() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    mock.with_inner(|s| {
        s.unlock_error = Some(("LINK_TOO_MANY_DOWNLOADS".into(), "too many".into()));
    });
    let ad = app.state.alldebrid("test-token");
    let cancel = CancellationToken::new();
    let err = unlock_with_retry(&ad, "https://alldebrid.com/f/x", &cancel)
        .await
        .unwrap_err();
    assert!(err.contains("LINK_TOO_MANY_DOWNLOADS"));
    assert_eq!(mock.with_inner(|s| s.unlock_calls), 4);

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let err = unlock_with_retry(&ad, "https://alldebrid.com/f/x", &cancelled)
        .await
        .unwrap_err();
    assert_eq!(err, CANCELLED_ERR);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_download_cancelled_before_start_preserves_pending_state() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let save = app.dir.child("downloads");
    let u = uid();
    let mut t = make_torrent(
        &"a".repeat(40),
        &u,
        &save,
        &save,
        &save.join("paused.mkv"),
        vec![file(
            "paused.mkv",
            "https://alldebrid.com/f/paused",
            1000,
            true,
        )],
    );
    t.state = TorrentState::Paused;
    t.paused = true;
    let hash = insert(&app, t).await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    run_download(
        app.state.clone(),
        TorrentHandle::new(hash.clone(), u),
        "test-token".into(),
        cancel,
    )
    .await;
    let s = app.state.torrents.get(&hash).await.unwrap();
    assert_eq!(s.state, TorrentState::Paused);
    assert!(s.paused);
    assert_eq!(s.files[0].status, FileStatus::Pending);
    assert_eq!(s.downloaded, 0);
    assert!(!save.join("paused.mkv").exists());
    assert_eq!(mock.with_inner(|s| s.download_requests.len()), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spawn_download_runs_and_cleans_control_entry() {
    let mock = MockAd::start().await;
    // Le dossier du torrent doit rester dans les racines autorisées
    // (ici le dossier par défaut de l'application de test).
    let app = TestApp::with_config(&mock, Some(Config::default())).await;
    mock.with_inner(|s| {
        s.register_link("https://alldebrid.com/f/spawn", "spawn.mkv", 5000, b'W');
    });
    let save = app.dir.child("downloads");
    let u = uid();
    let t = make_torrent(
        &"b".repeat(40),
        &u,
        &save,
        &save,
        &save.join("spawn.mkv"),
        vec![file(
            "spawn.mkv",
            "https://alldebrid.com/f/spawn",
            5000,
            true,
        )],
    );
    let hash = insert(&app, t).await;
    let slot = app.state.downloads.reserve(&hash, 1).unwrap();
    spawn_download(
        app.state.clone(),
        slot,
        TorrentHandle::new(hash.clone(), u),
        "test-token".into(),
    );
    let mut done = false;
    for _ in 0..200 {
        let snapshot = app.state.torrents.get(&hash).await.unwrap();
        let finished = snapshot.state == TorrentState::Completed;
        let control_gone = !app.state.downloads.is_running(&hash);
        if finished && control_gone {
            done = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        done,
        "le téléchargement spawné aurait dû se terminer et nettoyer le contrôle"
    );
    let data = tokio::fs::read(save.join("spawn.mkv")).await.unwrap();
    assert_eq!(data.len(), 5000);
}
