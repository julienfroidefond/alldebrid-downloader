//! Authentification web : sessions persistées (table `web_sessions` via
//! `storage`), limitation des tentatives de connexion et déduplication des
//! journaux de connexion.
//!
//! Les jetons de session ne sont jamais stockés en clair : seule leur empreinte
//! SHA-256 est persistée. Une session expire au bout de 30 jours (absolu) ou
//! après 7 jours sans activité (glissant).

use crate::model::now;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use uuid::Uuid;

/// Durée de vie absolue d'une session web.
pub const SESSION_TTL_SECS: i64 = 30 * 24 * 3600;
/// Expiration d'inactivité (glissante) d'une session web.
pub const SESSION_IDLE_SECS: i64 = 7 * 24 * 3600;
/// La date de dernière activité n'est réécrite qu'après ce délai (limite les écritures).
const SESSION_TOUCH_SECS: i64 = 60;

/// Fenêtre de comptage des échecs avant le premier verrouillage.
const LOGIN_WINDOW_SECS: i64 = 600;
const LOGIN_MAX_FAILURES: u32 = 5;
const LOGIN_LOCK_BASE_SECS: i64 = 60;
const LOGIN_LOCK_MAX_SECS: i64 = 3600;
/// Sans nouvel échec pendant cette durée, l'historique de verrouillage est oublié.
const LOGIN_LOCK_FORGET_SECS: i64 = 24 * 3600;
/// Plafond dur du nombre de clés suivies (les plus anciennes sont évincées).
const LOGIN_MAX_TRACKED_KEYS: usize = 4096;
/// Longueur maximale de l'identifiant conservé dans une clé de limitation.
const LOGIN_KEY_MAX_USER_CHARS: usize = 64;
const LOGIN_SUCCESS_LOG_DEDUP_SECS: i64 = 5;
/// Un échec de connexion n'est journalisé qu'une fois par minute et par clé…
const LOGIN_FAILURE_LOG_DEDUP_SECS: i64 = 60;
/// … et au plus 20 fois par minute toutes clés confondues.
const LOGIN_FAILURE_LOG_GLOBAL_MAX: u32 = 20;

#[derive(Clone, Debug, Default)]
struct LoginAttempt {
    /// Échecs dans la fenêtre courante (avant le premier verrouillage).
    failures: u32,
    first_failure_at: i64,
    last_failure_at: i64,
    locked_until: i64,
    /// Verrous successifs : chaque nouveau verrou double la durée du précédent.
    locks: u32,
}

#[derive(Default)]
struct FailureLogLimiter {
    per_key: HashMap<String, i64>,
    window_start: i64,
    window_count: u32,
}

pub struct Sessions {
    db_path: PathBuf,
    login_attempts: Mutex<HashMap<String, LoginAttempt>>,
    recent_login_success_logs: Mutex<HashMap<String, i64>>,
    failure_logs: Mutex<FailureLogLimiter>,
}

/// Empreinte SHA-256 (hexadécimale) d'un jeton de session : c'est elle, et non
/// le jeton, qui est stockée en base.
pub fn hash_token(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Tronque un identifiant fourni par le client (clés de limitation, journaux).
pub fn truncate_username(username: &str) -> String {
    username.chars().take(LOGIN_KEY_MAX_USER_CHARS).collect()
}

/// Clé de limitation des tentatives : IP du client + identifiant tronqué.
pub fn throttle_key(ip: &str, username: &str) -> String {
    format!("{ip}|{}", truncate_username(username))
}

impl Sessions {
    /// Le schéma doit avoir été créé par `storage::init`.
    pub fn new(db_path: PathBuf) -> Self {
        Self {
            db_path,
            login_attempts: Mutex::new(HashMap::new()),
            recent_login_success_logs: Mutex::new(HashMap::new()),
            failure_logs: Mutex::new(FailureLogLimiter::default()),
        }
    }

    /// Crée une session persistée et renvoie son jeton (seule son empreinte est stockée).
    pub async fn create_session(&self) -> String {
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let now_ts = now();
        let path = self.db_path.clone();
        let stored = hash_token(&token);
        let _ = tokio::task::spawn_blocking(move || {
            crate::storage::insert_session(
                &path,
                &stored,
                now_ts + SESSION_TTL_SECS,
                now_ts,
                SESSION_IDLE_SECS,
            );
        })
        .await;
        token
    }

    /// Vérifie une session (expiration absolue et d'inactivité) et prolonge
    /// sa fenêtre d'inactivité.
    pub async fn is_session_valid(&self, token: &str) -> bool {
        if token.is_empty() || token.len() > 256 {
            return false;
        }
        let path = self.db_path.clone();
        let hashed = hash_token(token);
        tokio::task::spawn_blocking(move || {
            crate::storage::touch_session(
                &path,
                &hashed,
                now(),
                SESSION_IDLE_SECS,
                SESSION_TOUCH_SECS,
            )
        })
        .await
        .unwrap_or(false)
    }

    pub async fn drop_session(&self, token: &str) {
        let path = self.db_path.clone();
        let hashed = hash_token(token);
        let _ = tokio::task::spawn_blocking(move || crate::storage::delete_session(&path, &hashed))
            .await;
    }

    /// Révoque toutes les sessions sauf `current` (toutes si `None`).
    pub async fn revoke_other_sessions(&self, current: Option<&str>) {
        let path = self.db_path.clone();
        let current = current.map(hash_token);
        let _ = tokio::task::spawn_blocking(move || {
            crate::storage::delete_sessions_except(&path, current.as_deref());
        })
        .await;
    }

    /// Supprime les sessions expirées (absolu ou inactivité) ; renvoie leur nombre.
    pub async fn purge_expired(&self) -> usize {
        let path = self.db_path.clone();
        tokio::task::spawn_blocking(move || {
            crate::storage::purge_sessions(&path, now(), SESSION_IDLE_SECS)
        })
        .await
        .unwrap_or(0)
    }

    /// Retourne le nombre de secondes avant autorisation de nouvelle tentative,
    /// si la clé (ip + utilisateur) est temporairement bloquée.
    ///
    /// L'entrée n'est pas supprimée à l'expiration du verrou : le compteur de
    /// verrous successifs doit survivre pour que le verrouillage progresse.
    pub fn login_retry_after(&self, key: &str) -> Option<i64> {
        let attempts = self.login_attempts.lock().unwrap();
        let now_ts = now();
        let entry = attempts.get(key)?;
        (entry.locked_until > now_ts).then(|| entry.locked_until - now_ts)
    }

    /// Enregistre un échec de connexion et applique un verrouillage progressif :
    /// 5 échecs en 10 minutes verrouillent 60 s ; ensuite, chaque échec après
    /// expiration d'un verrou reverrouille pour une durée doublée (plafond 1 h).
    /// Seuls un succès ou 24 h sans échec remettent le compteur à zéro.
    pub fn record_login_failure(&self, key: &str) {
        let mut attempts = self.login_attempts.lock().unwrap();
        let now_ts = now();
        if !attempts.contains_key(key) {
            make_room(&mut attempts, now_ts);
        }
        let entry = attempts.entry(key.to_string()).or_default();
        if entry.last_failure_at != 0 && now_ts - entry.last_failure_at > LOGIN_LOCK_FORGET_SECS {
            *entry = LoginAttempt::default();
        }
        entry.last_failure_at = now_ts;
        if entry.locked_until > now_ts {
            // Déjà verrouillé : la tentative a été refusée sans vérification.
            return;
        }
        if entry.locks == 0
            && (entry.first_failure_at == 0 || now_ts - entry.first_failure_at > LOGIN_WINDOW_SECS)
        {
            entry.failures = 0;
            entry.first_failure_at = now_ts;
        }
        entry.failures = entry.failures.saturating_add(1);
        if entry.locks > 0 || entry.failures >= LOGIN_MAX_FAILURES {
            let lock = (LOGIN_LOCK_BASE_SECS << entry.locks.min(10)).min(LOGIN_LOCK_MAX_SECS);
            entry.locks = entry.locks.saturating_add(1);
            entry.locked_until = now_ts + lock;
            entry.failures = 0;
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
        if recent.contains_key(key) || recent.len() >= LOGIN_MAX_TRACKED_KEYS {
            return false;
        }
        recent.insert(key.to_string(), now_ts);
        true
    }

    /// Échantillonne les journaux d'échec de connexion (non authentifiés) :
    /// au plus un par minute et par clé, et 20 par minute au total.
    pub fn should_log_login_failure(&self, key: &str) -> bool {
        let now_ts = now();
        let mut lim = self.failure_logs.lock().unwrap();
        if now_ts - lim.window_start >= 60 {
            lim.window_start = now_ts;
            lim.window_count = 0;
        }
        lim.per_key
            .retain(|_, ts| now_ts.saturating_sub(*ts) < LOGIN_FAILURE_LOG_DEDUP_SECS);
        if lim.per_key.contains_key(key)
            || lim.window_count >= LOGIN_FAILURE_LOG_GLOBAL_MAX
            || lim.per_key.len() >= LOGIN_MAX_TRACKED_KEYS
        {
            return false;
        }
        lim.per_key.insert(key.to_string(), now_ts);
        lim.window_count += 1;
        true
    }
}

/// Garantit la place pour une nouvelle clé : purge les entrées oubliables puis,
/// si le plafond est encore atteint, évince l'entrée la plus ancienne.
fn make_room(attempts: &mut HashMap<String, LoginAttempt>, now_ts: i64) {
    if attempts.len() < LOGIN_MAX_TRACKED_KEYS {
        return;
    }
    attempts.retain(|_, a| {
        a.locked_until > now_ts || now_ts - a.last_failure_at <= LOGIN_LOCK_FORGET_SECS
    });
    while attempts.len() >= LOGIN_MAX_TRACKED_KEYS {
        let Some(oldest) = attempts
            .iter()
            .min_by_key(|(_, a)| a.last_failure_at)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        attempts.remove(&oldest);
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
        assert!(!sessions.is_session_valid("").await);

        let token = sessions.create_session().await;
        assert!(sessions.is_session_valid(&token).await);
        sessions.drop_session(&token).await;
        assert!(!sessions.is_session_valid(&token).await);

        // Session expirée : refusée, puis purgée à la création suivante.
        let path = dir.child("data.sqlite");
        let old = hash_token("old");
        crate::storage::insert_session(&path, &old, now() - 10, now() - 20, SESSION_IDLE_SECS);
        assert!(!sessions.is_session_valid("old").await);
        sessions.create_session().await;
        assert!(crate::storage::session_expiry(&path, &old).is_none());
    }

    #[tokio::test]
    async fn session_tokens_are_stored_hashed() {
        let dir = TempDir::new();
        let sessions = sessions(&dir);
        let token = sessions.create_session().await;
        let path = dir.child("data.sqlite");
        // Le jeton en clair n'existe pas en base, seule son empreinte.
        assert!(crate::storage::session_expiry(&path, &token).is_none());
        assert!(crate::storage::session_expiry(&path, &hash_token(&token)).is_some());
        assert_eq!(hash_token(&token).len(), 64);
        assert_eq!(
            hash_token("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[tokio::test]
    async fn idle_sessions_expire_and_are_purged() {
        let dir = TempDir::new();
        let sessions = sessions(&dir);
        let path = dir.child("data.sqlite");
        // Expiration absolue lointaine, mais inactive depuis plus de 7 jours.
        let idle = hash_token("idle");
        crate::storage::insert_session(
            &path,
            &idle,
            now() + SESSION_TTL_SECS,
            now() - SESSION_IDLE_SECS - 10,
            SESSION_IDLE_SECS,
        );
        assert!(crate::storage::session_expiry(&path, &idle).is_some());
        assert!(!sessions.is_session_valid("idle").await);
        assert_eq!(sessions.purge_expired().await, 1);
        assert!(crate::storage::session_expiry(&path, &idle).is_none());
        // Une session active n'est pas purgée.
        let token = sessions.create_session().await;
        assert_eq!(sessions.purge_expired().await, 0);
        assert!(sessions.is_session_valid(&token).await);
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
        // Un échec pendant le verrou ne le prolonge pas.
        state.record_login_failure(key);
        assert!(state.login_retry_after(key).unwrap() <= 60);

        // Une autre clé (IP) n'est pas affectée.
        state.record_login_failure("5.6.7.8|admin");
        assert!(state.login_retry_after("5.6.7.8|admin").is_none());

        // Succès : réinitialisation.
        state.record_login_success(key);
        assert!(state.login_retry_after(key).is_none());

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

    fn expire_lock(state: &Sessions, key: &str) {
        let mut attempts = state.login_attempts.lock().unwrap();
        attempts.get_mut(key).unwrap().locked_until = now() - 1;
    }

    #[test]
    fn successive_locks_keep_growing_after_expiry() {
        let dir = TempDir::new();
        let state = sessions(&dir);
        let key = "1.2.3.4|admin";
        for _ in 0..5 {
            state.record_login_failure(key);
        }
        assert!(state.login_retry_after(key).unwrap() <= 60);

        // À l'expiration, l'entrée est conservée et un seul nouvel échec
        // reverrouille pour une durée doublée, jusqu'au plafond d'une heure.
        let mut previous = 60;
        for _ in 0..8 {
            expire_lock(&state, key);
            assert!(state.login_retry_after(key).is_none());
            assert!(state.login_attempts.lock().unwrap().contains_key(key));
            state.record_login_failure(key);
            let lock = state.login_retry_after(key).unwrap();
            assert!(
                lock > previous || lock >= LOGIN_LOCK_MAX_SECS - 1,
                "verrou {lock} après {previous}"
            );
            assert!(lock <= LOGIN_LOCK_MAX_SECS);
            previous = lock;
        }
        assert!(previous >= LOGIN_LOCK_MAX_SECS - 1);

        // Une longue période sans échec oublie l'historique.
        {
            let mut attempts = state.login_attempts.lock().unwrap();
            let e = attempts.get_mut(key).unwrap();
            e.locked_until = now() - 1;
            e.last_failure_at = now() - LOGIN_LOCK_FORGET_SECS - 10;
        }
        state.record_login_failure(key);
        assert!(state.login_retry_after(key).is_none());
    }

    #[test]
    fn tracked_login_keys_are_capped() {
        let dir = TempDir::new();
        let state = sessions(&dir);
        for i in 0..(LOGIN_MAX_TRACKED_KEYS + 50) {
            state.record_login_failure(&format!("10.0.{}.{}|u", i / 256, i % 256));
        }
        assert!(state.login_attempts.lock().unwrap().len() <= LOGIN_MAX_TRACKED_KEYS);
    }

    #[test]
    fn throttle_key_truncates_username() {
        let long = "x".repeat(10_000);
        let key = throttle_key("1.2.3.4", &long);
        assert_eq!(key.len(), "1.2.3.4|".len() + LOGIN_KEY_MAX_USER_CHARS);
        assert_eq!(throttle_key("1.2.3.4", "admin"), "1.2.3.4|admin");
    }

    #[test]
    fn successful_login_logs_are_deduplicated_per_client_key() {
        let dir = TempDir::new();
        let state = sessions(&dir);

        assert!(state.should_log_login_success("127.0.0.1|admin"));
        assert!(!state.should_log_login_success("127.0.0.1|admin"));
        assert!(state.should_log_login_success("127.0.0.2|admin"));
    }

    #[test]
    fn failed_login_logs_are_sampled() {
        let dir = TempDir::new();
        let state = sessions(&dir);
        assert!(state.should_log_login_failure("1.1.1.1|a"));
        assert!(!state.should_log_login_failure("1.1.1.1|a"));
        // Plafond global : au plus 20 journaux par minute.
        let logged = (0..100)
            .filter(|i| state.should_log_login_failure(&format!("2.2.2.2|{i}")))
            .count();
        assert_eq!(logged, LOGIN_FAILURE_LOG_GLOBAL_MAX as usize - 1);
    }
}
