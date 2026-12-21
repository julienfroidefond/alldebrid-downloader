use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_download_single_file_completes() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    mock.with_inner(|s| {
        s.register_link("https://alldebrid.com/f/single", "single.mkv", 200000, b'S');
    });
    let save = app.dir.child("downloads");
    let u = uid();
    let t = make_torrent(
        &"1".repeat(40),
        &u,
        &save,
        &save,
        &save.join("single.mkv"),
        vec![file(
            "single.mkv",
            "https://alldebrid.com/f/single",
            200000,
            true,
        )],
    );
    let hash = insert(&app, t).await;
    run_download(
        app.state.clone(),
        TorrentHandle::new(hash.clone(), u),
        "test-token".into(),
        CancellationToken::new(),
    )
    .await;

    let t = app.state.torrents.get(&hash).await.unwrap();
    assert_eq!(t.state, TorrentState::Completed);
    assert_eq!(t.availability, Availability::Available);
    assert_eq!(t.downloaded, 200000);
    assert_eq!(t.size, 200000);
    assert!(t.completion_on.is_some());
    assert!(t.error.is_none());
    assert_eq!(t.dlspeed, 0);
    assert_eq!(t.files[0].status, FileStatus::Done);
    assert_eq!(t.files[0].downloaded, 200000);

    let dest = save.join("single.mkv");
    let data = tokio::fs::read(&dest).await.unwrap();
    assert_eq!(data.len(), 200000);
    assert!(data.iter().all(|b| *b == b'S'));
    assert!(!save.join("single.mkv.part").exists());
    assert!(!part_path(&dest, &t.uid).exists());
    let reqs = mock.with_inner(|s| s.download_requests.clone());
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].0, "single.mkv");
    assert_eq!(reqs[0].1, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_download_multi_file_parallel_skips_unselected() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    mock.with_inner(|s| {
        s.register_link("https://alldebrid.com/f/ep1", "episode1.mkv", 150000, b'1');
        s.register_link("https://alldebrid.com/f/ep2", "episode2.mkv", 150000, b'2');
    });
    let save = app.dir.child("downloads");
    let show = save.join("Show");
    let u = uid();
    let t = make_torrent(
        &"2".repeat(40),
        &u,
        &save,
        &show,
        &show,
        vec![
            file("episode1.mkv", "https://alldebrid.com/f/ep1", 150000, true),
            file("episode2.mkv", "https://alldebrid.com/f/ep2", 150000, true),
            file("sample.txt", "https://alldebrid.com/f/sample", 5000, false),
        ],
    );
    let hash = insert(&app, t).await;
    run_download(
        app.state.clone(),
        TorrentHandle::new(hash.clone(), u),
        "test-token".into(),
        CancellationToken::new(),
    )
    .await;

    let t = app.state.torrents.get(&hash).await.unwrap();
    assert_eq!(t.state, TorrentState::Completed);
    assert_eq!(t.downloaded, 300000);
    assert_eq!(t.files[0].status, FileStatus::Done);
    assert_eq!(t.files[1].status, FileStatus::Done);
    assert_eq!(t.files[2].status, FileStatus::Skipped);
    let d1 = tokio::fs::read(show.join("episode1.mkv")).await.unwrap();
    let d2 = tokio::fs::read(show.join("episode2.mkv")).await.unwrap();
    assert!(d1.iter().all(|b| *b == b'1'));
    assert!(d2.iter().all(|b| *b == b'2'));
    assert!(!show.join("sample.txt").exists());
    assert_eq!(mock.with_inner(|s| s.download_requests.len()), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_download_errors_unlock_http_and_incomplete() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let save = app.dir.child("downloads");

    // 1) Lien inconnu -> échec de déverrouillage
    let u1 = uid();
    let t1 = make_torrent(
        &"3".repeat(40),
        &u1,
        &save,
        &save,
        &save.join("missing.mkv"),
        vec![file(
            "missing.mkv",
            "https://alldebrid.com/f/unknown",
            1000,
            true,
        )],
    );
    let h1 = insert(&app, t1).await;
    run_download(
        app.state.clone(),
        TorrentHandle::new(h1.clone(), u1),
        "test-token".into(),
        CancellationToken::new(),
    )
    .await;
    let s1 = app.state.torrents.get(&h1).await.unwrap();
    assert_eq!(s1.state, TorrentState::Error);
    assert!(s1.error.unwrap().contains("Déverrouillage impossible"));
    assert_eq!(s1.availability, Availability::Available);
    assert_eq!(s1.files[0].status, FileStatus::Pending);
    assert!(!save.join("missing.mkv").exists());

    // 2) Erreur HTTP 500
    mock.with_inner(|s| {
        s.register_link("https://alldebrid.com/f/fail", "fail.mkv", 1000, b'F');
        s.links
            .get_mut("https://alldebrid.com/f/fail")
            .unwrap()
            .fail = true;
    });
    let u2 = uid();
    let t2 = make_torrent(
        &"4".repeat(40),
        &u2,
        &save,
        &save,
        &save.join("fail.mkv"),
        vec![file("fail.mkv", "https://alldebrid.com/f/fail", 1000, true)],
    );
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
    assert!(s2.error.unwrap().contains("HTTP 500"));
    assert!(!save.join("fail.mkv.part").exists());

    // 3) Flux tronqué -> incomplete, le .part est conservé pour reprise
    mock.with_inner(|s| {
        s.register_link("https://alldebrid.com/f/trunc", "trunc.mkv", 200000, b'T');
        s.links
            .get_mut("https://alldebrid.com/f/trunc")
            .unwrap()
            .truncate = Some(100000);
    });
    let u3 = uid();
    let t3 = make_torrent(
        &"5".repeat(40),
        &u3,
        &save,
        &save,
        &save.join("trunc.mkv"),
        vec![file(
            "trunc.mkv",
            "https://alldebrid.com/f/trunc",
            200000,
            true,
        )],
    );
    let h3 = insert(&app, t3).await;
    run_download(
        app.state.clone(),
        TorrentHandle::new(h3.clone(), u3.clone()),
        "test-token".into(),
        CancellationToken::new(),
    )
    .await;
    let s3 = app.state.torrents.get(&h3).await.unwrap();
    assert_eq!(s3.state, TorrentState::Error);
    assert!(s3.error.unwrap().contains("incomplet"));
    assert_eq!(s3.downloaded, 100000);
    assert_eq!(s3.files[0].downloaded, 100000);
    // Le fichier partiel est propre au torrent (suffixe d'uid).
    let part_data = tokio::fs::read(part_path(&save.join("trunc.mkv"), &u3))
        .await
        .unwrap();
    assert_eq!(part_data.len(), 100000);
    assert!(!save.join("trunc.mkv").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_download_resumes_from_part_with_range() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    mock.with_inner(|s| {
        s.register_link("https://alldebrid.com/f/resume", "resume.mkv", 200000, b'R');
    });
    let save = app.dir.child("downloads");
    tokio::fs::create_dir_all(&save).await.unwrap();
    tokio::fs::write(save.join("resume.mkv.part"), vec![b'R'; 100000])
        .await
        .unwrap();
    let u = uid();
    let t = make_torrent(
        &"6".repeat(40),
        &u,
        &save,
        &save,
        &save.join("resume.mkv"),
        vec![file(
            "resume.mkv",
            "https://alldebrid.com/f/resume",
            200000,
            true,
        )],
    );
    let hash = insert(&app, t).await;
    run_download(
        app.state.clone(),
        TorrentHandle::new(hash.clone(), u),
        "test-token".into(),
        CancellationToken::new(),
    )
    .await;

    let s = app.state.torrents.get(&hash).await.unwrap();
    assert_eq!(s.state, TorrentState::Completed);
    assert_eq!(s.files[0].downloaded, 200000);
    let reqs = mock.with_inner(|s| s.download_requests.clone());
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].1.as_deref(), Some("bytes=100000-"));
    let data = tokio::fs::read(save.join("resume.mkv")).await.unwrap();
    assert_eq!(data.len(), 200000);
    assert!(data.iter().all(|b| *b == b'R'));
    assert!(!save.join("resume.mkv.part").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_download_skips_complete_file_and_renames_full_part() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let save = app.dir.child("downloads");
    tokio::fs::create_dir_all(&save).await.unwrap();
    tokio::fs::write(save.join("complete.mkv"), vec![b'C'; 1000])
        .await
        .unwrap();
    tokio::fs::write(save.join("fullpart.mkv.part"), vec![b'P'; 1000])
        .await
        .unwrap();

    let u1 = uid();
    let t1 = make_torrent(
        &"7".repeat(40),
        &u1,
        &save,
        &save,
        &save.join("complete.mkv"),
        vec![file(
            "complete.mkv",
            "https://alldebrid.com/f/not-registered",
            1000,
            true,
        )],
    );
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
    assert_eq!(s1.files[0].status, FileStatus::Done);

    let u2 = uid();
    let t2 = make_torrent(
        &"8".repeat(40),
        &u2,
        &save,
        &save,
        &save.join("fullpart.mkv"),
        vec![file(
            "fullpart.mkv",
            "https://alldebrid.com/f/not-registered",
            1000,
            true,
        )],
    );
    let h2 = insert(&app, t2).await;
    run_download(
        app.state.clone(),
        TorrentHandle::new(h2.clone(), u2),
        "test-token".into(),
        CancellationToken::new(),
    )
    .await;
    let s2 = app.state.torrents.get(&h2).await.unwrap();
    assert_eq!(s2.state, TorrentState::Completed);
    let data = tokio::fs::read(save.join("fullpart.mkv")).await.unwrap();
    assert_eq!(data, vec![b'P'; 1000]);
    assert!(!save.join("fullpart.mkv.part").exists());
    // Aucun appel de déverrouillage ni de téléchargement nécessaire.
    assert_eq!(mock.with_inner(|s| s.download_requests.len()), 0);
    assert_eq!(mock.with_inner(|s| s.unlock_calls), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_download_zero_size_file_uses_content_length() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    mock.with_inner(|s| {
        s.register_link("https://alldebrid.com/f/zero", "zero.mkv", 1234, b'Q');
    });
    let save = app.dir.child("downloads");
    let u = uid();
    let t = make_torrent(
        &"9".repeat(40),
        &u,
        &save,
        &save,
        &save.join("zero.mkv"),
        vec![file("zero.mkv", "https://alldebrid.com/f/zero", 0, true)],
    );
    let hash = insert(&app, t).await;
    run_download(
        app.state.clone(),
        TorrentHandle::new(hash.clone(), u),
        "test-token".into(),
        CancellationToken::new(),
    )
    .await;
    let s = app.state.torrents.get(&hash).await.unwrap();
    assert_eq!(s.state, TorrentState::Completed);
    assert_eq!(s.files[0].status, FileStatus::Done);
    assert_eq!(s.files[0].downloaded, 1234);
    assert_eq!(s.downloaded, 1234);
    assert_eq!(
        tokio::fs::metadata(save.join("zero.mkv"))
            .await
            .unwrap()
            .len(),
        1234
    );
}
