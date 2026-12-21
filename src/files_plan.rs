//! Préparation de la liste de fichiers d'un torrent : aplatissement de
//! l'arborescence AllDebrid, sélection par extension et calcul des chemins.

use crate::alldebrid::AdFileNode;
use crate::config::{normalize_extensions, sanitize_component};
use crate::model::{FileStatus, TorrentFile};
use std::collections::HashSet;
use std::path::PathBuf;

pub(crate) fn flatten_ad_files(nodes: Vec<AdFileNode>, prefix: &str, out: &mut Vec<TorrentFile>) {
    let start = out.len();
    flatten_nodes(nodes, prefix, out);
    dedupe_case_collisions(&mut out[start..]);
}

fn flatten_nodes(nodes: Vec<AdFileNode>, prefix: &str, out: &mut Vec<TorrentFile>) {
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
                flatten_nodes(entries, &rel, out);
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

/// Rend uniques les chemins qui ne diffèrent que par la casse : sur un
/// système de fichiers insensible à la casse (SMB, NTFS, APFS…), deux fichiers
/// `Ep.mkv` et `ep.mkv` s'écraseraient. Les suivants deviennent `ep (1).mkv`…
pub(crate) fn dedupe_case_collisions(files: &mut [TorrentFile]) {
    let mut seen: HashSet<String> = HashSet::new();
    for f in files.iter() {
        seen.insert(f.rel_path.to_lowercase());
    }
    let mut kept: HashSet<String> = HashSet::new();
    for f in files.iter_mut() {
        let key = f.rel_path.to_lowercase();
        if kept.insert(key) {
            continue;
        }
        let (dir, name) = match f.rel_path.rsplit_once('/') {
            Some((d, n)) => (format!("{d}/"), n.to_string()),
            None => (String::new(), f.rel_path.clone()),
        };
        let (stem, ext) = match name.rsplit_once('.') {
            Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
            _ => (name.clone(), String::new()),
        };
        for index in 1.. {
            let candidate = format!("{dir}{stem} ({index}){ext}");
            let lower = candidate.to_lowercase();
            if !seen.contains(&lower) && kept.insert(lower.clone()) {
                seen.insert(lower);
                f.rel_path = candidate.clone();
                f.name = candidate;
                break;
            }
        }
    }
}

/// Le fichier est-il un extrait (« sample ») ? Détection par mot entier :
/// un dossier `Sample/` (ou `Samples/`) dans le chemin, ou un mot `sample`
/// délimité dans le nom (`film-sample.mkv`, `x.sample.mkv`, `sample.mkv`).
/// `The.Sampler.S01E01.mkv` n'est pas un extrait.
pub(crate) fn is_sample(path: &str) -> bool {
    let mut parts: Vec<&str> = path.split('/').collect();
    let file_name = parts.pop().unwrap_or(path);
    if parts
        .iter()
        .any(|d| d.eq_ignore_ascii_case("sample") || d.eq_ignore_ascii_case("samples"))
    {
        return true;
    }
    let stem = file_name
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(file_name);
    stem.split(|c: char| !c.is_alphanumeric())
        .any(|token| token.eq_ignore_ascii_case("sample"))
}

fn extension_matches(name: &str, allowed: &[String]) -> bool {
    if allowed.is_empty() {
        return true;
    }
    let file_name = name.rsplit('/').next().unwrap_or(name);
    let ext = file_name
        .rsplit_once('.')
        .map(|(_, e)| e.to_lowercase())
        .unwrap_or_default();
    allowed.iter().any(|a| a == &ext)
}

/// Sélectionne les fichiers à télécharger : extensions autorisées, extraits
/// exclus si demandé. Si aucune extension ne correspond, on se replie sur
/// « tous les fichiers » — mais l'exclusion des extraits s'applique toujours.
pub(crate) fn apply_file_selection(
    files: &mut [TorrentFile],
    allowed_raw: &[String],
    exclude_samples: bool,
) {
    let allowed = normalize_extensions(allowed_raw);
    let excluded = |f: &TorrentFile| exclude_samples && is_sample(&f.name);
    let any_match = files
        .iter()
        .any(|f| !excluded(f) && extension_matches(&f.name, &allowed));
    for f in files.iter_mut() {
        let selected = !excluded(f) && (!any_match || extension_matches(&f.name, &allowed));
        f.selected = selected;
        f.status = if selected {
            FileStatus::Pending
        } else {
            FileStatus::Skipped
        };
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
        format!("torrent-{}", hash.chars().take(8).collect::<String>())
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

    fn named(rel: &str) -> TorrentFile {
        TorrentFile {
            name: rel.into(),
            rel_path: rel.into(),
            ..Default::default()
        }
    }

    #[test]
    fn sample_detection_uses_whole_words_and_folders() {
        assert!(is_sample("Movie-sample.mkv"));
        assert!(is_sample("Movie.sample.mkv"));
        assert!(is_sample("sample.mkv"));
        assert!(is_sample("Show/Sample/ep.mkv"));
        assert!(is_sample("Show/samples/ep.mkv"));
        assert!(!is_sample("The.Sampler.S01E01.mkv"));
        assert!(!is_sample("Sampler/ep.mkv"));
        assert!(!is_sample("Show/Samplers.Guide.mkv"));
    }

    #[test]
    fn fallback_selection_still_excludes_samples() {
        // Aucune extension ne correspond : repli sur tout, sauf les extraits.
        let mut files = vec![
            named("pack.rar"),
            named("Sample/pack-sample.rar"),
            named("The.Sampler.S01E01.rar"),
        ];
        apply_file_selection(&mut files, &["mkv".to_string()], true);
        assert!(files[0].selected);
        assert!(!files[1].selected);
        assert_eq!(files[1].status, FileStatus::Skipped);
        assert!(files[2].selected);

        // Un extrait seul ne suffit pas à éviter le repli.
        let mut files = vec![named("x-sample.mkv"), named("notes.txt")];
        apply_file_selection(&mut files, &["mkv".to_string()], true);
        assert!(!files[0].selected);
        assert!(files[1].selected);
    }

    #[test]
    fn case_collisions_get_unique_names() {
        let mut out = Vec::new();
        let node = |name: &str, link: &str| AdFileNode {
            name: name.into(),
            size: Some(1),
            link: Some(link.into()),
            entries: None,
        };
        flatten_ad_files(
            vec![
                node("Ep.mkv", "https://alldebrid.com/f/1"),
                node("ep.mkv", "https://alldebrid.com/f/2"),
                node("EP.MKV", "https://alldebrid.com/f/3"),
                node("ep (1).mkv", "https://alldebrid.com/f/4"),
            ],
            "",
            &mut out,
        );
        let paths: Vec<_> = out.iter().map(|f| f.rel_path.as_str()).collect();
        assert_eq!(
            paths,
            vec!["Ep.mkv", "ep (2).mkv", "EP (3).MKV", "ep (1).mkv"]
        );
        let lower: HashSet<String> = paths.iter().map(|p| p.to_lowercase()).collect();
        assert_eq!(lower.len(), 4);
    }

    #[test]
    fn flatten_survives_long_multibyte_names() {
        let mut out = Vec::new();
        flatten_ad_files(
            vec![AdFileNode {
                name: format!("{}é.mkv", "a".repeat(239)),
                size: Some(1),
                link: Some("https://alldebrid.com/f/1".into()),
                entries: None,
            }],
            "",
            &mut out,
        );
        assert_eq!(out.len(), 1);
        assert!(out[0].rel_path.len() <= 240);
    }
}
