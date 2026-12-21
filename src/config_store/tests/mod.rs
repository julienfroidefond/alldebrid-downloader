use super::*;
use crate::config::{TokenChange, TokenUpdate};
use crate::test_support::TempDir;

fn store(dir: &TempDir, cfg: Config) -> ConfigStore {
    ConfigStore::new(cfg, dir.child("data.sqlite"), dir.child("config.json"))
}

fn persisted(dir: &TempDir) -> Config {
    crate::storage::load_config(&dir.child("data.sqlite"), &dir.child("config.json"))
}

#[tokio::test]
async fn new_normalizes_any_source() {
    let dir = TempDir::new();
    let mut cfg = Config::default();
    cfg.max_concurrent_downloads = 0;
    cfg.auto_retry_interval_secs = 5;
    let store = store(&dir, cfg);
    let cfg = store.get().await;
    assert_eq!(cfg.max_concurrent_downloads, 1);
    assert_eq!(cfg.auto_retry_interval_secs, 60);
    assert_eq!(store.read(|c| c.download_parallelism).await, 2);
}

#[tokio::test]
async fn apply_persists_valid_patch() {
    let dir = TempDir::new();
    let store = store(&dir, Config::default());
    let changes = store
        .apply(ConfigPatch {
            alldebrid_token: Some(TokenUpdate::Set("tok".into())),
            max_concurrent_downloads: Some(50),
            listen_port: Some(4321),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(changes.changed);
    assert_eq!(changes.token, Some(TokenChange::Updated));
    let mem = store.get().await;
    assert_eq!(mem.max_concurrent_downloads, 20);
    assert_eq!(persisted(&dir), mem);
    // Export legacy lisible conservé.
    let legacy = Config::load(&dir.child("config.json"));
    assert_eq!(legacy.listen_port, 4321);
    assert_eq!(legacy.alldebrid_token, "tok");
}

#[tokio::test]
async fn apply_without_change_does_not_persist() {
    let dir = TempDir::new();
    let store = store(&dir, Config::default());
    let changes = store
        .apply(ConfigPatch {
            web_username: Some("admin".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(!changes.changed);
    assert!(!dir.child("config.json").exists());
}

#[tokio::test]
async fn persistence_failure_leaves_memory_unchanged() {
    let dir = TempDir::new();
    // Un dossier à la place de la base SQLite rend l'écriture impossible.
    std::fs::create_dir_all(dir.child("data.sqlite")).unwrap();
    let store = store(&dir, Config::default());
    let err = store
        .apply(ConfigPatch {
            exclude_samples: Some(true),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(err, ConfigError::Persist(_)));
    assert!(!store.read(|c| c.exclude_samples).await);
    assert!(store.set_category("tv", "/tv").await.is_err());
    assert!(store.read(|c| c.categories.is_empty()).await);
}

#[tokio::test]
async fn categories_are_normalized_and_persisted() {
    let dir = TempDir::new();
    let store = store(&dir, Config::default());
    assert_eq!(
        store.set_category("  ", "/x").await,
        Err(ConfigError::MissingCategory)
    );
    assert_eq!(store.set_category(" tv ", "/series").await.unwrap(), "tv");
    store.set_category("movies", "").await.unwrap();
    assert_eq!(persisted(&dir).categories.len(), 2);
    assert_eq!(persisted(&dir).categories["tv"].save_path, "/series");

    store
        .remove_categories(&["tv".into(), "absent".into()])
        .await
        .unwrap();
    let cats = persisted(&dir).categories;
    assert_eq!(cats.len(), 1);
    assert!(cats.contains_key("movies"));
}

#[tokio::test]
async fn env_listen_overrides_are_never_persisted() {
    let dir = TempDir::new();
    let store = store(&dir, Config::default());
    store
        .set_listen_overrides(Some("0.0.0.0".into()), Some(8080))
        .await;
    assert_eq!(store.read(|c| c.listen_addr.clone()).await, "0.0.0.0");
    assert_eq!(store.read(|c| c.listen_port).await, 8080);

    // Une sauvegarde sans rapport conserve les valeurs persistées d'origine.
    store
        .apply(ConfigPatch {
            exclude_samples: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    let saved = persisted(&dir);
    assert!(saved.exclude_samples);
    assert_eq!(saved.listen_addr, "127.0.0.1");
    assert_eq!(saved.listen_port, crate::config::DEFAULT_LISTEN_PORT);

    // Un changement explicite est persisté.
    store
        .apply(ConfigPatch {
            listen_port: Some(4100),
            ..Default::default()
        })
        .await
        .unwrap();
    let saved = persisted(&dir);
    assert_eq!(saved.listen_port, 4100);
    assert_eq!(saved.listen_addr, "127.0.0.1");
}

#[tokio::test]
async fn locked_credentials_are_ignored_and_detected() {
    let dir = TempDir::new();
    let store = store(&dir, Config::default());
    store.set_credentials_locked(true);
    let patch = ConfigPatch {
        web_username: Some("intrus".into()),
        web_password: Some("y".repeat(12)),
        exclude_samples: Some(true),
        ..Default::default()
    };
    assert!(store.patch_touches_locked_credentials(&patch).await);
    let changes = store.apply(patch).await.unwrap();
    assert!(changes.credentials_locked_ignored);
    assert!(!changes.credentials_changed);
    assert!(changes.changed);
    assert_eq!(store.read(|c| c.web_username.clone()).await, "admin");
    assert!(store.read(|c| c.exclude_samples).await);

    // Même identifiant et mot de passe vide : pas un changement.
    let same = ConfigPatch {
        web_username: Some(" admin ".into()),
        web_password: Some(String::new()),
        ..Default::default()
    };
    assert!(!store.patch_touches_locked_credentials(&same).await);
    assert!(!store.apply(same).await.unwrap().credentials_locked_ignored);

    store.set_credentials_locked(false);
    let patch = ConfigPatch {
        web_username: Some("root".into()),
        ..Default::default()
    };
    assert!(!store.patch_touches_locked_credentials(&patch).await);
    assert!(store.apply(patch).await.unwrap().credentials_changed);
}
