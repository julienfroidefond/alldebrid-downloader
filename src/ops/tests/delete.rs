use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_torrents_removes_files_only_inside_save_path() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let save = app.dir.child("downloads");
    let show_dir = save.join("Show");
    tokio::fs::create_dir_all(show_dir.join("sub"))
        .await
        .unwrap();
    let ep1 = show_dir.join("ep1.mkv");
    let ep2 = show_dir.join("sub/ep2.mkv");
    let part = show_dir.join("ep1.mkv.part");
    tokio::fs::write(&ep1, b"1").await.unwrap();
    tokio::fs::write(&ep2, b"2").await.unwrap();
    tokio::fs::write(&part, b"part").await.unwrap();
    mock.with_inner(|s| {
        s.insert_magnet(42, &"4".repeat(40), "show", 4, vec![]);
    });

    let mut t = Torrent::default();
    t.uid = "u1".into();
    t.hash = "4".repeat(40);
    t.name = "show".into();
    t.alldebrid_id = Some(42);
    t.save_path = save.to_string_lossy().to_string();
    t.base_dir = show_dir.to_string_lossy().to_string();
    t.content_path = show_dir.to_string_lossy().to_string();
    t.files = vec![file("ep1.mkv", 1, true), file("sub/ep2.mkv", 1, true)];
    t.state = TorrentState::Completed;
    insert_torrent(&app, t).await;

    delete_torrents(&app.state, &["4".repeat(40)], true).await;
    assert!(app.state.torrents.get(&"4".repeat(40)).await.is_none());
    assert!(!ep1.exists());
    assert!(!ep2.exists());
    assert!(!part.exists());
    assert!(!show_dir.exists());

    // La suppression du magnet AllDebrid est faite en tâche de fond.
    let mut deleted = false;
    for _ in 0..40 {
        if mock.with_inner(|s| s.deleted_ids.contains(&42)) {
            deleted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(deleted);

    // deleteFiles=false conserve les fichiers.
    let keep = save.join("keep.mkv");
    tokio::fs::create_dir_all(&save).await.unwrap();
    tokio::fs::write(&keep, b"k").await.unwrap();
    let mut t = Torrent::default();
    t.uid = "u2".into();
    t.hash = "5".repeat(40);
    t.name = "keep".into();
    t.save_path = save.to_string_lossy().to_string();
    t.base_dir = save.to_string_lossy().to_string();
    t.content_path = keep.to_string_lossy().to_string();
    t.files = vec![file("keep.mkv", 1, true)];
    insert_torrent(&app, t).await;
    delete_torrents(&app.state, &["5".repeat(40)], false).await;
    assert!(keep.exists());

    // "all" supprime tout.
    for h in ["6".repeat(40), "7".repeat(40)] {
        let mut t = Torrent::default();
        t.uid = h.clone();
        t.hash = h.clone();
        t.name = "x".into();
        t.state = TorrentState::Completed;
        insert_torrent(&app, t).await;
    }
    delete_torrents(&app.state, &["all".to_string()], false).await;
    assert!(app.state.torrents.list().await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_files_keeps_a_folder_shared_with_another_torrent() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let save = app.dir.child("downloads");
    let shared = save.join("Pack");
    tokio::fs::create_dir_all(shared.join("A")).await.unwrap();
    let a_file = shared.join("A/a.mkv");
    let b_file = shared.join("b.mkv");
    let foreign = shared.join("notes.txt");
    tokio::fs::write(&a_file, b"a").await.unwrap();
    tokio::fs::write(&b_file, b"b").await.unwrap();
    tokio::fs::write(&foreign, b"n").await.unwrap();
    // Fichier partiel propre au torrent A, et staging d'extraction orphelin.
    let a_part = crate::downloader::part_path(&shared.join("A/a2.mkv"), "uida");
    tokio::fs::write(&a_part, b"p").await.unwrap();
    let staging = shared.join(format!("{}x", crate::extract::staging_prefix("uida")));
    tokio::fs::create_dir_all(&staging).await.unwrap();

    let make = |uid: &str, hash: String, files: Vec<TorrentFile>| {
        let mut t = Torrent::default();
        t.uid = uid.into();
        t.hash = hash;
        t.name = "Pack".into();
        t.save_path = save.to_string_lossy().to_string();
        t.base_dir = shared.to_string_lossy().to_string();
        t.content_path = shared.to_string_lossy().to_string();
        t.files = files;
        t.state = TorrentState::Completed;
        t
    };
    insert_torrent(
        &app,
        make(
            "uida",
            "a".repeat(40),
            vec![file("A/a.mkv", 1, true), file("A/a2.mkv", 1, true)],
        ),
    )
    .await;
    insert_torrent(
        &app,
        make("uidb", "b".repeat(40), vec![file("b.mkv", 1, true)]),
    )
    .await;

    // Le dossier de contenu est partagé : seuls les fichiers de A partent.
    delete_torrents(&app.state, &["a".repeat(40)], true).await;
    assert!(!a_file.exists());
    assert!(!a_part.exists());
    assert!(!staging.exists());
    assert!(!shared.join("A").exists());
    assert!(b_file.exists());
    assert!(foreign.exists());

    // Un fichier étranger empêche la suppression du dossier.
    delete_torrents(&app.state, &["b".repeat(40)], true).await;
    assert!(!b_file.exists());
    assert!(foreign.exists());
    tokio::fs::remove_file(&foreign).await.unwrap();

    // Dossier devenu vide : supprimé, mais jamais le dossier de destination.
    tokio::fs::write(&b_file, b"b").await.unwrap();
    insert_torrent(
        &app,
        make("uidc", "c".repeat(40), vec![file("b.mkv", 1, true)]),
    )
    .await;
    delete_torrents(&app.state, &["c".repeat(40)], true).await;
    assert!(!shared.exists());
    assert!(save.exists());
}

#[tokio::test]
async fn delete_torrent_files_rejects_traversal() {
    let dir = crate::test_support::TempDir::new();
    let save = dir.child("save");
    tokio::fs::create_dir_all(&save).await.unwrap();
    let outside = dir.child("outside.txt");
    tokio::fs::write(&outside, b"secret").await.unwrap();

    let mut t = Torrent::default();
    t.uid = "u".into();
    t.hash = "8".repeat(40);
    t.save_path = save.to_string_lossy().to_string();
    t.base_dir = save.to_string_lossy().to_string();
    t.content_path = outside.to_string_lossy().to_string();
    t.files = vec![file("../outside.txt", 6, true)];
    delete_torrent_files(&t).await;
    assert!(outside.exists());

    // save_path vide : aucune suppression.
    t.save_path.clear();
    delete_torrent_files(&t).await;
    assert!(outside.exists());
}
