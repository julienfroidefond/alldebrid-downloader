//! Registre des torrents : seul propriétaire de la table en mémoire.
//!
//! Toute mutation passe par un [`TorrentHandle`] qui porte l'identifiant
//! interne (`uid`) du torrent visé : si le torrent a été supprimé puis recréé
//! sous le même hash, la mutation est ignorée. Après chaque mutation, les
//! agrégats dérivés des fichiers sont recalculés ([`Torrent::refresh_totals`])
//! et la persistance est déclenchée par le registre lui-même.
//!
//! Persistance : chaque mutation marque la table « modifiée ». Les mutations
//! structurantes (`insert`, `remove`, `update`) écrivent immédiatement ; les
//! mutations fréquentes (`update_deferred`, `update_all`) attendent le prochain
//! `flush` (boucle du gestionnaire toutes les 2 s, et arrêt du serveur). Les
//! écritures concurrentes sont fusionnées : une écriture déjà en cours qui a
//! pris l'instantané après la modification suffit.
//!
//! Révision : chaque mutation effective incrémente un compteur ([`TorrentStore::revision`])
//! servi comme `rid` par `sync/maindata`. Un client qui renvoie la révision
//! courante reçoit « pas de changement » ; toute progression (y compris
//! `update_deferred` et `update_all`) le fait donc changer. Le compteur part
//! de 1 à chaque démarrage : un client qui envoie `rid=0` (premier appel) ou
//! une révision d'une exécution précédente différente de la courante reçoit un
//! état complet. Seul un client resté sur la révision 1 de l'exécution
//! précédente (aucune mutation entre son dernier appel et l'arrêt) recevrait
//! « pas de changement » : l'état rechargé est alors celui qu'il a déjà vu.
//!
//! Réveil du gestionnaire : les mutations immédiates (`insert`, `remove`,
//! `update`, `update_many`) réveillent la boucle `manager_loop` (nouveau
//! torrent, pause/reprise, fin de téléchargement…). Les mutations déférées
//! (`update_deferred`, `update_all`) ne la réveillent pas : elles sont surtout
//! faites par la boucle elle-même ou par les tâches de téléchargement à chaque
//! bloc écrit, et la réveilleraient en permanence.

use crate::model::Torrent;
use std::collections::HashMap;
use std::collections::hash_map::Values;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::sync::{Mutex, Notify, RwLock};
use uuid::Uuid;

/// Référence vers une instance précise d'un torrent (hash + uid).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TorrentHandle {
    hash: String,
    uid: String,
}

impl TorrentHandle {
    /// Référence vers l'instance décrite par cet instantané.
    pub fn of(t: &Torrent) -> Self {
        Self {
            hash: t.hash.clone(),
            uid: t.uid.clone(),
        }
    }

    /// Référence arbitraire, pour simuler une tâche obsolète dans les tests.
    #[cfg(test)]
    pub fn new(hash: impl Into<String>, uid: impl Into<String>) -> Self {
        Self {
            hash: hash.into(),
            uid: uid.into(),
        }
    }

    pub fn hash(&self) -> &str {
        &self.hash
    }

    pub fn uid(&self) -> &str {
        &self.uid
    }
}

pub struct TorrentStore {
    map: RwLock<HashMap<String, Torrent>>,
    db_path: PathBuf,
    legacy_path: PathBuf,
    dirty: AtomicBool,
    save_lock: Mutex<()>,
    /// Révision servie comme `rid` par `sync/maindata` (voir l'en-tête du module).
    revision: AtomicU64,
    /// Réveil de la boucle du gestionnaire après une mutation immédiate.
    wake: Arc<Notify>,
}

impl TorrentStore {
    /// Charge les torrents persistés et les remet en état après redémarrage.
    /// `wake` est notifié après chaque mutation immédiate.
    pub fn open(db_path: PathBuf, legacy_path: PathBuf, wake: Arc<Notify>) -> Self {
        let mut map = HashMap::new();
        for mut t in crate::storage::load_torrents(&db_path, &legacy_path) {
            if t.hash.is_empty() {
                continue;
            }
            if t.uid.is_empty() {
                t.uid = Uuid::new_v4().to_string();
            }
            t.recover_after_restart();
            t.refresh_totals();
            map.insert(t.hash.clone(), t);
        }
        Self {
            map: RwLock::new(map),
            db_path,
            legacy_path,
            dirty: AtomicBool::new(false),
            save_lock: Mutex::new(()),
            revision: AtomicU64::new(1),
            wake,
        }
    }

    /// Révision courante (jamais 0) : change à chaque mutation effective.
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    /// Change la révision sans modifier les torrents : pour les données hors
    /// registre servies par `sync/maindata` (catégories).
    pub fn touch(&self) {
        self.revision.fetch_add(1, Ordering::SeqCst);
    }

    /// Instantané d'un torrent.
    pub async fn get(&self, hash: &str) -> Option<Torrent> {
        self.map.read().await.get(hash).cloned()
    }

    /// Instantané de tous les torrents.
    pub async fn list(&self) -> Vec<Torrent> {
        self.map.read().await.values().cloned().collect()
    }

    /// Lecture sans copie : la fermeture reçoit tous les torrents sous verrou
    /// de lecture (à garder courte, sans `await`).
    pub async fn read<R>(&self, f: impl FnOnce(Values<'_, String, Torrent>) -> R) -> R {
        f(self.map.read().await.values())
    }

    pub async fn hashes(&self) -> Vec<String> {
        self.map.read().await.keys().cloned().collect()
    }

    /// Référence vers l'instance actuellement enregistrée sous ce hash.
    pub async fn handle(&self, hash: &str) -> Option<TorrentHandle> {
        self.map.read().await.get(hash).map(TorrentHandle::of)
    }

    /// Enregistre un torrent (en remplaçant celui de même hash) et persiste.
    pub async fn insert(&self, mut t: Torrent) -> TorrentHandle {
        if t.uid.is_empty() {
            t.uid = Uuid::new_v4().to_string();
        }
        t.refresh_totals();
        let handle = TorrentHandle::of(&t);
        self.map.write().await.insert(t.hash.clone(), t);
        self.mark_changed();
        self.persist().await;
        self.wake.notify_one();
        handle
    }

    /// Retire un torrent et persiste.
    pub async fn remove(&self, hash: &str) -> Option<Torrent> {
        self.remove_many(&[hash.to_string()]).await.pop()
    }

    /// Retire plusieurs torrents en une seule écriture.
    pub async fn remove_many(&self, hashes: &[String]) -> Vec<Torrent> {
        let removed: Vec<Torrent> = {
            let mut map = self.map.write().await;
            hashes.iter().filter_map(|h| map.remove(h)).collect()
        };
        if !removed.is_empty() {
            self.mark_changed();
            self.persist().await;
            self.wake.notify_one();
        }
        removed
    }

    /// Mutation gardée par uid, persistée immédiatement. `None` si le torrent
    /// n'existe plus ou a été recréé depuis l'obtention du handle.
    pub async fn update<R>(
        &self,
        h: &TorrentHandle,
        f: impl FnOnce(&mut Torrent) -> R,
    ) -> Option<R> {
        let r = self.mutate(h, f).await?;
        self.persist().await;
        self.wake.notify_one();
        Some(r)
    }

    /// Mutation des torrents désignés par hash (absents ignorés), en une seule
    /// écriture. La fermeture renvoie `true` si elle a modifié le torrent ;
    /// renvoie `true` si au moins un torrent a été modifié (le gestionnaire
    /// est alors réveillé).
    pub async fn update_many(
        &self,
        hashes: &[String],
        mut f: impl FnMut(&mut Torrent) -> bool,
    ) -> bool {
        let changed = {
            let mut map = self.map.write().await;
            let mut changed = false;
            for hash in hashes {
                if let Some(t) = map.get_mut(hash)
                    && f(t)
                {
                    t.refresh_totals();
                    changed = true;
                }
            }
            changed
        };
        if changed {
            self.mark_changed();
            self.persist().await;
            self.wake.notify_one();
        }
        changed
    }

    /// Comme [`TorrentStore::update`], mais persistée au prochain `flush`
    /// (progression de téléchargement, statut AllDebrid…).
    pub async fn update_deferred<R>(
        &self,
        h: &TorrentHandle,
        f: impl FnOnce(&mut Torrent) -> R,
    ) -> Option<R> {
        self.mutate(h, f).await
    }

    /// Mutation de tous les torrents, persistée au prochain `flush`. La
    /// fermeture renvoie `true` si elle a modifié le torrent (seules ces
    /// modifications déclenchent une écriture) et ne doit pas changer le hash.
    pub async fn update_all(&self, mut f: impl FnMut(&mut Torrent) -> bool) {
        let mut map = self.map.write().await;
        let mut changed = false;
        for t in map.values_mut() {
            if f(t) {
                t.refresh_totals();
                changed = true;
            }
        }
        if changed {
            self.mark_changed();
        }
    }

    /// Modification directe d'un torrent par hash, sans garde uid ni
    /// persistance : réservée à la préparation des tests.
    #[cfg(test)]
    pub async fn edit(&self, hash: &str, f: impl FnOnce(&mut Torrent)) {
        let mut map = self.map.write().await;
        if let Some(t) = map.get_mut(hash) {
            f(t);
            t.refresh_totals();
            self.mark_changed();
        }
    }

    /// Écrit la table si elle a été modifiée depuis la dernière écriture.
    pub async fn flush(&self) {
        self.persist().await;
    }

    async fn mutate<R>(&self, h: &TorrentHandle, f: impl FnOnce(&mut Torrent) -> R) -> Option<R> {
        let mut map = self.map.write().await;
        let t = map.get_mut(&h.hash)?;
        if t.uid != h.uid {
            return None;
        }
        let r = f(t);
        t.refresh_totals();
        // Le hash peut changer (AllDebrid renvoie le hash canonique) : on réindexe.
        if !t.hash.is_empty()
            && t.hash != h.hash
            && let Some(t) = map.remove(&h.hash)
        {
            map.insert(t.hash.clone(), t);
        }
        self.mark_changed();
        Some(r)
    }

    /// Mutation effective : écriture à faire et nouvelle révision.
    fn mark_changed(&self) {
        self.dirty.store(true, Ordering::SeqCst);
        self.touch();
    }

    async fn persist(&self) {
        let _guard = self.save_lock.lock().await;
        if !self.dirty.swap(false, Ordering::SeqCst) {
            return;
        }
        let torrents = self.list().await;
        crate::storage::save_torrents(&self.db_path, &self.legacy_path, &torrents);
    }
}

#[cfg(test)]
mod tests;
