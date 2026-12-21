//! État du compte AllDebrid tenu en mémoire : utilisateur connecté (ou erreur
//! de connexion), code PIN en attente de liaison, et déduplication des erreurs
//! AllDebrid récurrentes.
//!
//! Le module ne journalise rien : il renvoie des décisions (ex. « faut-il
//! logguer cette erreur ? ») que l'appelant applique via `AppState::log`.

use crate::alldebrid::{AdPin, AdUserInfo};
use std::sync::Mutex;

#[derive(Default)]
struct Inner {
    /// Dernier utilisateur connu ; conservé si une vérification ultérieure échoue.
    user: Option<AdUserInfo>,
    /// Erreur de la dernière vérification du compte (effacée en cas de succès).
    user_error: Option<String>,
    pending_pin: Option<AdPin>,
    /// Dernière erreur AllDebrid journalisée, pour ne pas la répéter en boucle.
    last_error: Option<String>,
}

#[derive(Default)]
pub struct AdAccount {
    inner: Mutex<Inner>,
}

impl AdAccount {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Enregistre le résultat d'une vérification du compte. Un succès remplace
    /// l'utilisateur et efface l'erreur ; un échec mémorise l'erreur sans
    /// oublier le dernier utilisateur connu.
    pub fn set_user(&self, result: Result<AdUserInfo, String>) {
        let mut inner = self.lock();
        match result {
            Ok(user) => {
                inner.user = Some(user);
                inner.user_error = None;
            }
            Err(msg) => inner.user_error = Some(msg),
        }
    }

    /// Oublie l'utilisateur et l'erreur (aucun jeton configuré).
    pub fn clear_user(&self) {
        let mut inner = self.lock();
        inner.user = None;
        inner.user_error = None;
    }

    /// Instantané cohérent `(utilisateur, erreur)`.
    pub fn user_status(&self) -> (Option<AdUserInfo>, Option<String>) {
        let inner = self.lock();
        (inner.user.clone(), inner.user_error.clone())
    }

    /// Mémorise un code PIN fraîchement généré (remplace le précédent).
    pub fn start_pin(&self, pin: AdPin) {
        self.lock().pending_pin = Some(pin);
    }

    pub fn pending_pin(&self) -> Option<AdPin> {
        self.lock().pending_pin.clone()
    }

    /// Abandonne le code PIN en attente (liaison réussie, expirée ou invalide).
    pub fn clear_pin(&self) {
        self.lock().pending_pin = None;
    }

    /// Indique si l'erreur doit être journalisée : vrai seulement si elle
    /// diffère de la dernière erreur signalée, qui est alors mémorisée.
    pub fn should_log_error(&self, err: &str) -> bool {
        let mut inner = self.lock();
        if inner.last_error.as_deref() == Some(err) {
            return false;
        }
        inner.last_error = Some(err.to_string());
        true
    }

    /// Signale un retour à la normale : la prochaine erreur sera journalisée.
    pub fn clear_error(&self) {
        self.lock().last_error = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(name: &str) -> AdUserInfo {
        AdUserInfo {
            username: name.into(),
            ..Default::default()
        }
    }

    #[test]
    fn set_user_keeps_last_user_on_error_and_clear_resets() {
        let acct = AdAccount::default();
        assert!(matches!(acct.user_status(), (None, None)));

        acct.set_user(Ok(user("alice")));
        let (u, e) = acct.user_status();
        assert_eq!(u.unwrap().username, "alice");
        assert!(e.is_none());

        acct.set_user(Err("AUTH_BLOCKED".into()));
        let (u, e) = acct.user_status();
        assert_eq!(u.unwrap().username, "alice");
        assert_eq!(e.as_deref(), Some("AUTH_BLOCKED"));

        acct.set_user(Ok(user("bob")));
        let (u, e) = acct.user_status();
        assert_eq!(u.unwrap().username, "bob");
        assert!(e.is_none());

        acct.set_user(Err("oups".into()));
        acct.clear_user();
        assert!(matches!(acct.user_status(), (None, None)));
    }

    #[test]
    fn pin_lifecycle() {
        let acct = AdAccount::default();
        assert!(acct.pending_pin().is_none());
        acct.start_pin(AdPin {
            pin: "ABCD".into(),
            check: "c1".into(),
            ..Default::default()
        });
        assert_eq!(acct.pending_pin().unwrap().check, "c1");
        acct.start_pin(AdPin {
            pin: "EFGH".into(),
            check: "c2".into(),
            ..Default::default()
        });
        assert_eq!(acct.pending_pin().unwrap().pin, "EFGH");
        acct.clear_pin();
        assert!(acct.pending_pin().is_none());
    }

    #[test]
    fn errors_are_deduplicated_until_cleared() {
        let acct = AdAccount::default();
        assert!(acct.should_log_error("même erreur"));
        assert!(!acct.should_log_error("même erreur"));
        assert!(acct.should_log_error("autre erreur"));
        assert!(acct.should_log_error("même erreur"));
        acct.clear_error();
        assert!(acct.should_log_error("même erreur"));
    }
}
