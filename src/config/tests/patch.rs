use super::*;

#[test]
fn normalize_enforces_bounds_paths_categories_and_extensions() {
    let mut cfg = Config::default();
    cfg.default_save_path = "  ".into();
    cfg.max_concurrent_downloads = 0;
    cfg.download_parallelism = 99;
    cfg.ad_poll_interval_secs = 500;
    cfg.auto_retry_interval_secs = 10;
    cfg.listen_port = 0;
    cfg.allowed_extensions = vec![".MKV, mp4".into(), "mkv".into()];
    cfg.categories.insert(
        " tv ".into(),
        CategoryConfig {
            save_path: "rel/tv/../series".into(),
        },
    );
    cfg.categories.insert(
        "  ".into(),
        CategoryConfig {
            save_path: "/x".into(),
        },
    );
    cfg.categories.insert(
        "blank".into(),
        CategoryConfig {
            save_path: "   ".into(),
        },
    );
    cfg.normalize();
    assert_eq!(cfg.max_concurrent_downloads, 1);
    assert_eq!(cfg.download_parallelism, 8);
    assert_eq!(cfg.ad_poll_interval_secs, 60);
    assert_eq!(cfg.auto_retry_interval_secs, 60);
    assert_eq!(cfg.listen_port, DEFAULT_LISTEN_PORT);
    assert!(cfg.default_save_path.starts_with('/'));
    assert!(cfg.default_save_path.ends_with("downloads"));
    assert_eq!(cfg.allowed_extensions, vec!["mkv", "mp4"]);
    assert_eq!(cfg.categories.len(), 2);
    assert!(cfg.categories["tv"].save_path.ends_with("rel/series"));
    assert_eq!(cfg.categories["blank"].save_path, "");

    // Idempotent.
    let once = cfg.clone();
    cfg.normalize();
    assert_eq!(cfg, once);

    cfg.auto_retry_interval_secs = u64::MAX;
    cfg.normalize();
    assert_eq!(cfg.auto_retry_interval_secs, 7 * 24 * 3600);
}

#[test]
fn apply_patch_validates_normalizes_and_reports_changes() {
    let mut cfg = Config::default();
    cfg.alldebrid_token = "old".into();
    let changes = cfg
        .apply_patch(ConfigPatch {
            alldebrid_token: Some(TokenUpdate::Set("  new  ".into())),
            web_username: Some("  ".into()),
            default_save_path: Some(" /data/dl ".into()),
            categories: Some(vec![
                (" tv ".into(), "/series".into()),
                ("".into(), "/ignored".into()),
                ("movies".into(), " ".into()),
            ]),
            max_concurrent_downloads: Some(999),
            download_parallelism: Some(0),
            ad_poll_interval_secs: Some(0),
            auto_retry_interval_secs: Some(1),
            allowed_extensions: Some(vec![".SRT".into()]),
            listen_addr: Some("  ".into()),
            listen_port: Some(0),
            ..Default::default()
        })
        .unwrap();
    assert!(changes.changed);
    assert!(!changes.credentials_changed);
    assert_eq!(changes.token, Some(TokenChange::Updated));
    assert_eq!(cfg.alldebrid_token, "new");
    assert_eq!(cfg.web_username, "admin");
    assert_eq!(cfg.default_save_path, "/data/dl");
    assert_eq!(cfg.categories.len(), 2);
    assert_eq!(cfg.categories["tv"].save_path, "/series");
    assert_eq!(cfg.categories["movies"].save_path, "");
    assert_eq!(cfg.max_concurrent_downloads, 20);
    assert_eq!(cfg.download_parallelism, 1);
    assert_eq!(cfg.ad_poll_interval_secs, 1);
    assert_eq!(cfg.auto_retry_interval_secs, 60);
    assert_eq!(cfg.allowed_extensions, vec!["srt"]);
    assert_eq!(cfg.listen_addr, "127.0.0.1");
    assert_eq!(cfg.listen_port, 3000);

    // Même jeton, patch vide : aucun changement.
    let changes = cfg
        .apply_patch(ConfigPatch {
            alldebrid_token: Some(TokenUpdate::Set("new".into())),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(changes, ConfigChanges::default());

    let changes = cfg
        .apply_patch(ConfigPatch {
            alldebrid_token: Some(TokenUpdate::Clear),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(changes.token, Some(TokenChange::Cleared));
    assert!(cfg.alldebrid_token.is_empty());
    // Effacer un jeton déjà vide n'est pas un changement.
    let changes = cfg
        .apply_patch(ConfigPatch {
            alldebrid_token: Some(TokenUpdate::Clear),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(changes.token, None);
    assert!(!changes.changed);
}

#[test]
fn apply_patch_tracks_concurrent_limit_changes_and_direction() {
    let mut cfg = Config::default();
    assert_eq!(cfg.max_concurrent_downloads, 2);

    let changes = cfg
        .apply_patch(ConfigPatch {
            max_concurrent_downloads: Some(1),
            ..Default::default()
        })
        .unwrap();
    assert!(changes.changed);
    assert!(changes.max_concurrent_downloads_changed);
    assert!(changes.max_concurrent_downloads_decreased);

    let changes = cfg
        .apply_patch(ConfigPatch {
            max_concurrent_downloads: Some(1),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(changes, ConfigChanges::default());

    let changes = cfg
        .apply_patch(ConfigPatch {
            max_concurrent_downloads: Some(4),
            ..Default::default()
        })
        .unwrap();
    assert!(changes.changed);
    assert!(changes.max_concurrent_downloads_changed);
    assert!(!changes.max_concurrent_downloads_decreased);

    // Valeur brute au-delà des bornes : normalisée avant comparaison.
    let changes = cfg
        .apply_patch(ConfigPatch {
            max_concurrent_downloads: Some(999),
            ..Default::default()
        })
        .unwrap();
    assert!(changes.changed);
    assert!(changes.max_concurrent_downloads_changed);
    assert!(!changes.max_concurrent_downloads_decreased);
    assert_eq!(cfg.max_concurrent_downloads, 20);

    let changes = cfg
        .apply_patch(ConfigPatch {
            max_concurrent_downloads: Some(999),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(changes, ConfigChanges::default());

    let changes = cfg
        .apply_patch(ConfigPatch {
            max_concurrent_downloads: Some(0),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(cfg.max_concurrent_downloads, 1);
    assert!(changes.max_concurrent_downloads_changed);
    assert!(changes.max_concurrent_downloads_decreased);
}

#[test]
fn apply_patch_credentials_are_hashed_and_flagged() {
    let mut cfg = Config::default();
    let changes = cfg
        .apply_patch(ConfigPatch {
            web_username: Some(" boss ".into()),
            ..Default::default()
        })
        .unwrap();
    assert!(changes.credentials_changed);
    assert_eq!(cfg.web_username, "boss");

    // Mot de passe vide ignoré.
    let changes = cfg
        .apply_patch(ConfigPatch {
            web_password: Some(String::new()),
            ..Default::default()
        })
        .unwrap();
    assert!(!changes.credentials_changed);
    assert!(!cfg.has_web_password());

    let password = crate::test_support::test_password();
    let changes = cfg
        .apply_patch(ConfigPatch {
            web_password: Some(password.to_string()),
            ..Default::default()
        })
        .unwrap();
    assert!(changes.credentials_changed && changes.changed);
    assert!(cfg.web_password_hash.starts_with("$argon2"));
    assert!(cfg.verify_web_password(password));
}

#[test]
fn set_and_remove_categories() {
    let mut cfg = Config::default();
    assert_eq!(
        cfg.set_category("  ", "/x"),
        Err(ConfigError::MissingCategory)
    );
    assert_eq!(cfg.set_category(" tv ", "rel").unwrap(), "tv");
    assert!(cfg.categories["tv"].save_path.starts_with('/'));
    assert_eq!(cfg.set_category("tv", "").unwrap(), "tv");
    assert_eq!(cfg.categories["tv"].save_path, "");
    assert!(!cfg.remove_categories(&["absent".into()]));
    assert!(cfg.remove_categories(&["tv".into(), "absent".into()]));
    assert!(cfg.categories.is_empty());
}

#[test]
fn config_error_messages_are_stable() {
    assert_eq!(
        ConfigError::PasswordHash("x".into()).to_string(),
        "Hachage du mot de passe impossible : x"
    );
    assert_eq!(
        ConfigError::Persist("y".into()).to_string(),
        "Sauvegarde de la configuration impossible: y"
    );
    assert_eq!(ConfigError::MissingCategory.to_string(), "Missing category");
}

#[test]
fn listen_addr_must_be_an_ip_address() {
    let mut cfg = Config::default();
    let err = cfg
        .apply_patch(ConfigPatch {
            listen_addr: Some("not-an-ip".into()),
            listen_port: Some(4000),
            ..Default::default()
        })
        .unwrap_err();
    assert!(matches!(err, ConfigError::InvalidListenAddr(_)));
    assert!(err.is_validation());
    assert!(err.to_string().contains("not-an-ip"));
    // Patch atomique : rien n'a été appliqué.
    assert_eq!(cfg.listen_addr, DEFAULT_LISTEN_ADDR);
    assert_eq!(cfg.listen_port, DEFAULT_LISTEN_PORT);

    for ok in ["0.0.0.0", " 192.168.1.10 ", "::", "::1"] {
        cfg.apply_patch(ConfigPatch {
            listen_addr: Some(ok.into()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(cfg.listen_addr, ok.trim());
    }
    assert!(!is_valid_listen_addr("localhost"));
    assert!(!is_valid_listen_addr("0.0.0.0:3000"));
}

#[test]
fn new_password_requires_minimum_length() {
    let mut cfg = Config::default();
    let short: String = "x".repeat(MIN_PASSWORD_LEN - 1);
    let err = cfg
        .apply_patch(ConfigPatch {
            web_password: Some(short),
            ..Default::default()
        })
        .unwrap_err();
    assert_eq!(err, ConfigError::PasswordTooShort);
    assert!(err.is_validation());
    assert!(!cfg.has_web_password());
    let long: String = "y".repeat(MIN_PASSWORD_LEN);
    cfg.apply_patch(ConfigPatch {
        web_password: Some(long.clone()),
        ..Default::default()
    })
    .unwrap();
    assert!(cfg.verify_web_password(&long));
}

#[test]
fn sanitize_truncates_on_char_boundary_without_panicking() {
    // 239 octets ASCII puis un caractère de 2 octets : la coupure naïve à
    // 240 tomberait au milieu de « é ».
    let long = format!("{}é{}", "a".repeat(239), "b".repeat(50));
    let out = sanitize_component(&long);
    assert!(out.len() <= 240);
    assert!(out.starts_with(&"a".repeat(239)));
    // Emojis (4 octets) et accents, avec extension conservée.
    let emoji = format!("{}.mkv", "🎬é".repeat(80));
    let out = sanitize_component(&emoji);
    assert!(out.len() <= 240);
    assert!(out.ends_with(".mkv"));
    let mut s = "ééé".to_string();
    truncate_on_char_boundary(&mut s, 3);
    assert_eq!(s, "é");
}

#[test]
fn sanitize_handles_windows_reserved_names_and_trailing_dots() {
    assert_eq!(sanitize_component("CON"), "_CON");
    assert_eq!(sanitize_component("nul.txt"), "_nul.txt");
    assert_eq!(sanitize_component("Com1.tar.gz"), "_Com1.tar.gz");
    assert_eq!(sanitize_component("CONSOLE.mkv"), "CONSOLE.mkv");
    assert_eq!(sanitize_component("name."), "name");
    assert_eq!(sanitize_component("name. . "), "name");
}
