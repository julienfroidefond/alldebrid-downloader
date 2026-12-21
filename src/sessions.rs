//! Authentification web : sessions persistées (table `web_sessions` via
//! `storage`), limitation des tentatives de connexion et déduplication des
//! journaux de connexion réussie.

use crate::model::now;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use uuid::Uuid;

/// Durée de vie d'une session web.
const SESSION_TTL_SECS: i64 = 30 * 24 * 3600;

const LOGIN_WINDOW_SECS: i64 = 600;
const LOGIN_MAX_FAILURES: u32 = 5;
const LOGIN_LOCK_BASE_SECS: i64 = 60;
const LOGIN_LOCK_MAX_SECS: i64 = 900;
const LOGIN_SUCCESS_LOG_DEDUP_SECS: i64 = 5;

#[derive(Clone, Debug, Default)]
struct LoginAttempt {
    failures: u32,
    first_failure_at: i64,
    locked_until: i64,
}

pub struct Sessions {
    db_path: PathBuf,
    login_attempts: Mutex<HashMap<String, LoginAttempt>>,
    recent_login_success_logs: Mutex<HashMap<String, i64>>,
}

impl Sessions {
    /// Le schéma doit avoir été créé par `storage::init`.
    pub fn new(db_path: PathBuf) -> Self {
        Self {
            db_path,
            login_attempts: Mutex::new(HashMap::new()),
            recent_login_success_logs: Mutex::new(HashMap::new()),
        }
    }

    /// Crée une session persistée et renvoie son jeton.
    pub async fn create_session(&self) -> String {
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let now_ts = now();
        let path = self.db_path.clone();
        let stored_token = token.clone();
        let _ = tokio::task::spawn_blocking(move || {
            crate::storage::insert_session(&path, &stored_token, now_ts + SESSION_TTL_SECS, now_ts);
        })
        .await;
        token
    }

    pub async fn is_session_valid(&self, token: &str) -> bool {
        let path = self.db_path.clone();
        let token = token.to_owned();
        tokio::task::spawn_blocking(move || crate::storage::session_expiry(&path, &token))
            .await
            .ok()
            .flatten()
            .is_some_and(|expires| expires > now())
    }

    pub async fn drop_session(&self, token: &str) {
        let path = self.db_path.clone();
        let token = token.to_owned();
        let _ = tokio::task::spawn_blocking(move || crate::storage::delete_session(&path, &token))
            .await;
    }

    /// Révoque toutes les sessions sauf `current` (toutes si `None`).
    pub async fn revoke_other_sessions(&self, current: Option<&str>) {
        let path = self.db_path.clone();
        let current = current.map(str::to_owned);
        let _ = tokio::task::spawn_blocking(move || {
            crate::storage::delete_sessions_except(&path, current.as_deref());
        })
        .await;
    }

    /// Retourne le nombre de secondes avant autorisation de nouvelle tentative,
    /// si la clé (ip + utilisateur) est temporairement bloquée.
    pub fn login_retry_after(&self, key: &str) -> Option<i64> {
        let mut attempts = self.login_attempts.lock().unwrap();
        let now_ts = now();
        let entry = attempts.get(key)?;
        if entry.locked_until > now_ts {
            Some(entry.locked_until - now_ts)
        } else {
            if entry.locked_until != 0 {
                attempts.remove(key);
            }
            None
        }
    }

    /// Enregistre un échec de connexion et applique un verrouillage progressif.
    pub fn record_login_failure(&self, key: &str) {
        let mut attempts = self.login_attempts.lock().unwrap();
        let now_ts = now();
        if attempts.len() > 1024 {
            attempts.retain(|_, a| now_ts - a.first_failure_at < 3600);
        }
        let entry = attempts.entry(key.to_string()).or_default();
        if entry.locked_until != 0 && entry.locked_until <= now_ts {
            *entry = LoginAttempt::default();
        }
        if entry.first_failure_at == 0 || now_ts - entry.first_failure_at > LOGIN_WINDOW_SECS {
            entry.failures = 0;
            entry.first_failure_at = now_ts;
        }
        entry.failures = entry.failures.saturating_add(1);
        if entry.failures >= LOGIN_MAX_FAILURES {
            let extra = (entry.failures - LOGIN_MAX_FAILURES).min(4);
            let lock = (LOGIN_LOCK_BASE_SECS << extra).min(LOGIN_LOCK_MAX_SECS);
            entry.locked_until = now_ts + lock;
        }
    }

    /// Une connexion réussie réinitialise le compteur d'échecs de la clé.
    pub fn record_login_success(&self, key: &str) {
        self.login_attempts.lock().unwrap().remove(key);
    }

    /// Indique si une connexion réussie doit apparaître dans le journal d'activité.
    ///
    /// Les clients peuvent ouvrir de nouvelles sessions, mais des requêtes
    /// identiques répétées sur une courte fenêtre ne doivent pas inonder le journal.
    pub fn should_log_login_success(&self, key: &str) -> bool {
        let now_ts = now();
        let mut recent = self.recent_login_success_logs.lock().unwrap();
        recent.retain(|_, ts| now_ts.saturating_sub(*ts) < LOGIN_SUCCESS_LOG_DEDUP_SECS);
        if recent
            .get(key)
            .is_some_and(|ts| now_ts.saturating_sub(*ts) < LOGIN_SUCCESS_LOG_DEDUP_SECS)
        {
            return false;
        }
        recent.insert(key.to_string(), now_ts);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    fn sessions(dir: &TempDir) -> Sessions {
        let path = dir.child("data.sqlite");
        crate::storage::init(&path);
        Sessions::new(path)
    }

    #[tokio::test]
    async fn sessions_create_validate_and_expire() {
        let dir = TempDir::new();
        let sessions = sessions(&dir);
        assert!(!sessions.is_session_valid("nope").await);

        let token = sessions.create_session().await;
        assert!(sessions.is_session_valid(&token).await);
        sessions.drop_session(&token).await;
        assert!(!sessions.is_session_valid(&token).await);

        // Session expirée : refusée, puis purgée à la création suivante.
        let path = dir.child("data.sqlite");
        crate::storage::insert_session(&path, "old", now() - 10, now() - 20);
        assert!(!sessions.is_session_valid("old").await);
        sessions.create_session().await;
        assert!(crate::storage::session_expiry(&path, "old").is_none());
    }

    #[tokio::test]
    async fn sessions_survive_restart() {
        let dir = TempDir::new();
        let token = sessions(&dir).create_session().await;
        assert!(sessions(&dir).is_session_valid(&token).await);
    }

    #[tokio::test]
    async fn revoke_other_sessions_keeps_only_current() {
        let dir = TempDir::new();
        let sessions = sessions(&dir);
        let keep = sessions.create_session().await;
        let other = sessions.create_session().await;
        sessions.revoke_other_sessions(Some(&keep)).await;
        assert!(sessions.is_session_valid(&keep).await);
        assert!(!sessions.is_session_valid(&other).await);

        sessions.revoke_other_sessions(None).await;
        assert!(!sessions.is_session_valid(&keep).await);
    }

    #[test]
    fn login_attempts_lock_progressively_and_reset() {
        let dir = TempDir::new();
        let state = sessions(&dir);
        let key = "1.2.3.4|admin";
        assert!(state.login_retry_after(key).is_none());

        for _ in 0..4 {
            state.record_login_failure(key);
            assert!(state.login_retry_after(key).is_none());
        }
        state.record_login_failure(key);
        let first = state.login_retry_after(key).unwrap();
        assert!(first > 0 && first <= 60);
        state.record_login_failure(key);
        let second = state.login_retry_after(key).unwrap();
        assert!(
            second >= 120,
            "verrouillage progressif attendu, got {second}"
        );

        // Une autre clé (IP) n'est pas affectée.
        state.record_login_failure("5.6.7.8|admin");
        assert!(state.login_retry_after("5.6.7.8|admin").is_none());

        // Succès : réinitialisation.
        state.record_login_success(key);
        assert!(state.login_retry_after(key).is_none());

        // Verrouillage expiré : nettoyé automatiquement.
        for _ in 0..5 {
            state.record_login_failure(key);
        }
        assert!(state.login_retry_after(key).is_some());
        {
            let mut attempts = state.login_attempts.lock().unwrap();
            let entry = attempts.get_mut(key).unwrap();
            entry.locked_until = now() - 1;
        }
        assert!(state.login_retry_after(key).is_none());
        assert!(!state.login_attempts.lock().unwrap().contains_key(key));

        // Fenêtre expirée : les échecs repartent de zéro.
        let key2 = "9.9.9.9|admin";
        for _ in 0..4 {
            state.record_login_failure(key2);
        }
        {
            let mut attempts = state.login_attempts.lock().unwrap();
            attempts.get_mut(key2).unwrap().first_failure_at = now() - LOGIN_WINDOW_SECS - 10;
        }
        state.record_login_failure(key2);
        assert!(state.login_retry_after(key2).is_none());
        assert_eq!(state.login_attempts.lock().unwrap()[key2].failures, 1);
    }

    #[test]
    fn successful_login_logs_are_deduplicated_per_client_key() {
        let dir = TempDir::new();
        let state = sessions(&dir);

        assert!(state.should_log_login_success("127.0.0.1|admin"));
        assert!(!state.should_log_login_success("127.0.0.1|admin"));
        assert!(state.should_log_login_success("127.0.0.2|admin"));
    }
}
