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
    let (finished, ()) = tokio::join!(d.cancel_and_wait(&hashes, Duration::from_secs(2)), dropper);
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
