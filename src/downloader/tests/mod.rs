use super::*;
use crate::config::Config;
use crate::model::{Availability, TorrentState};
use crate::test_support::{MockAd, TestApp};
use std::path::Path as StdPath;
use uuid::Uuid;

fn file(rel: &str, link: &str, size: u64, selected: bool) -> TorrentFile {
    TorrentFile {
        name: rel.to_string(),
        rel_path: rel.to_string(),
        size,
        link: link.to_string(),
        link_via: "alldebrid".to_string(),
        selected,
        downloaded: 0,
        status: if selected {
            FileStatus::Pending
        } else {
            FileStatus::Skipped
        },
        error: None,
    }
}

fn make_torrent(
    hash: &str,
    uid: &str,
    save_path: &StdPath,
    base_dir: &StdPath,
    content_path: &StdPath,
    files: Vec<TorrentFile>,
) -> Torrent {
    let total: u64 = files.iter().map(|f| f.size).sum();
    let selected: u64 = files.iter().filter(|f| f.selected).map(|f| f.size).sum();
    Torrent {
        uid: uid.to_string(),
        hash: hash.to_string(),
        name: "test-torrent".to_string(),
        ad_ready: true,
        files_fetched: true,
        save_path: save_path.to_string_lossy().to_string(),
        base_dir: base_dir.to_string_lossy().to_string(),
        content_path: content_path.to_string_lossy().to_string(),
        files,
        state: TorrentState::Downloading,
        availability: Availability::Available,
        size: selected,
        total_size: total,
        ..Default::default()
    }
}

async fn insert(app: &TestApp, t: Torrent) -> String {
    let hash = t.hash.clone();
    app.state.torrents.insert(t).await;
    hash
}

fn uid() -> String {
    Uuid::new_v4().to_string()
}

mod extract_cancel;
mod robustness;
mod run;
mod security;
