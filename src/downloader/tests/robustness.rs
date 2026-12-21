//! Scénarios issus de l'audit : flux figés, liens expirés, fichiers
//! partiels partagés, extraction interrompue, confinement.
use super::*;
use crate::model::{Availability, TorrentState};
use crate::test_support::{MockAd, TestApp};
use uuid::Uuid;

fn ad_file(rel: &str, link: &str, size: u64) -> TorrentFile {
    TorrentFile {
        name: rel.to_string(),
        rel_path: rel.to_string(),
        size,
        link: link.to_string(),
        link_via: "alldebrid".to_string(),
        selected: true,
        status: FileStatus::Pending,
        ..Default::default()
    }
}

fn torrent(save: &Path, files: Vec<TorrentFile>) -> Torrent {
    let size: u64 = files.iter().map(|f| f.size).sum();
    Torrent {
        uid: Uuid::new_v4().to_string(),
        hash: Uuid::new_v4().simple().to_string(),
        name: "robust".into(),
        ad_ready: true,
        files_fetched: true,
        save_path: save.to_string_lossy().to_string(),
        base_dir: save.to_string_lossy().to_string(),
        content_path: save.to_string_lossy().to_string(),
        state: TorrentState::Downloading,
        availability: Availability::Available,
        size,
        total_size: size,
        files,
        ..Default::default()
    }
}

async fn run(app: &TestApp, t: Torrent) -> Torrent {
    let h = TorrentHandle::of(&t);
    app.state.torrents.insert(t).await;
    run_download(
        app.state.clone(),
        h.clone(),
        "test-token".into(),
        CancellationToken::new(),
    )
    .await;
    app.state.torrents.get(h.hash()).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stalled_stream_is_cut_and_resumed_while_progressing() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    // Chaque requête sert 100 000 octets puis se fige : 4 coupures pour
    // 400 000 octets. Avec un compteur jamais remis à zéro (3 essais), le
    // téléchargement échouait ; sans délai d'inactivité, il restait figé.
    mock.with_inner(|s| {
        s.register_link("https://alldebrid.com/f/stall", "stall.mkv", 400_000, b'S');
        s.links
            .get_mut("https://alldebrid.com/f/stall")
            .unwrap()
            .stall_after = Some(100_000);
    });
    let save = app.dir.child("downloads");
    let t = run(
        &app,
        torrent(
            &save,
            vec![ad_file(
                "stall.mkv",
                "https://alldebrid.com/f/stall",
                400_000,
            )],
        ),
    )
    .await;
    assert_eq!(t.state, TorrentState::Completed, "{:?}", t.error);
    let data = tokio::fs::read(save.join("stall.mkv")).await.unwrap();
    assert_eq!(data.len(), 400_000);
    let ranges: Vec<_> =
        mock.with_inner(|s| s.download_requests.iter().map(|(_, r)| r.clone()).collect());
    assert_eq!(
        ranges,
        vec![
            None,
            Some("bytes=100000-".to_string()),
            Some("bytes=200000-".to_string()),
            Some("bytes=300000-".to_string()),
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_direct_link_is_not_cut_by_a_total_timeout() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    // 10 morceaux espacés de 150 ms : ~1,5 s au total, bien plus que le
    // délai d'inactivité (500 ms en test) mais jamais inactif aussi longtemps.
    mock.with_inner(|s| {
        s.register_link("https://alldebrid.com/f/slow", "slow.bin", 100_000, b'D');
        s.links
            .get_mut("https://alldebrid.com/f/slow")
            .unwrap()
            .chunk_delay_ms = 150;
    });
    let url = mock.file_url("https://alldebrid.com/f/slow");
    let save = app.dir.child("downloads");
    let mut f = ad_file("slow.bin", &url, 100_000);
    f.link_via = "direct".into();
    let t = run(&app, torrent(&save, vec![f])).await;
    assert_eq!(t.state, TorrentState::Completed, "{:?}", t.error);
    assert_eq!(mock.with_inner(|s| s.download_requests.len()), 1);
    assert_eq!(mock.with_inner(|s| s.unlock_calls), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn same_rel_path_torrents_have_distinct_parts_and_never_overwrite() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    mock.with_inner(|s| {
        s.register_link("https://alldebrid.com/f/a", "a.mkv", 1000, b'A');
        s.links
            .get_mut("https://alldebrid.com/f/a")
            .unwrap()
            .truncate = Some(500);
        s.register_link("https://alldebrid.com/f/b", "b.mkv", 1000, b'B');
        s.register_link("https://alldebrid.com/f/c", "c.mkv", 2000, b'C');
    });
    let save = app.dir.child("downloads");
    let dest = save.join("same.mkv");

    // A s'arrête à mi-chemin et garde son fichier partiel.
    let a = torrent(
        &save,
        vec![ad_file("same.mkv", "https://alldebrid.com/f/a", 1000)],
    );
    let a_uid = a.uid.clone();
    let a = run(&app, a).await;
    assert_eq!(a.state, TorrentState::Error);
    let part_a = part_path(&dest, &a_uid);
    assert_eq!(tokio::fs::read(&part_a).await.unwrap(), vec![b'A'; 500]);

    // B (même chemin relatif) ne reprend pas le .part de A : contenu pur.
    let b = run(
        &app,
        torrent(
            &save,
            vec![ad_file("same.mkv", "https://alldebrid.com/f/b", 1000)],
        ),
    )
    .await;
    assert_eq!(b.state, TorrentState::Completed, "{:?}", b.error);
    assert_eq!(tokio::fs::read(&dest).await.unwrap(), vec![b'B'; 1000]);
    assert_eq!(tokio::fs::read(&part_a).await.unwrap(), vec![b'A'; 500]);

    // C (taille différente) refuse d'écraser le fichier de B.
    let c = run(
        &app,
        torrent(
            &save,
            vec![ad_file("same.mkv", "https://alldebrid.com/f/c", 2000)],
        ),
    )
    .await;
    assert_eq!(c.state, TorrentState::Error);
    assert!(c.error.unwrap().contains("n'a pas été écrasé"));
    assert_eq!(tokio::fs::read(&dest).await.unwrap(), vec![b'B'; 1000]);
    // Aucune requête de téléchargement pour C.
    let requested: Vec<_> =
        mock.with_inner(|s| s.download_requests.iter().map(|(n, _)| n.clone()).collect());
    assert!(!requested.contains(&"c.mkv".to_string()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finalize_part_never_replaces_an_existing_file() {
    let dir = crate::test_support::TempDir::new();
    let part = dir.child("x.mkv.abc.part");
    let dest = dir.child("x.mkv");
    tokio::fs::write(&part, b"new").await.unwrap();
    tokio::fs::write(&dest, b"other").await.unwrap();
    let f = ad_file("x.mkv", "l", 3);
    let err = finalize_part(&part, &dest, &f).await.unwrap_err();
    assert!(err.contains("n'a pas été écrasé"));
    assert_eq!(tokio::fs::read(&dest).await.unwrap(), b"other");
    tokio::fs::remove_file(&dest).await.unwrap();
    finalize_part(&part, &dest, &f).await.unwrap();
    assert_eq!(tokio::fs::read(&dest).await.unwrap(), b"new");
    assert!(!part.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expired_alldebrid_link_is_unlocked_again_but_direct_404_is_final() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    mock.with_inner(|s| {
        s.register_link("https://alldebrid.com/f/exp", "exp.mkv", 1000, b'E');
        s.expired.insert("exp.mkv".into(), (410, 1));
        s.register_link("https://alldebrid.com/f/gone", "gone.mkv", 1000, b'G');
        s.expired.insert("gone.mkv".into(), (404, 1));
    });
    let save = app.dir.child("downloads");
    let t = run(
        &app,
        torrent(
            &save,
            vec![ad_file("exp.mkv", "https://alldebrid.com/f/exp", 1000)],
        ),
    )
    .await;
    assert_eq!(t.state, TorrentState::Completed, "{:?}", t.error);
    assert_eq!(mock.with_inner(|s| s.unlock_calls), 2);

    let mut f = ad_file(
        "gone.mkv",
        &mock.file_url("https://alldebrid.com/f/gone"),
        1000,
    );
    f.link_via = "direct".into();
    let t = run(&app, torrent(&save, vec![f])).await;
    assert_eq!(t.state, TorrentState::Error);
    assert!(t.error.unwrap().contains("HTTP 404"));
    let gone_requests = mock.with_inner(|s| {
        s.download_requests
            .iter()
            .filter(|(n, _)| n == "gone.mkv")
            .count()
    });
    assert_eq!(gone_requests, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn incoherent_content_range_restarts_from_zero() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    mock.with_inner(|s| {
        s.register_link("https://alldebrid.com/f/cr", "cr.mkv", 200_000, b'R');
        s.links
            .get_mut("https://alldebrid.com/f/cr")
            .unwrap()
            .bad_range = true;
    });
    let save = app.dir.child("downloads");
    tokio::fs::create_dir_all(&save).await.unwrap();
    let t = torrent(
        &save,
        vec![ad_file("cr.mkv", "https://alldebrid.com/f/cr", 200_000)],
    );
    // Fichier partiel existant : la reprise reçoit un 206 qui commence à 0.
    tokio::fs::write(part_path(&save.join("cr.mkv"), &t.uid), vec![b'R'; 50_000])
        .await
        .unwrap();
    let t = run(&app, t).await;
    assert_eq!(t.state, TorrentState::Completed, "{:?}", t.error);
    let data = tokio::fs::read(save.join("cr.mkv")).await.unwrap();
    assert_eq!(data.len(), 200_000);
    let ranges: Vec<_> =
        mock.with_inner(|s| s.download_requests.iter().map(|(_, r)| r.clone()).collect());
    assert_eq!(ranges, vec![Some("bytes=50000-".to_string()), None]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversized_body_is_rejected_and_unknown_size_is_logged() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    mock.with_inner(|s| {
        s.register_link("https://alldebrid.com/f/big", "big.mkv", 1000, b'X');
        s.register_link("https://alldebrid.com/f/nolen", "nolen.mkv", 30_000, b'N');
        s.links
            .get_mut("https://alldebrid.com/f/nolen")
            .unwrap()
            .no_length = true;
    });
    let save = app.dir.child("downloads");
    // AllDebrid annonce 600 octets, le serveur en envoie 1000.
    let t = run(
        &app,
        torrent(
            &save,
            vec![ad_file("big.mkv", "https://alldebrid.com/f/big", 600)],
        ),
    )
    .await;
    assert_eq!(t.state, TorrentState::Error);
    assert!(t.error.unwrap().contains("Taille inattendue"));
    assert!(!save.join("big.mkv").exists());

    // Taille inconnue et pas de Content-Length : accepté mais journalisé.
    let t = run(
        &app,
        torrent(
            &save,
            vec![ad_file("nolen.mkv", "https://alldebrid.com/f/nolen", 0)],
        ),
    )
    .await;
    assert_eq!(t.state, TorrentState::Completed, "{:?}", t.error);
    let warned = app
        .state
        .logs
        .lock()
        .unwrap()
        .iter()
        .any(|l| l.message.contains("sans vérification de complétude"));
    assert!(warned);
}

#[test]
fn disk_full_errors_are_explicit() {
    let e = std::io::Error::from_raw_os_error(28);
    assert!(
        io_error_message("Écriture impossible".into(), &e).starts_with("Espace disque insuffisant")
    );
    let e = std::io::Error::other("boom");
    assert_eq!(io_error_message("X".into(), &e), "X : boom");
}

#[test]
fn content_range_start_parsing() {
    let mut h = reqwest::header::HeaderMap::new();
    assert_eq!(content_range_start(&h), None);
    h.insert(
        reqwest::header::CONTENT_RANGE,
        "bytes 100-199/200".parse().unwrap(),
    );
    assert_eq!(content_range_start(&h), Some(100));
    h.insert(
        reqwest::header::CONTENT_RANGE,
        "bytes */200".parse().unwrap(),
    );
    assert_eq!(content_range_start(&h), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn save_path_outside_allowed_roots_writes_nothing() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let outside = app.dir.child("elsewhere");
    let t = run(
        &app,
        torrent(
            &outside,
            vec![ad_file("x.mkv", "https://alldebrid.com/f/x", 10)],
        ),
    )
    .await;
    assert_eq!(t.state, TorrentState::Error);
    assert!(t.error.unwrap().contains("refusé"));
    assert!(!outside.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paused_torrent_is_not_completed() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let save = app.dir.child("downloads");
    let mut f = ad_file("done.mkv", "l", 10);
    f.status = FileStatus::Done;
    let mut t = torrent(&save, vec![f]);
    t.paused = true;
    let h = TorrentHandle::of(&t);
    app.state.torrents.insert(t).await;
    finish_download(&app.state, &h).await;
    let t = app.state.torrents.get(h.hash()).await.unwrap();
    assert_eq!(t.state, TorrentState::Paused);
    assert!(t.completion_on.is_none());
}

/// Torrent dont l'unique fichier (une archive tar déjà téléchargée) doit
/// être extrait. Renvoie le torrent et le chemin de l'archive.
fn archive_torrent(app: &TestApp, archive_name: &str) -> (Torrent, PathBuf) {
    let save = app.dir.child("downloads");
    std::fs::create_dir_all(&save).unwrap();
    let archive = save.join(archive_name);
    crate::extract::tests::make_tar(app.dir.path(), &archive, &[("game.nsp", b"NSPDATA")]);
    let size = std::fs::metadata(&archive).unwrap().len();
    let mut t = torrent(
        &save,
        vec![ad_file(archive_name, "https://alldebrid.com/f/none", size)],
    );
    t.name = archive_name.into();
    t.content_path = archive.to_string_lossy().to_string();
    t.extract = true;
    t.extract_extensions = vec!["nsp".into()];
    (t, archive)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn extraction_goes_to_a_dedicated_job_folder_and_cleans_stale_staging() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let (t, archive) = archive_torrent(&app, "Jeu.tar");
    let save = app.dir.child("downloads");
    // Staging orphelin d'une extraction interrompue par un redémarrage.
    let stale = save.join(format!("{}old", crate::extract::staging_prefix(&t.uid)));
    std::fs::create_dir_all(stale.join("x")).unwrap();
    let t = run(&app, t).await;
    assert_eq!(t.state, TorrentState::Completed, "{:?}", t.error);
    let job = save.join("Jeu");
    assert_eq!(t.content_path, job.to_string_lossy());
    assert_ne!(t.content_path, t.save_path);
    assert_eq!(t.files.len(), 1);
    assert_eq!(t.files[0].rel_path, "Jeu/game.nsp");
    assert_eq!(std::fs::read(job.join("game.nsp")).unwrap(), b"NSPDATA");
    assert!(!archive.exists());
    assert!(!stale.exists());
    assert_eq!(t.ad_status, crate::model::EXTRACTION_DONE_STATUS);
    assert!(!t.is_extracting());
}

async fn wait_extracting(app: &TestApp, hash: &str) {
    for _ in 0..400 {
        if app
            .state
            .torrents
            .get(hash)
            .await
            .is_some_and(|t| t.is_extracting())
        {
            // Laisser l'extracteur démarrer.
            tokio::time::sleep(Duration::from_millis(100)).await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("l'extraction n'a jamais démarré");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_during_extraction_keeps_torrent_paused_and_resumable() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let (t, archive) = archive_torrent(&app, "Lent.slowtest.tar");
    let h = TorrentHandle::of(&t);
    app.state.torrents.insert(t).await;
    let cancel = CancellationToken::new();
    let task = tokio::spawn(run_download(
        app.state.clone(),
        h.clone(),
        "test-token".into(),
        cancel.clone(),
    ));
    wait_extracting(&app, h.hash()).await;
    // Pause : même séquence que `pause_torrents`.
    cancel.cancel();
    app.state.torrents.update(&h, Torrent::pause).await;
    tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("l'extracteur aurait dû être interrompu")
        .unwrap();
    let t = app.state.torrents.get(h.hash()).await.unwrap();
    assert_eq!(t.state, TorrentState::Paused);
    assert!(t.paused);
    assert!(t.completion_on.is_none());
    assert!(!t.is_extracting());
    assert_eq!(t.ad_status, crate::model::EXTRACTION_PENDING_STATUS);
    // Rien n'a été déplacé ni supprimé : la reprise refera l'extraction.
    assert!(archive.exists());
    assert!(!app.dir.child("downloads/Lent").exists());
    assert_eq!(t.files[0].rel_path, "Lent.slowtest.tar");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_during_extraction_waits_for_the_task_and_leaves_nothing() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let (t, archive) = archive_torrent(&app, "Suppr.slowtest.tar");
    let h = TorrentHandle::of(&t);
    app.state.torrents.insert(t).await;
    let slot = app.state.downloads.reserve(h.hash(), 1).unwrap();
    spawn_download(app.state.clone(), slot, h.clone(), "test-token".into());
    wait_extracting(&app, h.hash()).await;
    crate::ops::delete_torrents(&app.state, &[h.hash().to_string()], true).await;
    // La suppression a attendu la fin réelle de la tâche.
    assert!(!app.state.downloads.is_running(h.hash()));
    assert!(!archive.exists());
    let save = app.dir.child("downloads");
    assert!(!save.join("Suppr").exists());
    let leftovers: Vec<_> = std::fs::read_dir(&save)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}
