use super::*;

fn ready_queued(hash: &str, added_on: i64) -> Torrent {
    let mut t = torrent(hash, hash);
    t.state = TorrentState::Queued;
    t.ad_ready = true;
    t.files_fetched = true;
    t.added_on = added_on;
    t
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconcile_lowering_limit_pauses_newest_then_raising_resumes_oldest() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let hashes: Vec<String> = (1..=5).map(|i| i.to_string().repeat(40)).collect();
    for (idx, hash) in hashes.iter().enumerate() {
        insert(&app, ready_queued(hash, 10 + idx as i64)).await;
    }

    // Abaissement à 1 : le plus ancien reste en file, les autres sont mis en
    // pause par la limite.
    crate::test_support::patch_config(
        &app.state,
        crate::config::ConfigPatch {
            max_concurrent_downloads: Some(1),
            ..Default::default()
        },
    )
    .await;
    reconcile_download_limit(&app.state, true).await;
    let first = app.state.torrents.get(&hashes[0]).await.unwrap();
    assert_eq!(first.state, TorrentState::Queued);
    assert!(!first.paused);
    assert!(!first.paused_by_limit);
    for hash in &hashes[1..] {
        let t = app.state.torrents.get(hash).await.unwrap();
        assert_eq!(t.state, TorrentState::Paused);
        assert!(t.paused);
        assert!(t.paused_by_limit);
        assert!(t.is_limit_paused());
    }

    // Sans abaissement, une capacité pleine ne reprend personne.
    reconcile_download_limit(&app.state, false).await;
    for hash in &hashes[1..] {
        assert!(
            app.state
                .torrents
                .get(hash)
                .await
                .unwrap()
                .is_limit_paused()
        );
    }

    // Relèvement à 2 : seul le plus ancien des torrents en pause limite reprend.
    crate::test_support::patch_config(
        &app.state,
        crate::config::ConfigPatch {
            max_concurrent_downloads: Some(2),
            ..Default::default()
        },
    )
    .await;
    reconcile_download_limit(&app.state, false).await;
    let resumed = app.state.torrents.get(&hashes[1]).await.unwrap();
    assert_eq!(resumed.state, TorrentState::Queued);
    assert!(!resumed.paused);
    assert!(!resumed.paused_by_limit);
    for hash in &hashes[2..] {
        assert!(
            app.state
                .torrents
                .get(hash)
                .await
                .unwrap()
                .is_limit_paused()
        );
    }

    // Un appel répété ne dépasse pas la capacité.
    reconcile_download_limit(&app.state, false).await;
    for hash in &hashes[2..] {
        assert!(
            app.state
                .torrents
                .get(hash)
                .await
                .unwrap()
                .is_limit_paused()
        );
    }

    // Relèvement final : tous les torrents en pause limite reprennent.
    crate::test_support::patch_config(
        &app.state,
        crate::config::ConfigPatch {
            max_concurrent_downloads: Some(20),
            ..Default::default()
        },
    )
    .await;
    reconcile_download_limit(&app.state, false).await;
    for hash in &hashes {
        let t = app.state.torrents.get(hash).await.unwrap();
        assert_eq!(t.state, TorrentState::Queued);
        assert!(!t.paused);
        assert!(!t.paused_by_limit);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconcile_lowering_limit_interrupts_excess_active_downloads() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    crate::test_support::patch_config(
        &app.state,
        crate::config::ConfigPatch {
            max_concurrent_downloads: Some(4),
            ..Default::default()
        },
    )
    .await;
    let hashes: Vec<String> = (1..=4).map(|i| i.to_string().repeat(40)).collect();
    for (idx, hash) in hashes.iter().enumerate() {
        let mut t = ready_queued(hash, 10 + idx as i64);
        if idx == 0 || idx == 2 {
            t.state = TorrentState::Downloading;
        }
        insert(&app, t).await;
    }

    // Deux téléchargements actifs (le plus ancien et le troisième).
    let cancelled = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    for idx in [0usize, 2] {
        let hash = hashes[idx].clone();
        let seen = cancelled.clone();
        app.state
            .downloads
            .reserve(&hash, 4)
            .unwrap()
            .start(move |cancel| async move {
                cancel.cancelled().await;
                seen.lock().unwrap().push(hash);
            });
    }
    assert_eq!(app.state.downloads.running(), 2);

    // La limite passe à 2 : seuls les deux plus anciens (actif puis en file)
    // restent éligibles ; l'actif le plus récent et le dernier en file sont
    // mis en pause.
    crate::test_support::patch_config(
        &app.state,
        crate::config::ConfigPatch {
            max_concurrent_downloads: Some(2),
            ..Default::default()
        },
    )
    .await;
    reconcile_download_limit(&app.state, true).await;

    let kept = app.state.torrents.get(&hashes[0]).await.unwrap();
    assert_eq!(kept.state, TorrentState::Downloading);
    assert!(!kept.paused);
    assert!(!kept.paused_by_limit);
    let queued = app.state.torrents.get(&hashes[1]).await.unwrap();
    assert_eq!(queued.state, TorrentState::Queued);
    assert!(!queued.paused);
    for hash in &hashes[2..] {
        let t = app.state.torrents.get(hash).await.unwrap();
        assert_eq!(t.state, TorrentState::Paused);
        assert!(t.paused);
        assert!(t.paused_by_limit);
    }

    for _ in 0..200 {
        if app.state.downloads.running() == 1 && !cancelled.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(*cancelled.lock().unwrap(), vec![hashes[2].clone()]);
    assert_eq!(app.state.downloads.running(), 1);
    assert!(app.state.downloads.is_running(&hashes[0]));
    assert!(!app.state.downloads.is_running(&hashes[2]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconcile_resume_respects_capacity_manual_pause_and_deferred_uploads() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let active = "a".repeat(40);
    let manual = "b".repeat(40);
    let first_paused = "d".repeat(40);
    let second_paused = "e".repeat(40);
    let deferred = "f".repeat(40);

    let mut t = ready_queued(&active, 10);
    t.state = TorrentState::Downloading;
    insert(&app, t).await;

    let mut t = ready_queued(&manual, 20);
    t.state = TorrentState::Paused;
    t.paused = true;
    insert(&app, t).await;

    for (hash, added_on) in [(&first_paused, 30i64), (&second_paused, 40)] {
        let mut t = ready_queued(hash, added_on);
        t.state = TorrentState::Paused;
        t.paused = true;
        t.paused_by_limit = true;
        insert(&app, t).await;
    }

    let mut t = ready_queued(&deferred, 0);
    t.defer_ad_upload(999);
    insert(&app, t).await;

    // Capacité 2 : un actif occupe une place, un seul torrent en pause limite
    // reprend (le plus ancien). La pause manuelle et l'attente AllDebrid ne
    // sont pas touchées.
    reconcile_download_limit(&app.state, false).await;
    let active_t = app.state.torrents.get(&active).await.unwrap();
    assert_eq!(active_t.state, TorrentState::Downloading);
    let resumed = app.state.torrents.get(&first_paused).await.unwrap();
    assert_eq!(resumed.state, TorrentState::Queued);
    assert!(!resumed.paused);
    assert!(!resumed.paused_by_limit);
    let still_paused = app.state.torrents.get(&second_paused).await.unwrap();
    assert_eq!(still_paused.state, TorrentState::Paused);
    assert!(still_paused.paused_by_limit);
    let manual_t = app.state.torrents.get(&manual).await.unwrap();
    assert_eq!(manual_t.state, TorrentState::Paused);
    assert!(manual_t.paused);
    assert!(!manual_t.paused_by_limit);
    let deferred_t = app.state.torrents.get(&deferred).await.unwrap();
    assert_eq!(deferred_t.state, TorrentState::Paused);
    assert!(deferred_t.paused);
    assert!(deferred_t.ad_upload_pending);
    assert!(!deferred_t.paused_by_limit);

    // Le téléchargement actif se termine : la place libérée reprend le dernier
    // torrent en pause limite.
    app.state
        .torrents
        .edit(&active, |t| t.state = TorrentState::Completed)
        .await;
    reconcile_download_limit(&app.state, false).await;
    let resumed = app.state.torrents.get(&second_paused).await.unwrap();
    assert_eq!(resumed.state, TorrentState::Queued);
    assert!(!resumed.paused);
    assert!(!resumed.paused_by_limit);
    assert_eq!(
        app.state.torrents.get(&manual).await.unwrap().state,
        TorrentState::Paused
    );
    assert_eq!(
        app.state.torrents.get(&deferred).await.unwrap().state,
        TorrentState::Paused
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconcile_without_limit_decrease_leaves_excess_queued_torrents_queued() {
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
    let hashes: Vec<String> = (1..=3).map(|i| i.to_string().repeat(40)).collect();
    for (idx, hash) in hashes.iter().enumerate() {
        insert(&app, ready_queued(hash, 10 + idx as i64)).await;
    }

    // Boucle du gestionnaire : pas d'abaissement, donc les ajouts en file ne
    // sont pas reclassés en pause (le planificateur choisira les créneaux).
    reconcile_download_limit(&app.state, false).await;
    for hash in &hashes {
        let t = app.state.torrents.get(hash).await.unwrap();
        assert_eq!(t.state, TorrentState::Queued);
        assert!(!t.paused);
        assert!(!t.paused_by_limit);
    }
}
