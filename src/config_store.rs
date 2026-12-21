//! Point unique de lecture, de modification et de persistance de la configuration.
//!
//! Toute écriture passe par `apply` / `set_category` / `remove_categories` :
//! les règles (bornes, normalisation) vivent dans `Config` et la persistance
//! est faite ici, de façon atomique (l'état en mémoire n'est remplacé qu'une
//! fois la sauvegarde réussie).

use crate::config::{Config, ConfigChanges, ConfigError, ConfigPatch};
use std::path::PathBuf;
use tokio::sync::RwLock;

pub struct ConfigStore {
    inner: RwLock<Config>,
    db_path: PathBuf,
    legacy_path: PathBuf,
}

impl ConfigStore {
    /// Construit le store ; la configuration est normalisée quelle que soit sa
    /// provenance (SQLite, fichier legacy, valeurs par défaut).
    pub fn new(mut config: Config, db_path: PathBuf, legacy_path: PathBuf) -> Self {
        config.normalize();
        Self {
            inner: RwLock::new(config),
            db_path,
            legacy_path,
        }
    }

    /// Copie de la configuration courante.
    pub async fn get(&self) -> Config {
        self.inner.read().await.clone()
    }

    /// Lecture ciblée sans copie complète.
    pub async fn read<R>(&self, f: impl FnOnce(&Config) -> R) -> R {
        f(&*self.inner.read().await)
    }

    /// Valide, normalise et persiste un patch. Ne sauvegarde que si la
    /// configuration a réellement changé.
    pub async fn apply(&self, patch: ConfigPatch) -> Result<ConfigChanges, ConfigError> {
        let mut guard = self.inner.write().await;
        let mut next = guard.clone();
        let changes = next.apply_patch(patch)?;
        if changes.changed {
            self.commit(&mut guard, next)?;
        }
        Ok(changes)
    }

    /// Crée ou remplace une catégorie ; retourne son nom normalisé.
    pub async fn set_category(&self, name: &str, save_path: &str) -> Result<String, ConfigError> {
        let mut guard = self.inner.write().await;
        let mut next = guard.clone();
        let name = next.set_category(name, save_path)?;
        self.commit(&mut guard, next)?;
        Ok(name)
    }

    /// Supprime des catégories (les noms inconnus sont ignorés).
    pub async fn remove_categories(&self, names: &[String]) -> Result<(), ConfigError> {
        let mut guard = self.inner.write().await;
        let mut next = guard.clone();
        if next.remove_categories(names) {
            self.commit(&mut guard, next)?;
        }
        Ok(())
    }

    fn commit(&self, current: &mut Config, next: Config) -> Result<(), ConfigError> {
        crate::storage::save_config(&self.db_path, &self.legacy_path, &next)
            .map_err(|e| ConfigError::Persist(e.to_string()))?;
        *current = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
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
}
