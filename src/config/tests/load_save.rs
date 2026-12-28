use super::*;

#[test]
fn defaults_are_sane() {
    let cfg = Config::default();
    assert_eq!(cfg.listen_addr, "127.0.0.1");
    assert_eq!(cfg.listen_port, 3000);
    assert_eq!(cfg.web_username, "admin");
    assert!(cfg.web_password.is_empty());
    assert!(cfg.web_password_hash.is_empty());
    assert!(!cfg.verify_web_password(test_password()));
    assert!(!cfg.has_web_password());
    assert!(cfg.alldebrid_token.is_empty());
    assert!(!cfg.default_save_path.is_empty());
    assert_eq!(cfg.max_concurrent_downloads, 2);
    assert_eq!(cfg.download_parallelism, 2);
    assert_eq!(cfg.ad_poll_interval_secs, 3);
    assert!(cfg.allowed_extensions.is_empty());
    assert!(!cfg.exclude_samples);
    assert!(!cfg.add_paused_default);
    assert!(!cfg.auto_retry_unavailable);
    assert_eq!(cfg.auto_retry_interval_secs, 3600);
    assert!(!cfg.report_failures_to_arr);
    assert_eq!(cfg.report_failure_after, DEFAULT_REPORT_FAILURE_AFTER);
    assert_eq!(cfg.arr_failure_policy(), None);
}

#[test]
fn report_failures_settings_are_bounded_and_drive_the_policy() {
    let mut cfg = Config::default();
    cfg.report_failure_after = 0;
    cfg.normalize();
    assert_eq!(cfg.report_failure_after, 1);
    cfg.report_failure_after = 999;
    cfg.normalize();
    assert_eq!(cfg.report_failure_after, MAX_AUTO_RETRIES);

    let changes = cfg
        .apply_patch(ConfigPatch {
            report_failures_to_arr: Some(true),
            report_failure_after: Some(5),
            auto_retry_unavailable: Some(true),
            ..Default::default()
        })
        .unwrap();
    assert!(changes.changed);
    assert_eq!(
        cfg.arr_failure_policy(),
        Some(ArrFailurePolicy {
            auto_retry: true,
            after: 5
        })
    );
    cfg.apply_patch(ConfigPatch {
        report_failure_after: Some(0),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(cfg.report_failure_after, 1);

    // Ancienne configuration sans les champs : valeurs par défaut.
    let old: Config = serde_json::from_str("{}").unwrap();
    assert!(!old.report_failures_to_arr);
    assert_eq!(old.report_failure_after, DEFAULT_REPORT_FAILURE_AFTER);
}

#[test]
fn load_missing_or_invalid_file_returns_defaults() {
    let dir = TempDir::new();
    let missing = dir.child("missing.json");
    let cfg = Config::load(&missing);
    assert_eq!(cfg.listen_port, 3000);

    let invalid = dir.child("invalid.json");
    std::fs::write(&invalid, "{ not json").unwrap();
    let cfg = Config::load(&invalid);
    assert_eq!(cfg.listen_port, 3000);
    assert_eq!(cfg.web_username, "admin");
}

#[test]
fn load_clamps_values_and_resolves_paths() {
    let dir = TempDir::new();
    let path = dir.child("config.json");
    let raw = serde_json::json!({
        "listen_addr": "127.0.0.1",
        "listen_port": 0,
        "default_save_path": "",
        "categories": {
            "tv": {"save_path": "relative/tv"},
            "empty": {"save_path": ""}
        },
        "max_concurrent_downloads": 999,
        "download_parallelism": 0,
        "ad_poll_interval_secs": 0,
        "auto_retry_interval_secs": 1
    });
    std::fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();
    let cfg = Config::load(&path);
    assert_eq!(cfg.listen_port, 3000);
    assert!(cfg.default_save_path.starts_with('/'));
    assert_eq!(cfg.max_concurrent_downloads, 20);
    assert_eq!(cfg.download_parallelism, 1);
    assert_eq!(cfg.ad_poll_interval_secs, 1);
    assert_eq!(cfg.auto_retry_interval_secs, 60);
    assert!(cfg.categories["tv"].save_path.starts_with('/'));
    assert!(cfg.categories["tv"].save_path.ends_with("relative/tv"));
    assert_eq!(cfg.categories["empty"].save_path, "");
}

#[test]
fn save_and_load_roundtrip_with_restricted_permissions() {
    let dir = TempDir::new();
    let path = dir.child("sub/config.json");
    let mut cfg = Config::default();
    cfg.alldebrid_token = "secret".to_string();
    cfg.categories.insert(
        "movies".to_string(),
        CategoryConfig {
            save_path: "/downloads/movies".to_string(),
        },
    );
    cfg.allowed_extensions = vec!["mkv".to_string()];
    cfg.save(&path).unwrap();
    assert!(path.exists());
    assert!(!path.with_extension("json.tmp").exists());

    let loaded = Config::load(&path);
    assert_eq!(loaded.alldebrid_token, "secret");
    assert_eq!(loaded.categories["movies"].save_path, "/downloads/movies");
    assert_eq!(loaded.allowed_extensions, vec!["mkv"]);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn resolve_save_path_precedence() {
    let mut cfg = Config::default();
    cfg.default_save_path = "/default".to_string();
    cfg.categories.insert(
        "tv".to_string(),
        CategoryConfig {
            save_path: "/series".to_string(),
        },
    );
    cfg.categories.insert(
        "empty".to_string(),
        CategoryConfig {
            save_path: "   ".to_string(),
        },
    );

    assert_eq!(cfg.resolve_save_path("tv", "/explicit"), "/explicit");
    assert_eq!(cfg.resolve_save_path("tv", "  "), "/series");
    assert_eq!(cfg.resolve_save_path("unknown", ""), "/default/unknown");
    assert_eq!(cfg.resolve_save_path("empty", ""), "/default/empty");
    assert_eq!(cfg.resolve_save_path("", ""), "/default");
    // Un chemin explicite relatif est rendu absolu.
    let rel = cfg.resolve_save_path("", "relative/dir");
    assert!(rel.starts_with('/'));
    assert!(rel.ends_with("relative/dir"));
}

#[test]
fn password_is_hashed_and_legacy_plaintext_migrates() {
    let mut cfg = Config::default();
    let configured_password = format!("{}-configured", test_password());
    cfg.set_web_password(&configured_password).unwrap();
    assert!(cfg.web_password.is_empty());
    assert!(cfg.web_password_hash.starts_with("$argon2"));
    assert!(!cfg.web_password_hash.contains(&configured_password));
    assert!(cfg.verify_web_password(&configured_password));
    assert!(!cfg.verify_web_password(test_password()));

    // Ancien fichier avec mot de passe en clair : haché au chargement.
    let dir = TempDir::new();
    let path = dir.child("legacy.json");
    let legacy_password = format!("{}-legacy", test_password());
    let legacy = serde_json::json!({
        "web_username": "admin",
        "web_password": legacy_password
    });
    std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    let loaded = Config::load(&path);
    assert!(loaded.web_password.is_empty());
    assert!(loaded.web_password_hash.starts_with("$argon2"));
    assert!(loaded.verify_web_password(&legacy_password));
    assert!(!loaded.verify_web_password(test_password()));

    // Le fichier sauvegardé ne contient jamais le mot de passe en clair.
    cfg.save(&dir.child("saved.json")).unwrap();
    let raw = std::fs::read_to_string(dir.child("saved.json")).unwrap();
    assert!(!raw.contains("web_password\""));
    assert!(!raw.contains(&configured_password));
}

#[test]
fn bootstrap_requires_environment_credentials() {
    let mut cfg = Config::default();
    let err = bootstrap_admin_credentials(&mut cfg, None, None, None).unwrap_err();
    assert!(err.contains("AD_ADMIN_USERNAME"));
    assert!(err.contains("AD_ADMIN_PASSWORD"));
    assert!(!cfg.has_web_password());

    let err = bootstrap_admin_credentials(&mut cfg, None, Some(test_password()), None).unwrap_err();
    assert!(err.contains("AD_ADMIN_USERNAME"));

    let err = bootstrap_admin_credentials(&mut cfg, Some("admin"), None, None).unwrap_err();
    assert!(err.contains("AD_ADMIN_PASSWORD_FILE"));
}

#[test]
fn bootstrap_uses_env_credentials_and_password_file() {
    let mut cfg = Config::default();
    let password = test_password();
    let res = bootstrap_admin_credentials(&mut cfg, Some(" boss "), Some(password), None).unwrap();
    assert!(res.changed && res.used_env);
    assert_eq!(cfg.web_username, "boss");
    assert!(cfg.verify_web_password(password));
    assert!(cfg.web_password.is_empty());

    // Le fichier a priorité sur AD_ADMIN_PASSWORD.
    let dir = TempDir::new();
    let file = dir.child("secret.txt");
    let file_password = format!("{}-file", test_password());
    let env_password = format!("{}-env", test_password());
    std::fs::write(&file, format!("{file_password}\n")).unwrap();
    let mut cfg = Config::default();
    let res = bootstrap_admin_credentials(
        &mut cfg,
        Some("ops"),
        Some(env_password.as_str()),
        Some(file.to_string_lossy().as_ref()),
    )
    .unwrap();
    assert!(res.used_env);
    assert!(cfg.verify_web_password(&file_password));
    assert!(!cfg.verify_web_password(&env_password));

    let mut cfg = Config::default();
    let err = bootstrap_admin_credentials(
        &mut cfg,
        None,
        None,
        Some(dir.child("missing.txt").to_string_lossy().as_ref()),
    )
    .unwrap_err();
    assert!(err.contains("AD_ADMIN_PASSWORD_FILE"));

    let empty = dir.child("empty.txt");
    std::fs::write(&empty, "\n").unwrap();
    let mut cfg = Config::default();
    assert!(
        bootstrap_admin_credentials(&mut cfg, None, None, Some(empty.to_string_lossy().as_ref()))
            .is_err()
    );
}

#[test]
fn bootstrap_environment_credentials_are_always_authoritative() {
    let legacy_password = format!("{}-legacy", test_password());
    let env_password = format!("{}-env", test_password());
    let mut custom = Config::default();
    custom.set_web_password(&legacy_password).unwrap();
    let res = bootstrap_admin_credentials(
        &mut custom,
        Some("newadmin"),
        Some(env_password.as_str()),
        None,
    )
    .unwrap();
    assert!(res.changed && res.used_env);
    assert_eq!(custom.web_username, "newadmin");
    assert!(custom.verify_web_password(&env_password));
    assert!(!custom.verify_web_password(&legacy_password));

    // Même environnement : aucun changement (pas de réécriture inutile).
    let res = bootstrap_admin_credentials(
        &mut custom,
        Some("newadmin"),
        Some(env_password.as_str()),
        None,
    )
    .unwrap();
    assert!(!res.changed);
    assert!(res.used_env);

    // Même une configuration persistée ne permet pas de démarrer sans env.
    let err = bootstrap_admin_credentials(&mut custom, None, None, None).unwrap_err();
    assert!(err.contains("AD_ADMIN_USERNAME"));
}

#[test]
fn constant_time_eq_and_empty_password_behaviour() {
    assert!(constant_time_eq("abc", "abc"));
    assert!(!constant_time_eq("abc", "abd"));
    assert!(!constant_time_eq("abc", "ab"));
    let legacy_password = format!("{}-legacy", test_password());
    let other_password = format!("{}-other", test_password());
    let empty_password = &test_password()[..0];
    let mut cfg = Config::default();
    cfg.web_password_hash.clear();
    assert!(!cfg.has_web_password());
    assert!(!cfg.verify_web_password(empty_password));
    cfg.web_password = legacy_password.clone();
    assert!(cfg.has_web_password());
    assert!(cfg.verify_web_password(&legacy_password));
    assert!(!cfg.verify_web_password(&other_password));
}

#[test]
fn config_file_is_written_atomically_and_private() {
    let dir = crate::test_support::TempDir::new();
    let path = dir.child("config.json");
    Config::default().save(&path).unwrap();
    assert!(path.exists());
    assert!(!dir.child("config.json.tmp").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
