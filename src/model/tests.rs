use super::*;

fn file(size: u64, downloaded: u64, selected: bool, status: FileStatus) -> TorrentFile {
    TorrentFile {
        size,
        downloaded,
        selected,
        status,
        ..Default::default()
    }
}

mod lifecycle_tests;
mod progress_tests;
