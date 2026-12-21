//! Préparation de la liste de fichiers d'un torrent : aplatissement de
//! l'arborescence AllDebrid, sélection par extension et calcul des chemins.

use crate::alldebrid::AdFileNode;
use crate::config::{normalize_extensions, sanitize_component};
use crate::model::{FileStatus, TorrentFile};
use std::collections::HashSet;
use std::path::PathBuf;

pub(crate) fn flatten_ad_files(nodes: Vec<AdFileNode>, prefix: &str, out: &mut Vec<TorrentFile>) {
    for node in nodes {
        let clean = sanitize_component(&node.name);
        if clean == "_" && node.name.trim().is_empty() {
            continue;
        }
        let rel = if prefix.is_empty() {
            clean
        } else {
            format!("{prefix}/{clean}")
        };
        if let Some(entries) = node.entries {
            if !entries.is_empty() {
                flatten_ad_files(entries, &rel, out);
            }
        } else if let Some(link) = node.link {
            if link.trim().is_empty() {
                continue;
            }
            out.push(TorrentFile {
                name: rel.clone(),
                rel_path: rel,
                size: node.size.unwrap_or(0),
                link,
                link_via: "alldebrid".to_string(),
                selected: true,
                downloaded: 0,
                status: FileStatus::Pending,
                error: None,
            });
        }
    }
}

fn file_is_selected(name: &str, allowed: &[String], exclude_samples: bool) -> bool {
    let file_name = name.rsplit('/').next().unwrap_or(name);
    if exclude_samples {
        let lower = file_name.to_lowercase();
        if lower.contains("sample") {
            return false;
        }
    }
    if allowed.is_empty() {
        return true;
    }
    let ext = file_name
        .rsplit_once('.')
        .map(|(_, e)| e.to_lowercase())
        .unwrap_or_default();
    allowed.iter().any(|a| a == &ext)
}

pub(crate) fn apply_file_selection(
    files: &mut [TorrentFile],
    allowed_raw: &[String],
    exclude_samples: bool,
) {
    let allowed = normalize_extensions(allowed_raw);
    let mut any = false;
    for f in files.iter_mut() {
        let selected = file_is_selected(&f.name, &allowed, exclude_samples);
        f.selected = selected;
        f.status = if selected {
            FileStatus::Pending
        } else {
            FileStatus::Skipped
        };
        if selected {
            any = true;
        }
    }
    if !any && !files.is_empty() {
        for f in files.iter_mut() {
            f.selected = true;
            f.status = FileStatus::Pending;
        }
    }
}

/// Détermine le dossier racine (`base_dir`) et le `content_path` façon qBittorrent.
pub(crate) fn plan_paths(
    save_path: &str,
    torrent_name: &str,
    hash: &str,
    files: &[TorrentFile],
) -> (String, String) {
    let save = PathBuf::from(save_path);
    if files.is_empty() {
        return (save_path.to_string(), save_path.to_string());
    }
    if files.len() == 1 && !files[0].rel_path.contains('/') {
        let content = save.join(&files[0].rel_path);
        return (save_path.to_string(), content.to_string_lossy().to_string());
    }
    let all_nested = files.iter().all(|f| f.rel_path.contains('/'));
    if all_nested {
        let firsts: HashSet<&str> = files
            .iter()
            .filter_map(|f| f.rel_path.split_once('/').map(|(a, _)| a))
            .collect();
        if firsts.len() == 1 {
            let top = firsts.into_iter().next().unwrap_or("_");
            let content = save.join(top);
            return (save_path.to_string(), content.to_string_lossy().to_string());
        }
    }
    let folder = if torrent_name.trim().is_empty() || torrent_name.eq_ignore_ascii_case("noname") {
        format!("torrent-{}", &hash[..hash.len().min(8)])
    } else {
        sanitize_component(torrent_name)
    };
    let base = save.join(folder);
    (
        base.to_string_lossy().to_string(),
        base.to_string_lossy().to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_paths_like_qbittorrent() {
        let file = |rel: &str| TorrentFile {
            name: rel.to_string(),
            rel_path: rel.to_string(),
            selected: true,
            ..Default::default()
        };
        // Fichier unique à la racine
        let (base, content) = plan_paths("/dl", "movie", "abc", &[file("movie.mkv")]);
        assert_eq!(base, "/dl");
        assert_eq!(content, "/dl/movie.mkv");

        // Fichiers dans un dossier commun
        let (base, content) = plan_paths(
            "/dl",
            "series",
            "abc",
            &[file("Season 1/ep1.mkv"), file("Season 1/ep2.mkv")],
        );
        assert_eq!(base, "/dl");
        assert_eq!(content, "/dl/Season 1");

        // Fichiers multiples à la racine -> dossier au nom du torrent
        let (base, content) = plan_paths("/dl", "pack", "abc", &[file("a.mkv"), file("b.mkv")]);
        assert_eq!(base, "/dl/pack");
        assert_eq!(content, "/dl/pack");
    }

    #[test]
    fn file_selection_filters_and_falls_back() {
        let mut files = vec![
            TorrentFile {
                name: "ep.mkv".into(),
                rel_path: "ep.mkv".into(),
                selected: false,
                ..Default::default()
            },
            TorrentFile {
                name: "sample.mkv".into(),
                rel_path: "sample.mkv".into(),
                selected: false,
                ..Default::default()
            },
            TorrentFile {
                name: "notes.txt".into(),
                rel_path: "notes.txt".into(),
                selected: false,
                ..Default::default()
            },
        ];
        apply_file_selection(&mut files, &["mkv".to_string()], true);
        assert!(files[0].selected);
        assert!(!files[1].selected);
        assert!(!files[2].selected);
        assert_eq!(files[2].status, FileStatus::Skipped);

        // Aucun fichier ne correspond -> tout est sélectionné
        let mut files = vec![TorrentFile {
            name: "archive.rar".into(),
            rel_path: "archive.rar".into(),
            selected: false,
            ..Default::default()
        }];
        apply_file_selection(&mut files, &["mkv".to_string()], false);
        assert!(files[0].selected);
    }

    #[test]
    fn flatten_ad_files_handles_nested_folders_and_skips_empty_nodes() {
        let nodes = vec![AdFileNode {
            name: "Season 01".into(),
            size: None,
            link: None,
            entries: Some(vec![
                AdFileNode {
                    name: "ep1.mkv".into(),
                    size: Some(123),
                    link: Some("https://alldebrid.com/f/1".into()),
                    entries: None,
                },
                AdFileNode {
                    name: "Empty".into(),
                    size: None,
                    link: None,
                    entries: Some(vec![]),
                },
                AdFileNode {
                    name: "no-link.txt".into(),
                    size: Some(1),
                    link: None,
                    entries: None,
                },
                AdFileNode {
                    name: "sub/weird".into(),
                    size: None,
                    link: Some("https://alldebrid.com/f/2".into()),
                    entries: None,
                },
            ]),
        }];
        let mut out = Vec::new();
        flatten_ad_files(nodes, "", &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].rel_path, "Season 01/ep1.mkv");
        assert_eq!(out[0].size, 123);
        assert_eq!(out[0].status, FileStatus::Pending);
        assert_eq!(out[1].rel_path, "Season 01/sub_weird");
        assert_eq!(out[1].size, 0);
    }
}
