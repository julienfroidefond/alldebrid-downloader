use super::*;
use crate::alldebrid::AdUserInfo;
use crate::config::CategoryConfig;
use crate::model::{FileStatus, Torrent, TorrentFile};
use crate::test_support::{
    MockAd, TestApp, body_json, body_text, get_req, post_empty, post_form, post_json, send,
    test_password,
};
use uuid::Uuid;

fn torrent(hash: &str, name: &str) -> Torrent {
    Torrent {
        uid: Uuid::new_v4().to_string(),
        hash: hash.to_string(),
        name: name.to_string(),
        added_on: 100,
        last_activity: 100,
        ..Default::default()
    }
}

async fn insert(app: &TestApp, t: Torrent) {
    app.state.torrents.insert(t).await;
}

/// Fait échouer toute écriture de la configuration en base (disque plein,
/// base verrouillée…), sans toucher aux sessions.
fn break_config_persistence(app: &TestApp) {
    let conn = rusqlite::Connection::open(app.dir.child("data.sqlite")).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER fail_config_insert BEFORE INSERT ON app_config
         BEGIN SELECT RAISE(ABORT, 'écriture refusée'); END;
         CREATE TRIGGER fail_config_update BEFORE UPDATE ON app_config
         BEGIN SELECT RAISE(ABORT, 'écriture refusée'); END;",
    )
    .unwrap();
}

mod alldebrid_tests;
mod settings_tests;
mod stats_dashboard_tests;
mod ui_tests;
