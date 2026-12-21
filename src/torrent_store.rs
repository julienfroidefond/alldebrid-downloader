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
mod tests {
    use super::*;
    use crate::model::{FileStatus, TorrentFile, TorrentState};
    use crate::test_support::TempDir;

    fn open(dir: &TempDir) -> TorrentStore {
        open_with(dir, Arc::new(Notify::new()))
    }

    fn open_with(dir: &TempDir, wake: Arc<Notify>) -> TorrentStore {
        TorrentStore::open(dir.child("data.sqlite"), dir.child("torrents.json"), wake)
    }

    fn torrent(hash: &str, uid: &str) -> Torrent {
        Torrent {
            uid: uid.to_string(),
            hash: hash.to_string(),
            name: hash.to_string(),
            ..Default::default()
        }
    }

    fn file(size: u64, downloaded: u64, selected: bool) -> TorrentFile {
        TorrentFile {
            size,
            downloaded,
            selected,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn update_is_ignored_for_recreated_torrent() {
        let dir = TempDir::new();
        let store = open(&dir);
        let old = store.insert(torrent("h", "uid-1")).await;
        assert_eq!(old.uid(), "uid-1");
        store.remove("h").await.unwrap();
        let new = store.insert(torrent("h", "uid-2")).await;

        assert!(
            store
                .update(&old, |t| t.name = "stale".into())
                .await
                .is_none()
        );
        assert!(
            store
                .update_deferred(&old, |t| t.name = "stale".into())
                .await
                .is_none()
        );
        assert_eq!(store.get("h").await.unwrap().name, "h");

        assert_eq!(
            store.update(&new, |t| t.name.clone()).await,
            Some("h".into())
        );
        assert_eq!(store.handle("h").await, Some(new));
        assert!(store.handle("absent").await.is_none());
    }

    #[tokio::test]
    async fn insert_assigns_uid_and_mutations_keep_invariants() {
        let dir = TempDir::new();
        let store = open(&dir);
        let mut t = torrent("h", "");
        t.files = vec![file(100, 10, true), file(50, 0, false)];
        let h = store.insert(t).await;
        assert!(!h.uid().is_empty());
        let cur = store.get("h").await.unwrap();
        assert_eq!((cur.size, cur.total_size, cur.downloaded), (100, 150, 10));

        // Progression d'un fichier : les agrégats suivent sans action de l'appelant.
        store
            .update_deferred(&h, |t| t.record_file_progress(0, 60))
            .await
            .unwrap();
        assert_eq!(store.get("h").await.unwrap().downloaded, 60);

        // Sélection modifiée : la taille sélectionnée est recalculée.
        store
            .update(&h, |t| t.files[1].selected = true)
            .await
            .unwrap();
        assert_eq!(store.get("h").await.unwrap().size, 150);

        store
            .update_all(|t| {
                t.files[0].downloaded = 100;
                true
            })
            .await;
        assert_eq!(store.get("h").await.unwrap().downloaded, 100);
    }

    #[tokio::test]
    async fn update_reindexes_when_hash_changes() {
        let dir = TempDir::new();
        let store = open(&dir);
        let h = store.insert(torrent("old", "u")).await;
        store.update(&h, |t| t.hash = "new".into()).await.unwrap();
        assert!(store.get("old").await.is_none());
        assert_eq!(store.get("new").await.unwrap().uid, "u");
        assert_eq!(store.hashes().await, vec!["new".to_string()]);
    }

    #[tokio::test]
    async fn persistence_is_immediate_or_deferred_until_flush() {
        let dir = TempDir::new();
        let store = open(&dir);
        let h = store.insert(torrent("h", "u")).await;
        // L'insertion est persistée immédiatement.
        assert!(open(&dir).get("h").await.is_some());

        store.update(&h, |t| t.category = "tv".into()).await;
        assert_eq!(open(&dir).get("h").await.unwrap().category, "tv");

        // Mutation fréquente : rien n'est écrit avant le flush.
        store.update_deferred(&h, |t| t.tags = "a".into()).await;
        store
            .update_all(|t| {
                t.name = "renamed".into();
                true
            })
            .await;
        let before = open(&dir).get("h").await.unwrap();
        assert_eq!(before.tags, "");
        assert_eq!(before.name, "h");
        store.flush().await;
        let after = open(&dir).get("h").await.unwrap();
        // Rien de modifié : aucune écriture (la copie sur disque reste intacte).
        store.update_all(|_| false).await;
        assert!(!store.dirty.load(Ordering::SeqCst));
        assert_eq!(after.tags, "a");
        assert_eq!(after.name, "renamed");

        // Suppression persistée immédiatement, y compris en lot.
        store.insert(torrent("h2", "u2")).await;
        let removed = store
            .remove_many(&["h".to_string(), "h2".to_string(), "absent".to_string()])
            .await;
        assert_eq!(removed.len(), 2);
        assert!(open(&dir).list().await.is_empty());
    }

    #[tokio::test]
    async fn revision_changes_on_each_effective_mutation_only() {
        let dir = TempDir::new();
        let store = open(&dir);
        assert_eq!(store.revision(), 1);

        // Chaque mutation effective avance la révision d'au moins 1.
        let mut rev = store.revision();
        let mut bumped = |store: &TorrentStore, what: &str| {
            let cur = store.revision();
            assert!(cur > rev, "{what} doit changer la révision");
            rev = cur;
        };
        let h = store.insert(torrent("h", "u")).await;
        bumped(&store, "insert");
        store.update(&h, |t| t.name = "a".into()).await.unwrap();
        bumped(&store, "update");
        store.update_deferred(&h, |t| t.dlspeed = 5).await.unwrap();
        bumped(&store, "update_deferred");
        store
            .update_all(|t| {
                t.dlspeed = 0;
                true
            })
            .await;
        bumped(&store, "update_all avec changement");
        assert!(store.update_many(&["h".to_string()], Torrent::pause).await);
        bumped(&store, "update_many");
        store.update(&h, |t| t.hash = "h2".into()).await.unwrap();
        bumped(&store, "réindexation");
        store.touch();
        bumped(&store, "touch");
        store.remove("h2").await.unwrap();
        bumped(&store, "remove");

        // Lectures, mutations sans effet et écriture disque : révision inchangée.
        let _h = store.insert(torrent("x", "ux")).await;
        let rev = store.revision();
        store.get("x").await;
        store.list().await;
        store.read(|ts| ts.count()).await;
        store.hashes().await;
        store.handle("x").await;
        store.flush().await;
        store.update_all(|_| false).await;
        assert!(!store.update_many(&["absent".to_string()], |_| true).await);
        assert!(!store.update_many(&["x".to_string()], |_| false).await);
        let stale = TorrentHandle::new("x", "autre-uid");
        assert!(
            store
                .update(&stale, |t| t.name = "z".into())
                .await
                .is_none()
        );
        assert!(store.update_deferred(&stale, |_| ()).await.is_none());
        assert!(store.remove("absent").await.is_none());
        assert!(store.remove_many(&[]).await.is_empty());
        assert_eq!(store.revision(), rev);
    }

    /// Vrai si le gestionnaire a été réveillé depuis le dernier appel.
    async fn woken(wake: &Notify) -> bool {
        tokio::time::timeout(std::time::Duration::from_millis(20), wake.notified())
            .await
            .is_ok()
    }

    #[tokio::test]
    async fn immediate_mutations_wake_the_manager_deferred_ones_do_not() {
        let dir = TempDir::new();
        let wake = Arc::new(Notify::new());
        let store = open_with(&dir, wake.clone());
        assert!(!woken(&wake).await);

        let h = store.insert(torrent("h", "u")).await;
        assert!(woken(&wake).await, "insert");
        store.update(&h, |t| t.name = "a".into()).await;
        assert!(woken(&wake).await, "update");
        store.update_many(&["h".to_string()], Torrent::pause).await;
        assert!(woken(&wake).await, "update_many");

        // Mutations fréquentes (progression, vitesses) : pas de réveil, sinon
        // la boucle qui les fait se relancerait sans fin.
        store.update_deferred(&h, |t| t.dlspeed = 1).await;
        store
            .update_all(|t| {
                t.dlspeed = 0;
                true
            })
            .await;
        store.touch();
        assert!(!woken(&wake).await, "mutations déférées");

        store.remove("h").await;
        assert!(woken(&wake).await, "remove");
    }

    #[tokio::test]
    async fn open_recovers_interrupted_downloads_and_skips_invalid_entries() {
        let dir = TempDir::new();
        {
            let store = open(&dir);
            let mut running = torrent("run", "");
            running.state = TorrentState::Downloading;
            running.dlspeed = 99;
            running.files = vec![TorrentFile {
                status: FileStatus::Downloading,
                ..file(10, 4, true)
            }];
            store.insert(running).await;
            store.insert(torrent("", "orphan")).await;
        }
        let store = open(&dir);
        assert_eq!(store.read(|ts| ts.count()).await, 1);
        let t = store.get("run").await.unwrap();
        assert_eq!(t.state, TorrentState::Queued);
        assert_eq!(t.dlspeed, 0);
        assert_eq!(t.files[0].status, FileStatus::Pending);
        assert_eq!(t.downloaded, 4);
        assert!(!t.uid.is_empty());
    }
}
