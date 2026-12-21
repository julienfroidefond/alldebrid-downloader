use super::*;
use crate::model::{Availability, TorrentState};
use crate::test_support::{MockAd, TestApp};
use uuid::Uuid;

async fn try_path(app: &TestApp, rel_path: &str) -> Torrent {
    let save = app.dir.child("downloads");
    let uid = Uuid::new_v4().to_string();
    let hash = Uuid::new_v4().simple().to_string();
    let t = Torrent {
        uid: uid.clone(),
        hash: hash.clone(),
        name: "evil".into(),
        ad_ready: true,
        files_fetched: true,
        save_path: save.to_string_lossy().to_string(),
        base_dir: save.to_string_lossy().to_string(),
        content_path: save.to_string_lossy().to_string(),
        size: 10,
        total_size: 10,
        state: TorrentState::Downloading,
        availability: Availability::Available,
        files: vec![TorrentFile {
            name: rel_path.to_string(),
            rel_path: rel_path.to_string(),
            size: 10,
            link: "https://alldebrid.com/f/evil".to_string(),
            link_via: "alldebrid".to_string(),
            selected: true,
            downloaded: 0,
            status: FileStatus::Pending,
            error: None,
        }],
        ..Default::default()
    };
    app.state.torrents.insert(t).await;
    run_download(
        app.state.clone(),
        TorrentHandle::new(hash.clone(), uid),
        "test-token".into(),
        CancellationToken::new(),
    )
    .await;
    app.state.torrents.get(&hash).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_download_rejects_path_traversal_and_absolute_paths() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let outside = app.dir.child("escape.mkv");

    let t = try_path(&app, "../escape.mkv").await;
    assert_eq!(t.state, TorrentState::Error);
    assert!(t.error.unwrap().contains("Chemin de fichier invalide"));
    assert!(!outside.exists());

    let abs = app
        .dir
        .child("abs-escape.mkv")
        .to_string_lossy()
        .to_string();
    let t = try_path(&app, &abs).await;
    assert_eq!(t.state, TorrentState::Error);
    assert!(t.error.unwrap().contains("Chemin de fichier invalide"));
    assert!(!app.dir.child("abs-escape.mkv").exists());
    // Aucun déverrouillage/téléchargement n'a été tenté.
    assert_eq!(mock.with_inner(|s| s.download_requests.len()), 0);
    assert_eq!(mock.with_inner(|s| s.unlock_calls), 0);
}
