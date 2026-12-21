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
mod tests;
