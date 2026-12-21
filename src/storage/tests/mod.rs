use crate::test_support::TempDir;

#[test]
fn legacy_samples_table_is_migrated() {
    let dir = TempDir::new();
    let path = dir.child("data.sqlite");
    let conn = super::Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TABLE samples (ts INTEGER PRIMARY KEY, speed INTEGER NOT NULL,
         downloaded INTEGER NOT NULL, active INTEGER NOT NULL, total INTEGER NOT NULL);
         INSERT INTO samples VALUES (1, 2, 3, 4, 5);",
    )
    .unwrap();
    drop(conn);
    super::init(&path);
    let samples = super::load_samples(&path, 0, 1);
    assert_eq!(samples.len(), 1);
    assert_eq!(samples[0].total, 5);
    assert_eq!(samples[0].paused, 0);
    // Ancien format : `active` incluait la file ; rien en file ici.
    assert_eq!(samples[0].downloading, 4);
    assert_eq!(samples[0].active, 4);
}

#[test]
fn downloading_migration_splits_queue_from_active_once() {
    let dir = TempDir::new();
    let path = dir.child("data.sqlite");
    let conn = super::Connection::open(&path).unwrap();
    // Schéma antérieur à `downloading` : active = vers le disque + AllDebrid + file.
    conn.execute_batch(
        "CREATE TABLE samples (ts INTEGER PRIMARY KEY, speed INTEGER NOT NULL,
         downloaded INTEGER NOT NULL, active INTEGER NOT NULL, total INTEGER NOT NULL,
         completed INTEGER NOT NULL DEFAULT 0, fetching INTEGER NOT NULL DEFAULT 0,
         queued INTEGER NOT NULL DEFAULT 0, errors INTEGER NOT NULL DEFAULT 0,
         paused INTEGER NOT NULL DEFAULT 0);
         INSERT INTO samples (ts, speed, downloaded, active, total, fetching, queued)
         VALUES (10, 0, 0, 6, 9, 2, 3);",
    )
    .unwrap();
    drop(conn);
    super::init(&path);
    // Une seconde initialisation ne doit pas réappliquer la migration.
    super::init(&path);
    let s = &super::load_samples(&path, 0, 1)[0];
    assert_eq!(s.downloading, 1);
    assert_eq!(s.fetching, 2);
    assert_eq!(s.queued, 3);
    assert_eq!(s.active, 3, "active = vers le disque + AllDebrid");
}

#[test]
fn samples_are_averaged_consistently_per_bucket() {
    let dir = TempDir::new();
    let path = dir.child("data.sqlite");
    super::init(&path);
    let counts =
        |downloading: usize, fetching: usize, queued: usize, speed: u64| super::SampleCounts {
            speed,
            active: downloading + fetching,
            downloading,
            fetching,
            queued,
            ..Default::default()
        };
    // Deux instants d'un même seau de 100 s : les maxima par colonne
    // (3 vers le disque, 3 chez AllDebrid) ne se sont jamais produits ensemble.
    super::insert_sample(&path, 1_000, &counts(3, 0, 1, 100));
    super::insert_sample(&path, 1_050, &counts(0, 3, 2, 300));
    super::insert_sample(&path, 1_100, &counts(1, 1, 0, 50));
    let samples = super::load_samples(&path, 0, 100);
    assert_eq!(samples.len(), 2);
    let first = &samples[0];
    assert_eq!(first.ts, 1_000);
    // Moyennes arrondies (1,5 → 2) et cohérentes entre colonnes.
    assert_eq!(first.downloading, 2);
    assert_eq!(first.fetching, 2);
    assert_eq!(first.queued, 2);
    assert_eq!(first.active, 3);
    assert_eq!(first.speed, 200);
    assert_eq!(first.speed_max, 300, "la pointe reste un maximum");
    assert_eq!(samples[1].downloading, 1);
}

#[test]
fn history_period_totals_cover_the_whole_period_when_truncated() {
    let dir = TempDir::new();
    let path = dir.child("data.sqlite");
    super::init(&path);
    let entries: Vec<super::HistoryEntry> = (0..5)
        .map(|i| super::HistoryEntry {
            hash: format!("h{i}"),
            name: format!("n{i}"),
            category: String::new(),
            size: 100,
            files: 1,
            added_on: 0,
            ready_on: None,
            completed_on: 1_000 + i,
        })
        .collect();
    super::insert_history(&path, &entries);
    let (items, totals, period) = super::load_history_limited(&path, 1_001, 2);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].completed_on, 1_004, "plus récents d'abord");
    assert_eq!(period.count, 4);
    assert_eq!(period.bytes, 400);
    assert!(period.truncated);
    assert_eq!(period.limit, 2);
    assert_eq!(totals.count, 5);
    let (items, _, period) = super::load_history(&path, 1_001);
    assert_eq!(items.len(), 4);
    assert!(!period.truncated);
}

#[test]
fn legacy_plaintext_sessions_are_invalidated_by_migration() {
    let dir = TempDir::new();
    let path = dir.child("data.sqlite");
    // Base d'avant la migration : jetons en clair, sans last_seen.
    let conn = super::Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TABLE web_sessions (token TEXT PRIMARY KEY, expires_at INTEGER NOT NULL);
         INSERT INTO web_sessions VALUES ('jeton-en-clair', 99999999999);",
    )
    .unwrap();
    drop(conn);
    super::init(&path);
    assert!(super::session_expiry(&path, "jeton-en-clair").is_none());
    let conn = super::Connection::open(&path).unwrap();
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, super::SCHEMA_VERSION);
    drop(conn);

    // Nouvelle session (empreinte) : la colonne last_seen est utilisable.
    let now = crate::model::now();
    super::insert_session(&path, "empreinte", now + 100, now, 1000);
    assert!(super::touch_session(&path, "empreinte", now, 1000, 60));
    assert!(!super::touch_session(
        &path,
        "empreinte",
        now + 1000,
        1000,
        60
    ));
    assert_eq!(super::purge_sessions(&path, now + 1000, 1000), 1);
}

#[test]
fn init_reports_failure_and_is_not_memoized_on_error() {
    let dir = TempDir::new();
    // Un dossier à la place de la base : l'initialisation échoue.
    let path = dir.child("data.sqlite");
    std::fs::create_dir_all(&path).unwrap();
    super::init(&path);
    assert!(!super::initialized().lock().unwrap().contains(&path));
    let ok = dir.child("ok.sqlite");
    super::init(&ok);
    assert!(super::initialized().lock().unwrap().contains(&ok));
}

#[test]
fn torrents_export_is_written_atomically() {
    let dir = TempDir::new();
    let db = dir.child("data.sqlite");
    let legacy = dir.child("torrents.json");
    super::init(&db);
    std::fs::write(&legacy, b"ancien contenu").unwrap();
    super::save_torrents(&db, &legacy, &[]);
    let text = std::fs::read_to_string(&legacy).unwrap();
    assert!(text.contains("\"torrents\""));
    assert!(!dir.child("torrents.json.tmp").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&legacy).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn log_writer_appends_and_prunes() {
    let dir = TempDir::new();
    let db = dir.child("data.sqlite");
    let mut w = super::LogWriter::open(&db).unwrap();
    for i in 0..600 {
        w.append(&crate::state::LogEntry {
            ts: i,
            level: "INFO".into(),
            message: format!("m{i}"),
        });
    }
    let logs = super::load_logs(&db);
    assert_eq!(logs.len(), 500);
    assert_eq!(logs.last().unwrap().message, "m599");
}
