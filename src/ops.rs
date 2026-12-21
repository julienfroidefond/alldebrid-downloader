//! Opérations sur les torrents : ajout/file d'attente AllDebrid (`add`) et
//! actions sur les torrents existants (`actions`).

mod actions;
mod add;

pub use actions::{
    UnknownCategory, auto_retry_torrent, delete_torrents, pause_torrents, resolve_hashes,
    resume_torrents, retry_torrent, set_category,
};
pub use add::{AddOptions, add_any, add_direct, add_torrent_file, resume_pending_ad_uploads};

#[cfg(test)]
use crate::model::{AD_CODE_NONE, Availability, FileStatus, TorrentFile, TorrentState};
#[cfg(test)]
pub(crate) use actions::delete_torrent_files;
#[cfg(test)]
pub(crate) use add::{add_magnet, magnet_from_hash};
#[cfg(test)]
use std::sync::Arc;

#[cfg(test)]
mod ops_more_tests;

#[cfg(test)]
mod ssrf_tests;
