use super::*;
use crate::test_support::{MockAd, TestApp};
use std::sync::atomic::Ordering;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn add_any_fetches_url_torrents_and_rejects_private_targets() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;

    // Redirection relative acceptée (cible locale autorisée uniquement en test).
    let hash = add_any(
        &app.state,
        &format!("{}/redirect.torrent", mock.base),
        opts_for_test(),
    )
    .await
    .unwrap();
    assert!(app.state.torrents.get(&hash).await.is_some());

    // En production (allow_private=false), une cible loopback/privée est refusée.
    app.state
        .allow_private_url_fetch
        .store(false, Ordering::Relaxed);
    let uploads_before = mock.with_inner(|s| s.file_upload_count);
    let err = add_any(
        &app.state,
        &format!("{}/fake.torrent", mock.base),
        opts_for_test(),
    )
    .await
    .unwrap_err();
    assert!(err.contains("privée ou locale"), "erreur inattendue: {err}");
    assert_eq!(mock.with_inner(|s| s.file_upload_count), uploads_before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn add_torrent_file_sanitizes_filename() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    add_torrent_file(
        &app.state,
        "../../evil.torrent",
        b"data".to_vec(),
        opts_for_test(),
    )
    .await
    .unwrap();
    let body = mock.with_inner(|s| s.file_upload_bodies.last().cloned().unwrap_or_default());
    let body_text = String::from_utf8_lossy(&body);
    assert!(body_text.contains("evil.torrent"));
    assert!(!body_text.contains("../"));
}

fn opts_for_test() -> AddOptions {
    AddOptions::default()
}
