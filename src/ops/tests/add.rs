use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn add_magnet_ready_fields_duplicate_and_options() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let custom_dir = app
        .dir
        .child("downloads/custom")
        .to_string_lossy()
        .to_string();
    let magnet = format!(
        "magnet:?xt=urn:btih:{}&dn=ready-add&tr=udp%3A%2F%2Ftracker.example%3A80",
        "1".repeat(40)
    );
    let o = AddOptions {
        category: "tv".into(),
        tags: " sonarr , auto,sonarr ".into(),
        save_path: custom_dir.clone(),
        paused: None,
    };
    let hash = add_magnet(&app.state, &magnet, o.clone()).await.unwrap();
    assert_eq!(hash, "1".repeat(40));
    let t = app.state.torrents.get(&hash).await.unwrap();
    assert_eq!(t.name, "ready-add");
    assert_eq!(t.magnet.as_deref(), Some(magnet.as_str()));
    assert_eq!(t.tracker, "udp://tracker.example:80");
    assert_eq!(t.category, "tv");
    assert_eq!(t.tags, "sonarr, auto");
    assert_eq!(t.save_path, custom_dir);
    assert!(t.alldebrid_id.is_some());
    assert!(t.ad_ready);
    assert_eq!(t.ad_status_code, 4);
    assert_eq!(t.availability, Availability::Available);
    assert_eq!(t.state, TorrentState::Fetching);
    assert!(!t.paused);
    assert!(t.error.is_none());
    assert_eq!(t.total_size, 200000);

    // Doublon : même hash, aucun nouvel upload.
    let again = add_magnet(&app.state, &magnet, o).await.unwrap();
    assert_eq!(again, hash);
    assert_eq!(mock.with_inner(|s| s.upload_count), 1);
    assert_eq!(app.state.torrents.list().await.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn add_magnet_paused_slow_torrent() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let magnet = format!("magnet:?xt=urn:btih:{}&dn=slow-paused", "2".repeat(40));
    let o = AddOptions {
        paused: Some(true),
        ..Default::default()
    };
    let hash = add_magnet(&app.state, &magnet, o).await.unwrap();
    let t = app.state.torrents.get(&hash).await.unwrap();
    assert!(t.paused);
    assert!(!t.ad_ready);
    assert_eq!(t.state, TorrentState::Paused);
    assert_eq!(t.availability, Availability::DebridDownloading);
    assert_eq!(t.ad_status_code, 0);
    assert_eq!(t.name, "slow-paused");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn add_magnet_errors_missing_token_invalid_and_api() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let magnet = format!("magnet:?xt=urn:btih:{}&dn=err-add", "3".repeat(40));

    // Jeton manquant : l'entrée est créée en erreur pour l'interface.
    crate::test_support::clear_ad_token(&app.state).await;
    let err = add_magnet(&app.state, &magnet, opts()).await.unwrap_err();
    assert!(err.contains("Clé API AllDebrid non configurée"));
    let t = app.state.torrents.get(&"3".repeat(40)).await.unwrap();
    assert_eq!(t.state, TorrentState::Error);
    assert_eq!(t.availability, Availability::Error);
    assert!(t.error.unwrap().contains("Clé API"));
    assert_eq!(mock.with_inner(|s| s.upload_count), 0);

    // Jeton restauré, erreur API AllDebrid.
    crate::test_support::patch_config(
        &app.state,
        crate::config::ConfigPatch {
            alldebrid_token: Some(crate::config::TokenUpdate::Set("test-token".into())),
            ..Default::default()
        },
    )
    .await;
    mock.with_inner(|s| {
        s.upload_error = Some(("MAGNET_MUST_BE_PREMIUM".into(), "premium".into()));
    });
    let err = add_magnet(&app.state, &magnet, opts()).await.unwrap_err();
    assert!(err.contains("compte premium requis"));
    let t = app.state.torrents.get(&"3".repeat(40)).await.unwrap();
    assert_eq!(t.state, TorrentState::Error);
    assert_eq!(t.availability, Availability::Error);
    // Raison interne : pas de code AllDebrid (5 serait « erreur d'upload » AllDebrid).
    assert_eq!(t.ad_status_code, AD_CODE_NONE);

    // Nouvelle tentative après suppression de l'erreur : l'entrée en erreur est remplacée.
    mock.with_inner(|s| s.upload_error = None);
    let hash = add_magnet(&app.state, &magnet, opts()).await.unwrap();
    let t = app.state.torrents.get(&hash).await.unwrap();
    assert_ne!(t.state, TorrentState::Error);
    assert!(t.error.is_none());
    assert!(t.ad_ready);

    let err = add_magnet(&app.state, "pas-un-magnet", opts())
        .await
        .unwrap_err();
    assert_eq!(err, "Lien magnet invalide");
    assert_eq!(app.state.torrents.list().await.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn add_torrent_file_success_duplicate_and_errors() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let o = AddOptions {
        category: "movies".into(),
        paused: Some(false),
        ..Default::default()
    };

    let hash = add_torrent_file(&app.state, "fake.torrent", b"abc".to_vec(), o.clone())
        .await
        .unwrap();
    assert_eq!(hash.len(), 40);
    let t = app.state.torrents.get(&hash).await.unwrap();
    assert_eq!(t.name, "file-torrent");
    assert!(t.magnet.is_none());
    assert!(t.ad_ready);
    assert_eq!(t.category, "movies");
    assert_eq!(t.availability, Availability::Available);
    assert_eq!(t.state, TorrentState::Fetching);

    // Doublon (hash non calculable localement) : renvoie le hash existant
    // sans créer une seconde entrée, et retire le magnet AllDebrid en trop.
    let first_id = t.alldebrid_id.unwrap();
    let again = add_torrent_file(&app.state, "fake.torrent", b"abc".to_vec(), o.clone())
        .await
        .unwrap();
    assert_eq!(again, hash);
    assert_eq!(app.state.torrents.list().await.len(), 1);
    let deleted = mock.with_inner(|s| s.deleted_ids.clone());
    assert_eq!(deleted.len(), 1);
    assert_ne!(deleted[0], first_id);
    assert_eq!(
        app.state.torrents.get(&hash).await.unwrap().alldebrid_id,
        Some(first_id)
    );

    mock.with_inner(|s| {
        s.file_upload_error = Some(("MAGNET_INVALID_FILE".into(), "bad torrent".into()));
    });
    let err = add_torrent_file(&app.state, "bad.torrent", vec![1, 2], o.clone())
        .await
        .unwrap_err();
    assert!(err.contains("bad torrent"));

    crate::test_support::clear_ad_token(&app.state).await;
    let err = add_torrent_file(&app.state, "x.torrent", vec![1], o)
        .await
        .unwrap_err();
    assert!(err.contains("Clé API AllDebrid non configurée"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn add_any_supports_hash_http_and_errors() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;

    let hash = add_any(&app.state, &"a".repeat(40), opts()).await.unwrap();
    assert_eq!(hash, "a".repeat(40));
    let t = app.state.torrents.get(&hash).await.unwrap();
    assert!(t.name.starts_with("Torrent aaaaaaaa"));
    assert!(t.magnet.unwrap().contains("urn:btih:aaaa"));

    let url = format!("{}/fake.torrent", mock.base);
    let hash = add_any(&app.state, &url, opts()).await.unwrap();
    let t = app.state.torrents.get(&hash).await.unwrap();
    assert_eq!(t.name, "file-torrent");

    let err = add_any(
        &app.state,
        &format!("{}/missing.torrent", mock.base),
        opts(),
    )
    .await
    .unwrap_err();
    assert!(err.contains("HTTP 404"));

    let err = add_any(&app.state, "   ", opts()).await.unwrap_err();
    assert_eq!(err, "Lien vide");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn add_refuses_save_paths_outside_allowed_roots() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let outside = app.dir.child("outside").to_string_lossy().to_string();
    let o = AddOptions {
        save_path: outside.clone(),
        ..Default::default()
    };
    let err = add_direct(
        &app.state,
        "http://127.0.0.1:9/file.bin",
        "file.bin",
        10,
        "direct",
        o.clone(),
        false,
        Vec::new(),
    )
    .await
    .unwrap_err();
    assert!(err.contains("refusé"), "{err}");
    let magnet = format!("magnet:?xt=urn:btih:{}", "9".repeat(40));
    let err = add_magnet(&app.state, &magnet, o).await.unwrap_err();
    assert!(err.contains("refusé"), "{err}");
    assert!(app.state.torrents.list().await.is_empty());
    assert_eq!(mock.with_inner(|s| s.upload_count), 0);

    // Sous-dossier du dossier par défaut : accepté.
    let inside = app.dir.child("downloads/sub").to_string_lossy().to_string();
    let hash = add_direct(
        &app.state,
        "http://127.0.0.1:9/file.bin",
        "file.bin",
        10,
        "direct",
        AddOptions {
            save_path: inside.clone(),
            ..Default::default()
        },
        false,
        Vec::new(),
    )
    .await
    .unwrap();
    assert_eq!(
        app.state.torrents.get(&hash).await.unwrap().save_path,
        inside
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn add_magnet_too_many_active_pauses_then_resumes_automatically() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    mock.with_inner(|s| {
        s.upload_error = Some(("MAGNET_TOO_MANY_ACTIVE".into(), "too many".into()));
    });
    let magnet = format!("magnet:?xt=urn:btih:{}&dn=queued-ad", "e".repeat(40));
    let hash = add_magnet(&app.state, &magnet, opts()).await.unwrap();
    let t = app.state.torrents.get(&hash).await.unwrap();
    assert!(t.ad_upload_pending);
    assert!(t.paused);
    assert_eq!(t.state, TorrentState::Paused);
    assert!(t.alldebrid_id.is_none());
    assert!(t.error.is_none());

    mock.with_inner(|s| s.upload_error = None);
    app.state
        .torrents
        .edit(&hash, |t| t.next_retry_at = None)
        .await;
    resume_pending_ad_uploads(&app.state).await;
    let t = app.state.torrents.get(&hash).await.unwrap();
    assert!(!t.ad_upload_pending);
    assert!(!t.paused);
    assert!(!t.paused_by_limit);
    assert_eq!(t.state, TorrentState::Fetching);
    assert!(t.ad_ready);
    assert!(t.alldebrid_id.is_some());
    assert!(t.error.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn add_torrent_file_too_many_active_pauses_then_resumes_automatically() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    mock.with_inner(|s| {
        s.file_upload_error = Some(("MAGNET_TOO_MANY_ACTIVE".into(), "too many".into()));
    });
    let bytes = bencoded_torrent("queued-file");
    let hash = torrent_info::info_hash(&bytes).unwrap();
    let got = add_torrent_file(&app.state, "queued-file.torrent", bytes, opts())
        .await
        .unwrap();
    assert_eq!(got, hash);
    let t = app.state.torrents.get(&hash).await.unwrap();
    assert!(t.ad_upload_pending);
    assert!(t.paused);
    assert_eq!(t.state, TorrentState::Paused);
    assert!(t.alldebrid_id.is_none());
    assert!(t.error.is_none());

    mock.with_inner(|s| s.file_upload_error = None);
    app.state
        .torrents
        .edit(&hash, |t| t.next_retry_at = None)
        .await;
    resume_pending_ad_uploads(&app.state).await;
    let t = app.state.torrents.get(&hash).await.unwrap();
    assert!(!t.ad_upload_pending);
    assert!(!t.paused);
    assert!(t.alldebrid_id.is_some());
    assert!(t.ad_ready);
    assert!(t.error.is_none());
}

#[test]
fn sha1_and_info_hash_match_reference_values() {
    let hex = |d: [u8; 20]| d.iter().map(|x| format!("{x:02x}")).collect::<String>();
    assert_eq!(
        hex(torrent_info::sha1(b"abc")),
        "a9993e364706816aba3e25717850c26c9cd0d89d"
    );
    assert_eq!(
        hex(torrent_info::sha1(b"")),
        "da39a3ee5e6b4b0d3255bfef95601890afd80709"
    );
    let long = vec![b'a'; 1000];
    assert_eq!(
        hex(torrent_info::sha1(&long)),
        "291e9a6c66994949b57ba5e650361e98fc36b1ba"
    );
    let bytes = bencoded_torrent("movie");
    let start = bytes.windows(5).position(|w| w == b"infod").unwrap() + 4;
    let expected = hex(torrent_info::sha1(&bytes[start..bytes.len() - 1]));
    assert_eq!(torrent_info::info_hash(&bytes), Some(expected));
    assert_eq!(torrent_info::info_hash(b"abc"), None);
    assert_eq!(torrent_info::info_hash(b"d4:infoi1ee"), None);
    assert_eq!(torrent_info::info_hash(b"d4:info"), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn add_torrent_file_detects_duplicates_before_upload() {
    // Audit M7 : l'upload précédait la détection du doublon (magnet orphelin).
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let bytes = bencoded_torrent("dup");
    let hash = torrent_info::info_hash(&bytes).unwrap();
    let mut t = Torrent::default();
    t.uid = "u-dup".into();
    t.hash = hash.clone();
    t.state = TorrentState::Downloading;
    insert_torrent(&app, t).await;

    let got = add_torrent_file(&app.state, "dup.torrent", bytes.clone(), opts())
        .await
        .unwrap();
    assert_eq!(got, hash);
    assert_eq!(mock.with_inner(|s| s.file_upload_count), 0);
    assert_eq!(app.state.torrents.get(&hash).await.unwrap().uid, "u-dup");

    // Doublon en erreur : remplacé, avec annulation d'un éventuel téléchargement.
    // Le mock renvoie toujours le même hash pour un .torrent : on aligne.
    let mock_hash = "abcd".repeat(10);
    let mut errored = Torrent::default();
    errored.uid = "u-err".into();
    errored.hash = mock_hash.clone();
    errored.state = TorrentState::Error;
    insert_torrent(&app, errored).await;
    app.state
        .downloads
        .reserve(&mock_hash, 1)
        .unwrap()
        .start(|cancel| async move {
            cancel.cancelled().await;
        });
    add_torrent_file(&app.state, "other.torrent", b"abc".to_vec(), opts())
        .await
        .unwrap();
    let t = app.state.torrents.get(&mock_hash).await.unwrap();
    assert_ne!(t.uid, "u-err");
    assert_ne!(t.state, TorrentState::Error);
    for _ in 0..200 {
        if !app.state.downloads.is_running(&mock_hash) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(!app.state.downloads.is_running(&mock_hash));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn add_torrent_file_without_token_creates_error_entry() {
    // Audit (bas) : aligné sur le magnet, une entrée en erreur est créée.
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    crate::test_support::clear_ad_token(&app.state).await;
    let bytes = bencoded_torrent("notoken");
    let hash = torrent_info::info_hash(&bytes).unwrap();
    let err = add_torrent_file(&app.state, "notoken.torrent", bytes, opts())
        .await
        .unwrap_err();
    assert!(err.contains("Clé API AllDebrid non configurée"));
    let t = app.state.torrents.get(&hash).await.unwrap();
    assert_eq!(t.state, TorrentState::Error);
    assert_eq!(t.availability, Availability::Error);
    assert_eq!(t.name, "notoken");
    assert_eq!(mock.with_inner(|s| s.file_upload_count), 0);
}
