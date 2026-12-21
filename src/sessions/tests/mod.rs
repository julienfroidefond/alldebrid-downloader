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
