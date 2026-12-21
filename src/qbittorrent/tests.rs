use super::*;
use crate::model::{FileStatus, Torrent, TorrentFile};
use crate::test_support::{
    MockAd, TestApp, body_json, body_text, get_req, post_empty, post_form, post_multipart, send,
    test_password,
};
use axum::Router;
use serde_json::Value;
use uuid::Uuid;

async fn login(router: &Router) -> String {
    let resp = send(
        router,
        post_form(
            "/api/v2/auth/login",
            None,
            &[("username", "admin"), ("password", test_password())],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()[header::CONTENT_TYPE],
        "text/plain; charset=utf-8"
    );
    let sc = resp
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(sc.starts_with("SID="));
    assert!(sc.contains("HttpOnly"));
    assert_eq!(body_text(resp).await, "Ok.");
    sc.split(';').next().unwrap().to_string()
}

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

fn file(rel: &str, size: u64, downloaded: u64, status: FileStatus, selected: bool) -> TorrentFile {
    TorrentFile {
        name: rel.to_string(),
        rel_path: rel.to_string(),
        size,
        link: format!("https://alldebrid.com/f/{rel}"),
        link_via: "alldebrid".to_string(),
        selected,
        downloaded,
        status,
        error: None,
    }
}

fn find<'a>(list: &'a Value, hash: &str) -> &'a Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|t| t["hash"] == hash)
        .unwrap_or_else(|| panic!("torrent {hash} absent"))
}

mod actions_tests;
mod add_tests;
mod app_tests;
mod info_tests;
mod sync_tests;
