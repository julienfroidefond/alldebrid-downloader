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
mod tests;
