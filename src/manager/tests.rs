use super::*;
use crate::alldebrid::AdMagnetStatus;
use crate::model::{FileStatus, TorrentFile};
use crate::test_support::{MockAd, TestApp};
use uuid::Uuid;

fn status(id: u64, code: i32) -> AdMagnetStatus {
    AdMagnetStatus {
        id,
        filename: Some("new-name".into()),
        size: Some(999),
        status: Some(format!("S{code}")),
        status_code: Some(code),
        downloaded: Some(123),
        uploaded: Some(0),
        seeders: Some(9),
        download_speed: Some(45),
        upload_speed: Some(0),
        upload_date: None,
        completion_date: Some(0),
    }
}

fn torrent(hash: &str, name: &str) -> Torrent {
    Torrent {
        uid: Uuid::new_v4().to_string(),
        hash: hash.to_string(),
        name: name.to_string(),
        ..Default::default()
    }
}

async fn insert(app: &TestApp, t: Torrent) {
    app.state.torrents.insert(t).await;
}

async fn enable_auto_retry(app: &TestApp) {
    crate::test_support::patch_config(
        &app.state,
        crate::config::ConfigPatch {
            auto_retry_unavailable: Some(true),
            auto_retry_interval_secs: Some(120),
            ..Default::default()
        },
    )
    .await;
}

fn unavailable(hash: &str, name: &str, id: u64) -> Torrent {
    let mut t = torrent(hash, name);
    t.uid = format!("uid-{name}");
    t.alldebrid_id = Some(id);
    t.state = TorrentState::Error;
    t.availability = Availability::Unavailable;
    t
}

mod retry_tests;
mod schedule_tests;
mod status_poll_tests;
