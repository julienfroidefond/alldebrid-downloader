//! Registre des téléchargements en cours.
//!
//! Chaque torrent en cours de téléchargement occupe un créneau identifié par
//! son hash. Le module garantit :
//! - la réservation atomique d'un créneau (capacité + absence + insertion
//!   sous un seul verrou) ;
//! - la libération du créneau si la réservation est abandonnée (`Slot` lâché
//!   sans être démarré) ;
//! - la libération du créneau à la fin *réelle* de la tâche, y compris en cas
//!   de panique ou d'annulation, sans jamais retirer une entrée qui l'a
//!   remplacée entre-temps : une tâche annulée occupe son créneau tant
//!   qu'elle tourne (pas de dépassement de la limite de téléchargements, pas
//!   de relance concurrente du même hash) ;
//! - la possibilité d'attendre la fin réelle d'une tâche annulée
//!   (`cancel_and_wait`), avant de supprimer ses fichiers par exemple ;
//! - le réveil du worker à chaque fin de tâche.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Entrée du registre : l'identifiant distingue deux lancements successifs
/// pour un même hash.
struct DownloadControl {
    id: Uuid,
    cancel: CancellationToken,
    /// Déclenché quand la tâche se termine réellement (ou que la réservation
    /// est abandonnée) : permet d'attendre la fin d'une tâche annulée.
    finished: CancellationToken,
}

type Controls = Arc<Mutex<HashMap<String, DownloadControl>>>;

/// Verrouille le registre même s'il a été empoisonné : les opérations sur la
/// table sont élémentaires et la laissent toujours cohérente.
fn lock(controls: &Controls) -> MutexGuard<'_, HashMap<String, DownloadControl>> {
    controls.lock().unwrap_or_else(|e| e.into_inner())
}

/// Retire l'entrée `hash` seulement si elle correspond encore au lancement `id`.
fn release(controls: &Controls, hash: &str, id: Uuid) {
    let mut map = lock(controls);
    if map.get(hash).is_some_and(|c| c.id == id) {
        map.remove(hash);
    }
}

/// Motif de refus d'une réservation.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// Le nombre maximal de téléchargements simultanés est atteint.
    Full,
    /// Ce torrent est déjà en cours de téléchargement.
    AlreadyRunning,
}

pub struct Downloads {
    controls: Controls,
    notify: Arc<Notify>,
}

impl Downloads {
    /// `notify` est réveillé à chaque fin de tâche (un créneau se libère).
    pub fn new(notify: Arc<Notify>) -> Self {
        Self {
            controls: Arc::new(Mutex::new(HashMap::new())),
            notify,
        }
    }

    /// Nombre de téléchargements en cours (créneaux réservés compris).
    #[cfg(test)]
    pub fn running(&self) -> usize {
        lock(&self.controls).len()
    }

    /// Le torrent `hash` occupe-t-il un créneau ?
    #[cfg(test)]
    pub fn is_running(&self, hash: &str) -> bool {
        lock(&self.controls).contains_key(hash)
    }

    /// Réserve un créneau pour `hash` si moins de `max` sont occupés et que
    /// ce hash n'en occupe pas déjà un. Le créneau est libéré si le `Slot`
    /// est lâché sans être démarré.
    pub fn reserve(&self, hash: &str, max: usize) -> Result<Slot<'_>, Refused> {
        let mut map = lock(&self.controls);
        if map.len() >= max {
            return Err(Refused::Full);
        }
        if map.contains_key(hash) {
            return Err(Refused::AlreadyRunning);
        }
        let id = Uuid::new_v4();
        let cancel = CancellationToken::new();
        let finished = CancellationToken::new();
        map.insert(
            hash.to_string(),
            DownloadControl {
                id,
                cancel: cancel.clone(),
                finished: finished.clone(),
            },
        );
        Ok(Slot {
            downloads: self,
            hash: hash.to_string(),
            id,
            cancel: Some(cancel),
            finished: Some(finished),
        })
    }

    /// Annule le téléchargement de `hash`. Le créneau reste occupé jusqu'à la
    /// fin réelle de la tâche, qui le libère elle-même.
    pub fn cancel(&self, hash: &str) {
        self.interrupt_many(&[hash.to_string()]);
    }

    /// Demande l'arrêt des téléchargements sans libérer leur créneau : chaque
    /// tâche le libère elle-même en se terminant (pause, suppression).
    pub fn interrupt_many(&self, hashes: &[String]) {
        let map = lock(&self.controls);
        for h in hashes {
            if let Some(c) = map.get(h) {
                c.cancel.cancel();
            }
        }
    }

    /// Annule les téléchargements des `hashes` puis attend la fin réelle de
    /// leurs tâches (au plus `timeout`). Renvoie `false` si une tâche ne
    /// s'est pas terminée à temps.
    pub async fn cancel_and_wait(&self, hashes: &[String], timeout: Duration) -> bool {
        let waits: Vec<CancellationToken> = {
            let map = lock(&self.controls);
            hashes
                .iter()
                .filter_map(|h| map.get(h))
                .map(|c| {
                    c.cancel.cancel();
                    c.finished.clone()
                })
                .collect()
        };
        let all = async {
            for finished in waits {
                finished.cancelled().await;
            }
        };
        tokio::time::timeout(timeout, all).await.is_ok()
    }
}

/// Créneau réservé mais pas encore démarré. `start` le consomme ; le lâcher
/// sans démarrer libère le créneau.
pub struct Slot<'a> {
    downloads: &'a Downloads,
    hash: String,
    id: Uuid,
    /// `None` une fois démarré : le nettoyage revient alors à la tâche.
    cancel: Option<CancellationToken>,
    finished: Option<CancellationToken>,
}

impl Slot<'_> {
    /// Lance la tâche fournie avec le jeton d'annulation du créneau. Le
    /// créneau est libéré à la fin de la tâche (même en cas de panique) puis
    /// le worker est réveillé.
    pub fn start<F, Fut>(mut self, task: F)
    where
        F: FnOnce(CancellationToken) -> Fut,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let cancel = self.cancel.take().expect("créneau déjà démarré");
        let finished = self.finished.take().expect("créneau déjà démarré");
        let guard = FinishGuard {
            controls: self.downloads.controls.clone(),
            notify: self.downloads.notify.clone(),
            hash: std::mem::take(&mut self.hash),
            id: self.id,
            finished,
        };
        let fut = task(cancel);
        tokio::spawn(async move {
            // Le guard vit dans la tâche : il est lâché à sa fin normale comme
            // lors du déroulement d'une panique.
            let _guard = guard;
            fut.await;
        });
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        if self.cancel.is_some() {
            // Réservation abandonnée : aucun téléchargement n'a démarré, pas
            // de réveil du worker (il vient justement de renoncer).
            release(&self.downloads.controls, &self.hash, self.id);
            if let Some(finished) = &self.finished {
                finished.cancel();
            }
        }
    }
}

/// Libère le créneau et réveille le worker à la fin de la tâche.
struct FinishGuard {
    controls: Controls,
    notify: Arc<Notify>,
    hash: String,
    id: Uuid,
    finished: CancellationToken,
}

impl Drop for FinishGuard {
    fn drop(&mut self) {
        release(&self.controls, &self.hash, self.id);
        self.finished.cancel();
        self.notify.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::oneshot;

    fn downloads() -> (Downloads, Arc<Notify>) {
        let notify = Arc::new(Notify::new());
        (Downloads::new(notify.clone()), notify)
    }

    /// Attend que `cond` devienne vraie (tâches spawnées).
    async fn wait_until(cond: impl Fn() -> bool) {
        for _ in 0..200 {
            if cond() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("condition jamais atteinte");
    }

    #[tokio::test]
    async fn reserve_respects_capacity_and_refuses_duplicates() {
        let (d, _) = downloads();
        let a = d.reserve("a", 2).unwrap();
        assert!(matches!(d.reserve("a", 2), Err(Refused::AlreadyRunning)));
        let _b = d.reserve("b", 2).unwrap();
        assert!(matches!(d.reserve("c", 2), Err(Refused::Full)));
        assert_eq!(d.running(), 2);
        drop(a);
        assert!(!d.is_running("a"));
        assert!(d.reserve("c", 2).is_ok());
    }

    #[tokio::test]
    async fn abandoned_slot_releases_without_waking_worker() {
        let (d, notify) = downloads();
        drop(d.reserve("a", 1).unwrap());
        assert_eq!(d.running(), 0);
        let woken = tokio::time::timeout(Duration::from_millis(30), notify.notified()).await;
        assert!(woken.is_err());
    }

    #[tokio::test]
    async fn started_task_receives_token_and_cleans_up_then_wakes_worker() {
        let (d, notify) = downloads();
        let (tx, rx) = oneshot::channel::<()>();
        d.reserve("a", 1).unwrap().start(|_cancel| async move {
            let _ = rx.await;
        });
        assert!(d.is_running("a"));
        let woken = notify.notified();
        tx.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(2), woken)
            .await
            .expect("le worker aurait dû être réveillé");
        assert!(!d.is_running("a"));
    }

    #[tokio::test]
    async fn cancel_keeps_slot_until_task_really_ends() {
        let (d, _) = downloads();
        let (release_tx, release_rx) = oneshot::channel::<()>();
        let (seen_tx, seen_rx) = oneshot::channel();
        d.reserve("a", 1).unwrap().start(|cancel| async move {
            cancel.cancelled().await;
            let _ = seen_tx.send(());
            // Nettoyage encore en cours après l'annulation.
            let _ = release_rx.await;
        });
        d.cancel("a");
        seen_rx.await.unwrap();
        // Le créneau reste occupé : ni dépassement de capacité, ni relance.
        assert!(d.is_running("a"));
        assert!(matches!(d.reserve("b", 1), Err(Refused::Full)));
        assert!(matches!(d.reserve("a", 2), Err(Refused::AlreadyRunning)));
        release_tx.send(()).unwrap();
        wait_until(|| !d.is_running("a")).await;
    }

    #[tokio::test]
    async fn cancel_and_wait_returns_after_task_end() {
        let (d, _) = downloads();
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done_task = done.clone();
        d.reserve("a", 3).unwrap().start(|cancel| async move {
            cancel.cancelled().await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            done_task.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        // Réservation non démarrée : son abandon compte comme une fin.
        let pending = d.reserve("b", 3).unwrap();
        let dropper = async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            drop(pending);
        };
        let hashes: Vec<String> = vec!["a".into(), "b".into(), "x".into()];
        let (finished, ()) =
            tokio::join!(d.cancel_and_wait(&hashes, Duration::from_secs(2)), dropper);
        assert!(finished);
        assert!(done.load(std::sync::atomic::Ordering::SeqCst));
        assert!(!d.is_running("a"));
        assert!(!d.is_running("b"));

        // Une tâche qui ignore l'annulation : délai dépassé signalé.
        d.reserve("c", 3).unwrap().start(|_| async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        assert!(
            !d.cancel_and_wait(&["c".into()], Duration::from_millis(30))
                .await
        );
    }

    #[tokio::test]
    async fn interrupt_keeps_slot_until_task_ends() {
        let (d, _) = downloads();
        let (release_tx, release_rx) = oneshot::channel::<()>();
        let (seen_tx, seen_rx) = oneshot::channel();
        d.reserve("a", 1).unwrap().start(|cancel| async move {
            cancel.cancelled().await;
            let _ = seen_tx.send(());
            let _ = release_rx.await;
        });
        d.interrupt_many(&["a".into(), "x".into()]);
        seen_rx.await.unwrap();
        assert!(d.is_running("a"));
        release_tx.send(()).unwrap();
        wait_until(|| !d.is_running("a")).await;
    }

    #[tokio::test]
    async fn finished_old_task_does_not_remove_replacing_entry() {
        let (d, _) = downloads();
        let (tx, rx) = oneshot::channel::<()>();
        d.reserve("a", 2).unwrap().start(|_| async move {
            let _ = rx.await;
        });
        // Relance du même hash après la fin de l'ancienne tâche : simulée en
        // retirant l'entrée (cas d'une réservation abandonnée puis refaite).
        let old_id = lock(&d.controls).get("a").unwrap().id;
        release(&d.controls, "a", old_id);
        let _new = d.reserve("a", 2).unwrap();
        tx.send(()).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(d.is_running("a"));
    }

    #[tokio::test]
    async fn panicking_task_still_frees_slot_and_wakes_worker() {
        let (d, notify) = downloads();
        let woken = notify.notified();
        d.reserve("a", 1)
            .unwrap()
            .start(|_| async { panic!("échec simulé de la tâche") });
        tokio::time::timeout(Duration::from_secs(2), woken)
            .await
            .expect("le worker aurait dû être réveillé");
        assert!(!d.is_running("a"));
        assert!(d.reserve("b", 1).is_ok());
    }
}
