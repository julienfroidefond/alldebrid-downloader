use super::*;
use crate::model::Torrent;
use crate::test_support::{MockAd, TestApp};
use crate::torrent_info;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

fn opts() -> AddOptions {
    AddOptions::default()
}

fn file(rel: &str, size: u64, selected: bool) -> TorrentFile {
    TorrentFile {
        name: rel.to_string(),
        rel_path: rel.to_string(),
        size,
        link: format!("https://alldebrid.com/f/{rel}"),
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

async fn insert_torrent(app: &TestApp, t: Torrent) {
    app.state.torrents.insert(t).await;
}

fn errored_unavailable(hash: &str, name: &str) -> Torrent {
    let mut t = Torrent::default();
    t.uid = format!("uid-{name}");
    t.hash = hash.to_string();
    t.name = name.to_string();
    t.magnet = Some(format!("magnet:?xt=urn:btih:{hash}&dn={name}"));
    t.alldebrid_id = Some(424_242);
    t.state = TorrentState::Error;
    t.availability = Availability::Unavailable;
    t.error = Some("Torrent introuvable".into());
    t.added_on = 1234;
    t.retry_count = 3;
    t
}

/// Fichier .torrent minimal valide (bencode) dont l'info-hash est calculable.
fn bencoded_torrent(name: &str) -> Vec<u8> {
    format!(
        "d8:announce14:http://tracker4:infod6:lengthi10e4:name{}:{}12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaaee",
        name.len(),
        name
    )
    .into_bytes()
}

mod add_tests;
mod delete_tests;
mod retry_tests;
