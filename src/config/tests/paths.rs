use super::*;

#[test]
fn clean_path_and_absolutize_normalize_lexically() {
    assert_eq!(
        clean_path(Path::new("/a/b/../c/./d")),
        PathBuf::from("/a/c/d")
    );
    assert_eq!(clean_path(Path::new("/../../x")), PathBuf::from("/x"));
    let abs = absolutize("some/relative/../path");
    assert!(abs.starts_with('/'));
    assert!(abs.ends_with("some/path"));
    assert_eq!(absolutize("/absolute/path"), "/absolute/path");
}

#[test]
fn safe_join_rejects_traversal_and_absolute_paths() {
    let base = Path::new("/downloads/show");
    assert_eq!(
        safe_join(base, "Season 01/ep1.mkv"),
        Some(PathBuf::from("/downloads/show/Season 01/ep1.mkv"))
    );
    assert_eq!(
        safe_join(base, "./ep.mkv"),
        Some(PathBuf::from("/downloads/show/ep.mkv"))
    );
    assert_eq!(safe_join(base, "../outside.mkv"), None);
    assert_eq!(safe_join(base, "a/../../outside"), None);
    assert_eq!(safe_join(base, "/etc/passwd"), None);
    assert_eq!(safe_join(base, ""), None);
    assert_eq!(safe_join(base, "."), None);
}

#[test]
fn allowed_roots_parsing_and_lexical_confinement() {
    assert_eq!(
        parse_allowed_roots("/mnt/a:/mnt/b/../c, relative ,,/x/"),
        vec![
            PathBuf::from("/mnt/a"),
            PathBuf::from("/mnt/c"),
            PathBuf::from("/x")
        ]
    );
    let roots = vec![PathBuf::from("/srv/media")];
    assert!(path_within_roots(Path::new("/srv/media"), &roots));
    assert!(path_within_roots(Path::new("/srv/media/tv/show"), &roots));
    assert!(!path_within_roots(Path::new("/srv/media/../etc"), &roots));
    assert!(!path_within_roots(Path::new("/srv/mediafoo"), &roots));
    assert!(!path_within_roots(Path::new("relative"), &roots));
}

#[test]
fn checked_save_path_refuses_paths_outside_allowed_roots() {
    let dir = TempDir::new();
    let mut cfg = Config::default();
    cfg.default_save_path = dir.child("dl").to_string_lossy().to_string();
    cfg.categories.insert(
        "tv".into(),
        CategoryConfig {
            save_path: dir.child("tv").to_string_lossy().to_string(),
        },
    );
    // Dossier par défaut, catégories et sous-dossiers : autorisés.
    assert!(cfg.checked_save_path("", "").is_ok());
    assert!(cfg.checked_save_path("tv", "").is_ok());
    assert!(cfg.checked_save_path("unknown", "").is_ok());
    let sub = dir.child("dl/sub/dir").to_string_lossy().to_string();
    assert_eq!(cfg.checked_save_path("", &sub).unwrap(), sub);
    // Hors racines : refusé avec un message explicite.
    let err = cfg.checked_save_path("", "/etc").unwrap_err();
    assert!(err.contains("refusé"));
    assert!(err.contains(ALLOWED_ROOTS_ENV));
    let escape = format!("{}/../outside", dir.child("dl").display());
    assert!(cfg.checked_save_path("", &escape).is_err());
    // Racines supplémentaires (AD_ALLOWED_ROOTS).
    let extra = vec![dir.child("extra")];
    let roots = cfg.allowed_roots_with(&extra);
    assert!(path_within_roots(&dir.child("extra/x"), &roots));
}

#[test]
fn confinement_resolves_symlinks_inside_roots() {
    let dir = TempDir::new();
    let root = dir.child("dl");
    let outside = dir.child("outside");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
    let roots = vec![root.clone()];
    // Lexicalement dans la racine, mais le lien mène dehors.
    assert!(!path_within_roots(&root.join("link"), &roots));
    assert!(!path_within_roots(&root.join("link/new/sub"), &roots));
    assert!(path_within_roots(&root.join("new/sub"), &roots));
}
