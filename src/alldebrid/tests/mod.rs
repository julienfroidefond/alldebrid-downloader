use super::*;
use crate::test_support::MockAd;

fn ad(mock: &MockAd, token: &str) -> AllDebrid {
    let client = Client::builder().user_agent("ad-test").build().unwrap();
    AllDebrid::with_base(client, token, &mock.base)
}

fn magnet(name: &str) -> String {
    let hash = format!(
        "{:040x}",
        name.bytes()
            .fold(1u64, |a, b| a.wrapping_mul(31).wrapping_add(b as u64))
    );
    format!("magnet:?xt=urn:btih:{hash}&dn={name}&tr=udp%3A%2F%2Ftracker.example%3A80")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn user_parses_fields_and_maps_errors() {
    let mock = MockAd::start().await;
    let client = ad(&mock, "test-token");
    let user = client.user().await.unwrap();
    assert_eq!(user.username, "mockuser");
    assert_eq!(user.email, "mock@example.com");
    assert!(user.is_premium);
    assert!(!user.is_trial);
    assert_eq!(user.premium_until, 1_999_999_999);
    assert_eq!(user.fidelity_points, 42);
    assert_eq!(mock.with_inner(|s| s.user_calls), 1);

    let bad = ad(&mock, "bad-token");
    let err = bad.user().await.unwrap_err();
    assert_eq!(err.code, "AUTH_BAD_APIKEY");

    mock.with_inner(|s| {
        s.user_error = Some(("AUTH_BLOCKED".into(), "Confirmez votre email".into()));
    });
    let err = client.user().await.unwrap_err();
    assert_eq!(err.code, "AUTH_BLOCKED");
    assert!(err.to_string().contains("Confirmez"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn upload_magnet_ready_slow_invalid_and_api_error() {
    let mock = MockAd::start().await;
    let client = ad(&mock, "test-token");

    let ready = client.upload_magnet(&magnet("ready-one")).await.unwrap();
    assert!(ready.ready);
    assert_eq!(ready.name, "ready-one");
    assert_eq!(ready.size, Some(200000));
    assert!(ready.id >= 100);
    assert_eq!(ready.hash.len(), 40);

    let slow = client.upload_magnet(&magnet("slow-one")).await.unwrap();
    assert!(!slow.ready);

    let invalid = client.upload_magnet("not-a-magnet").await.unwrap_err();
    assert_eq!(invalid.code, "MAGNET_INVALID_URI");

    mock.with_inner(|s| {
        s.upload_error = Some(("MAGNET_TOO_MANY_ACTIVE".into(), "Too many magnets".into()));
    });
    let err = client.upload_magnet(&magnet("other")).await.unwrap_err();
    assert_eq!(err.code, "MAGNET_TOO_MANY_ACTIVE");
    assert_eq!(mock.with_inner(|s| s.upload_count), 4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn upload_torrent_file_success_and_error() {
    let mock = MockAd::start().await;
    let client = ad(&mock, "test-token");
    let uploaded = client
        .upload_torrent_file("fake.torrent", b"torrent-content")
        .await
        .unwrap();
    assert!(uploaded.ready);
    assert_eq!(uploaded.name, "file-torrent");
    assert_eq!(uploaded.hash.len(), 40);
    let (count, body_len) = mock.with_inner(|s| {
        (
            s.file_upload_count,
            s.file_upload_bodies.first().map(|b| b.len()).unwrap_or(0),
        )
    });
    assert_eq!(count, 1);
    assert!(body_len > 0);

    mock.with_inner(|s| {
        s.file_upload_error = Some(("MAGNET_INVALID_FILE".into(), "Invalid file".into()));
    });
    let err = client
        .upload_torrent_file("bad.torrent", &[1, 2, 3])
        .await
        .unwrap_err();
    assert_eq!(err.code, "MAGNET_INVALID_FILE");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_all_individual_progression_and_errors() {
    let mock = MockAd::start().await;
    let client = ad(&mock, "test-token");
    let ready = client.upload_magnet(&magnet("ready-status")).await.unwrap();
    let slow = client.upload_magnet(&magnet("slow-status")).await.unwrap();
    // Le premier appel groupé consomme un tick : on veut encore voir l'état 1 ensuite.
    mock.with_inner(|s| {
        s.magnets.get_mut(&slow.id).unwrap().ready_after_calls = 3;
    });

    let all = client.magnet_status_all().await.unwrap();
    assert_eq!(all.len(), 2);
    let ready_item = all.iter().find(|m| m.id == ready.id).unwrap();
    assert_eq!(ready_item.status_code, Some(4));
    assert_eq!(ready_item.filename.as_deref(), Some("ready-status"));

    // Le magnet lent passe par statusCode 1 puis 4 après deux appels.
    let first = client.magnet_status(slow.id).await.unwrap().unwrap();
    assert_eq!(first.status_code, Some(1));
    assert_eq!(first.downloaded, Some(100000));
    assert_eq!(first.seeders, Some(7));
    assert_eq!(first.download_speed, Some(1024));
    let second = client.magnet_status(slow.id).await.unwrap().unwrap();
    assert_eq!(second.status_code, Some(4));
    assert_eq!(second.status.as_deref(), Some("Ready"));
    assert!(client.magnet_status(999_999).await.unwrap().is_none());

    // Réponse documentée pour un `id` : `magnets` est un objet unique.
    mock.with_inner(|s| s.status_single_as_object = true);
    let single = client.magnet_status(ready.id).await.unwrap().unwrap();
    assert_eq!(single.id, ready.id);
    assert_eq!(single.status_code, Some(4));
    assert!(client.magnet_status(999_999).await.unwrap().is_none());
    mock.with_inner(|s| s.status_single_as_object = false);

    mock.with_inner(|s| s.status_error = Some(("RATE_LIMITED".into(), "slow down".into())));
    let err = client.magnet_status_all().await.unwrap_err();
    assert_eq!(err.code, "RATE_LIMITED");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn files_tree_and_invalid_id() {
    let mock = MockAd::start().await;
    let client = ad(&mock, "test-token");
    let multi = client.upload_magnet(&magnet("multi-files")).await.unwrap();
    let files = client.magnet_files(multi.id).await.unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].name, "Season 01");
    let entries = files[0].entries.as_ref().unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].name, "episode1.mkv");
    assert_eq!(entries[0].size, Some(150000));
    assert!(
        entries[0]
            .link
            .as_deref()
            .unwrap()
            .contains("alldebrid.com/f/")
    );

    let single = client.upload_magnet(&magnet("single-file")).await.unwrap();
    let files = client.magnet_files(single.id).await.unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].name, "single-file.mkv");
    assert_eq!(files[0].size, Some(200000));

    let err = client.magnet_files(999_999).await.unwrap_err();
    assert_eq!(err.code, "MAGNET_INVALID_ID");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_and_restart_magnets() {
    let mock = MockAd::start().await;
    let client = ad(&mock, "test-token");
    let m = client.upload_magnet(&magnet("to-delete")).await.unwrap();
    client.magnet_restart(m.id).await.unwrap();
    assert_eq!(mock.with_inner(|s| s.restarted_ids.clone()), vec![m.id]);

    client.magnet_delete(m.id).await.unwrap();
    assert_eq!(mock.with_inner(|s| s.deleted_ids.clone()), vec![m.id]);
    let err = client.magnet_delete(m.id).await.unwrap_err();
    assert_eq!(err.code, "MAGNET_INVALID_ID");
    let err = client.magnet_restart(m.id).await.unwrap_err();
    assert_eq!(err.code, "MAGNET_INVALID_ID");

    mock.with_inner(|s| {
        s.restart_error = Some(("MAGNET_PROCESSING".into(), "already processing".into()));
    });
    let err = client.magnet_restart(123).await.unwrap_err();
    assert_eq!(err.code, "MAGNET_PROCESSING");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unlock_direct_delayed_and_errors() {
    let mock = MockAd::start().await;
    mock.with_inner(|s| {
        s.register_link("https://alldebrid.com/f/1", "movie.mkv", 200000, b'X');
    });
    let client = ad(&mock, "test-token");
    let url = client.unlock("https://alldebrid.com/f/1").await.unwrap();
    assert!(url.starts_with(&mock.base));
    assert!(url.contains("/dl/movie.mkv?size=200000"));

    let err = client
        .unlock("https://alldebrid.com/f/unknown")
        .await
        .unwrap_err();
    assert_eq!(err.code, "LINK_DOWN");

    mock.with_inner(|s| {
        s.unlock_error = Some(("LINK_HOST_FULL".into(), "servers full".into()));
    });
    let err = client
        .unlock("https://alldebrid.com/f/1")
        .await
        .unwrap_err();
    assert_eq!(err.code, "LINK_HOST_FULL");

    // Flux de lien retardé : /link/unlock renvoie un ID, /link/delayed fournit le lien.
    mock.with_inner(|s| {
        s.unlock_error = None;
        s.unlock_delayed = true;
        s.register_link("https://alldebrid.com/f/2", "delayed.mkv", 1234, b'Y');
    });
    let url = client.unlock("https://alldebrid.com/f/2").await.unwrap();
    assert!(url.contains("/dl/delayed.mkv?size=1234"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pin_flow_and_errors() {
    let mock = MockAd::start().await;
    let client = ad(&mock, "");
    let pin = client.pin_get().await.unwrap();
    assert_eq!(pin.pin, "ABCD");
    assert_eq!(pin.check, "check-123");
    assert_eq!(pin.expires_in, 600);
    assert!(pin.user_url.contains("ABCD"));

    let check = client.pin_check("ABCD", "check-123").await.unwrap();
    assert!(check.activated);
    assert_eq!(check.apikey.as_deref(), Some("pin-api-key"));

    mock.with_inner(|s| s.pin_activated = false);
    let check = client.pin_check("ABCD", "check-123").await.unwrap();
    assert!(!check.activated);
    assert!(check.apikey.is_none());

    mock.with_inner(|s| {
        s.pin_error = Some(("PIN_EXPIRED".into(), "expired".into()));
    });
    let err = client.pin_check("ABCD", "check-123").await.unwrap_err();
    assert_eq!(err.code, "PIN_EXPIRED");
}

#[test]
fn helpers_and_error_formatting() {
    assert!(is_retryable_unlock_error("LINK_TOO_MANY_DOWNLOADS"));
    assert!(is_retryable_unlock_error("LINK_HOST_FULL"));
    assert!(is_retryable_unlock_error("NETWORK_ERROR"));
    assert!(!is_retryable_unlock_error("LINK_DOWN"));
    assert!(!is_retryable_unlock_error("MAGNET_INVALID_ID"));

    assert!(magnet_error_message(7, "").contains("indisponible"));
    assert!(magnet_error_message(15, "").contains("aucun pair"));
    assert!(magnet_error_message(14, "").contains("tracker"));
    assert!(magnet_error_message(5, "oops").contains("oops"));
    assert!(magnet_error_message(99, "").contains("Erreur AllDebrid"));

    let e = AdError::new("CODE", "message");
    assert_eq!(e.to_string(), "message (CODE)");
    let e = AdError::new("", "message seul");
    assert_eq!(e.to_string(), "message seul");
}
