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
