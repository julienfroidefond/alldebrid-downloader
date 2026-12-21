//! Point unique de lecture, de modification et de persistance de la configuration.
//!
//! Toute écriture passe par `apply` / `set_category` / `remove_categories` :
//! les règles (bornes, normalisation) vivent dans `Config` et la persistance
//! est faite ici, de façon atomique (l'état en mémoire n'est remplacé qu'une
//! fois la sauvegarde réussie).
//!
//! Deux réglages viennent de l'environnement et ne sont jamais persistés :
//! - les surcharges d'adresse/port d'écoute (`AD_LISTEN_ADDR` / `AD_LISTEN_PORT`) :
//!   la configuration en mémoire contient la valeur effective, mais la valeur
//!   persistée reste celle choisie par l'utilisateur ;
//! - le verrouillage des identifiants lorsqu'ils sont fournis par
//!   l'environnement (`AD_ADMIN_*`).

use crate::config::{Config, ConfigChanges, ConfigError, ConfigPatch};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::RwLock;

pub struct ConfigStore {
    inner: RwLock<Config>,
    db_path: PathBuf,
    legacy_path: PathBuf,
    /// Adresse et port d'écoute tels que persistés (hors surcharges d'environnement).
    persisted_listen: Mutex<(String, u16)>,
    /// Identifiants gérés par l'environnement : non modifiables à chaud.
    credentials_locked: AtomicBool,
}

impl ConfigStore {
    /// Construit le store ; la configuration est normalisée quelle que soit sa
    /// provenance (SQLite, fichier legacy, valeurs par défaut).
    pub fn new(mut config: Config, db_path: PathBuf, legacy_path: PathBuf) -> Self {
        config.normalize();
        Self {
            persisted_listen: Mutex::new((config.listen_addr.clone(), config.listen_port)),
            inner: RwLock::new(config),
            db_path,
            legacy_path,
            credentials_locked: AtomicBool::new(false),
        }
    }

    /// Applique les surcharges d'écoute de l'environnement à la configuration
    /// en mémoire, sans jamais les persister.
    pub async fn set_listen_overrides(&self, addr: Option<String>, port: Option<u16>) {
        let mut guard = self.inner.write().await;
        if let Some(addr) = addr {
            guard.listen_addr = addr;
        }
        if let Some(port) = port.filter(|p| *p > 0) {
            guard.listen_port = port;
        }
    }

    /// Verrouille (ou déverrouille) la modification des identifiants web.
    pub fn set_credentials_locked(&self, locked: bool) {
        self.credentials_locked.store(locked, Ordering::Relaxed);
    }

    pub fn credentials_locked(&self) -> bool {
        self.credentials_locked.load(Ordering::Relaxed)
    }

    /// Vrai si le patch modifierait des identifiants alors qu'ils sont verrouillés
    /// (un identifiant identique à l'actuel ou un mot de passe vide ne comptent pas).
    pub async fn patch_touches_locked_credentials(&self, patch: &ConfigPatch) -> bool {
        if !self.credentials_locked() {
            return false;
        }
        let password = patch.web_password.as_deref().is_some_and(|p| !p.is_empty());
        let current = self.read(|c| c.web_username.clone()).await;
        let username = patch
            .web_username
            .as_deref()
            .map(str::trim)
            .is_some_and(|u| !u.is_empty() && u != current);
        password || username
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
    ///
    /// Si les identifiants sont verrouillés, un changement d'identifiant ou de
    /// mot de passe est ignoré (`credentials_locked_ignored`) ; les appelants
    /// qui doivent le refuser explicitement utilisent
    /// `patch_touches_locked_credentials` au préalable.
    pub async fn apply(&self, mut patch: ConfigPatch) -> Result<ConfigChanges, ConfigError> {
        let mut guard = self.inner.write().await;
        let mut ignored = false;
        if self.credentials_locked() {
            if let Some(u) = patch.web_username.take() {
                let u = u.trim();
                ignored |= !u.is_empty() && u != guard.web_username;
            }
            if let Some(p) = patch.web_password.take() {
                ignored |= !p.is_empty();
            }
        }
        let mut next = guard.clone();
        let mut changes = next.apply_patch(patch)?;
        changes.credentials_locked_ignored = ignored;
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

    /// Persiste `next` puis remplace l'état courant. L'adresse et le port
    /// d'écoute ne sont écrits que s'ils ont été modifiés explicitement : une
    /// surcharge d'environnement n'est jamais recopiée dans la base.
    fn commit(&self, current: &mut Config, next: Config) -> Result<(), ConfigError> {
        let mut persisted = self.persisted_listen.lock().unwrap();
        let mut base = persisted.clone();
        if next.listen_addr != current.listen_addr {
            base.0 = next.listen_addr.clone();
        }
        if next.listen_port != current.listen_port {
            base.1 = next.listen_port;
        }
        let mut to_save = next.clone();
        to_save.listen_addr = base.0.clone();
        to_save.listen_port = base.1;
        crate::storage::save_config(&self.db_path, &self.legacy_path, &to_save)
            .map_err(|e| ConfigError::Persist(e.to_string()))?;
        *persisted = base;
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
}
