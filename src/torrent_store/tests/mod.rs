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
