//! Seam de persistance : seul module à ouvrir la base SQLite (`data.sqlite`).
//! Le schéma complet est créé (et migré) ici, dans [`init`].

use crate::config::Config;
use crate::model::Torrent;
use crate::state::LogEntry;
use crate::stats::{HistoryEntry, HistoryPeriod, HistoryTotals, SampleCounts, StatsSample};
use rusqlite::{Connection, params};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const CONFIG_KEY: &str = "config";
/// Durée de rétention des échantillons statistiques.
const SAMPLES_RETENTION_SECS: i64 = 30 * 24 * 3600;
/// Nombre maximal d'entrées d'historique détaillées renvoyées (les totaux de
/// la période, eux, portent sur toutes les entrées ; cf. [`HistoryPeriod`]).
const HISTORY_LIMIT: i64 = 5000;

/// Version courante du schéma (`PRAGMA user_version`).
///
/// - 1 : compteurs par statut dans `samples` ;
/// - 2 : `web_sessions` stocke l'empreinte SHA-256 des jetons et la date de
///   dernière activité. Les sessions existantes (jetons en clair) sont
///   supprimées lors de la migration : les utilisateurs doivent se reconnecter.
const SCHEMA_VERSION: i64 = 2;

/// Bases déjà initialisées dans ce processus : `init` n'est rejoué (CREATE,
/// migrations, chmod) qu'une fois par chemin.
fn initialized() -> &'static Mutex<HashSet<PathBuf>> {
    static INIT: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    INIT.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Journalise une erreur SQLite de schéma (le module n'a pas accès au journal
/// d'activité : la sortie d'erreur suffit pour le diagnostic).
fn report(context: &str, result: rusqlite::Result<()>) -> bool {
    match result {
        Ok(()) => true,
        Err(e) => {
            eprintln!("[storage] {context} : {e}");
            false
        }
    }
}

/// Exécute un `ALTER TABLE … ADD COLUMN` en ignorant uniquement l'erreur
/// « colonne déjà existante » (bases créées directement avec le schéma récent).
fn add_column(conn: &Connection, table: &str, definition: &str) -> bool {
    match conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {definition}"), []) {
        Ok(_) => true,
        Err(e) if e.to_string().contains("duplicate column name") => true,
        Err(e) => {
            eprintln!("[storage] migration {table}.{definition} : {e}");
            false
        }
    }
}

/// Crée toutes les tables (idempotent) et applique les migrations versionnées.
/// Les noms de tables et de colonnes doivent rester stables : les bases
/// existantes en production sont relues telles quelles.
pub fn init(path: &Path) {
    if initialized().lock().unwrap().contains(path) {
        return;
    }
    let conn = match Connection::open(path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[storage] ouverture de {} impossible : {e}", path.display());
            return;
        }
    };
    let mut ok = report(
        "création des tables de base",
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS app_config (key TEXT PRIMARY KEY, payload TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS torrents (hash TEXT PRIMARY KEY, payload TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS logs (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            ts INTEGER NOT NULL,
            level TEXT NOT NULL,
            message TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_logs_id ON logs(id);",
        ),
    );
    ok &= report(
        "création des tables statistiques",
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS samples (
            ts INTEGER PRIMARY KEY,
            speed INTEGER NOT NULL,
            downloaded INTEGER NOT NULL,
            active INTEGER NOT NULL,
            total INTEGER NOT NULL,
            completed INTEGER NOT NULL DEFAULT 0,
            fetching INTEGER NOT NULL DEFAULT 0,
            queued INTEGER NOT NULL DEFAULT 0,
            errors INTEGER NOT NULL DEFAULT 0,
            paused INTEGER NOT NULL DEFAULT 0,
            downloading INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_samples_ts ON samples(ts);
        CREATE TABLE IF NOT EXISTS history (
            hash TEXT NOT NULL,
            completed_on INTEGER NOT NULL,
            name TEXT NOT NULL,
            category TEXT NOT NULL DEFAULT '',
            size INTEGER NOT NULL DEFAULT 0,
            files INTEGER NOT NULL DEFAULT 0,
            added_on INTEGER NOT NULL DEFAULT 0,
            ready_on INTEGER,
            PRIMARY KEY (hash, completed_on)
        );
        CREATE INDEX IF NOT EXISTS idx_history_completed ON history(completed_on);",
        ),
    );
    ok &= report(
        "création de la table des sessions",
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS web_sessions (
            token TEXT PRIMARY KEY,
            expires_at INTEGER NOT NULL,
            last_seen INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_web_sessions_expires ON web_sessions(expires_at);",
        ),
    );
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap_or(0);
    if ok && version < 1 {
        // Bases créées avant l'ajout des compteurs par statut.
        for column in ["completed", "fetching", "queued", "errors", "paused"] {
            ok &= add_column(
                &conn,
                "samples",
                &format!("{column} INTEGER NOT NULL DEFAULT 0"),
            );
        }
    }
    if ok && version < 2 {
        // Jetons de session désormais hachés : les anciennes lignes (jetons en
        // clair) ne peuvent plus correspondre et sont supprimées.
        ok &= add_column(
            &conn,
            "web_sessions",
            "last_seen INTEGER NOT NULL DEFAULT 0",
        );
        ok &= report(
            "invalidation des sessions en clair",
            conn.execute("DELETE FROM web_sessions", []).map(|_| ()),
        );
    }
    if ok && version < SCHEMA_VERSION {
        ok &= report(
            "mise à jour de la version du schéma",
            conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}")),
        );
    }
    // Migration de la colonne `downloading` (exécutée une seule fois : l'ALTER
    // échoue ensuite). Les anciens échantillons comptaient la file d'attente
    // dans `active` : on en déduit `downloading` ligne par ligne, puis on
    // aligne `active` sur la définition du tableau de bord (sans file).
    if conn
        .execute(
            "ALTER TABLE samples ADD COLUMN downloading INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .is_ok()
    {
        let _ = conn.execute(
            "UPDATE samples SET downloading = MAX(active - fetching - queued, 0),
                                active = MAX(active - queued, 0)",
            [],
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            eprintln!("[storage] chmod 600 de {} impossible : {e}", path.display());
        }
    }
    if ok {
        initialized().lock().unwrap().insert(path.to_path_buf());
    }
}

pub fn load_logs(db_path: &Path) -> Vec<LogEntry> {
    init(db_path);
    let Ok(conn) = Connection::open(db_path) else {
        return Vec::new();
    };
    let Ok(mut stmt) =
        conn.prepare("SELECT ts, level, message FROM logs ORDER BY id DESC LIMIT 500")
    else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok(LogEntry {
            ts: row.get(0)?,
            level: row.get(1)?,
            message: row.get(2)?,
        })
    }) else {
        return Vec::new();
    };
    let mut logs: Vec<LogEntry> = rows.filter_map(Result::ok).collect();
    logs.reverse();
    logs
}

/// Nombre d'insertions entre deux purges de la table `logs`.
const LOG_PRUNE_EVERY: u32 = 50;

/// Écrivain de journal : une connexion SQLite conservée (pas de réouverture
/// ni de réinitialisation du schéma à chaque entrée). Utilisé depuis un thread
/// dédié, jamais depuis un worker async.
pub struct LogWriter {
    conn: Connection,
    since_prune: u32,
}

impl LogWriter {
    pub fn open(db_path: &Path) -> Option<Self> {
        init(db_path);
        match Connection::open(db_path) {
            Ok(conn) => Some(Self {
                conn,
                since_prune: 0,
            }),
            Err(e) => {
                eprintln!("[storage] journal : ouverture impossible : {e}");
                None
            }
        }
    }

    pub fn append(&mut self, entry: &LogEntry) {
        if let Err(e) = self.conn.execute(
            "INSERT INTO logs (ts, level, message) VALUES (?1, ?2, ?3)",
            params![entry.ts, entry.level, entry.message],
        ) {
            eprintln!("[storage] écriture du journal impossible : {e}");
            return;
        }
        self.since_prune += 1;
        if self.since_prune >= LOG_PRUNE_EVERY {
            self.since_prune = 0;
            let _ = self.conn.execute(
                "DELETE FROM logs WHERE id NOT IN (SELECT id FROM logs ORDER BY id DESC LIMIT 500)",
                [],
            );
        }
    }
}

pub fn load_config(db_path: &Path, legacy_path: &Path) -> Config {
    init(db_path);
    if let Ok(conn) = Connection::open(db_path)
        && let Ok(payload) = conn.query_row(
            "SELECT payload FROM app_config WHERE key = ?1",
            params![CONFIG_KEY],
            |row| row.get::<_, String>(0),
        )
        && let Ok(config) = serde_json::from_str::<Config>(&payload)
    {
        return config;
    }
    let config = Config::load(legacy_path);
    let _ = save_config(db_path, legacy_path, &config);
    config
}

pub fn save_config(db_path: &Path, legacy_path: &Path, config: &Config) -> rusqlite::Result<()> {
    init(db_path);
    let payload = serde_json::to_string(config)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let conn = Connection::open(db_path)?;
    conn.execute(
        "INSERT INTO app_config (key, payload) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET payload = excluded.payload",
        params![CONFIG_KEY, payload],
    )?;
    // Keep a readable legacy export during the migration window. SQLite remains canonical.
    let _ = config.save(legacy_path);
    Ok(())
}

pub fn load_torrents(db_path: &Path, legacy_path: &Path) -> Vec<Torrent> {
    init(db_path);
    if let Ok(conn) = Connection::open(db_path)
        && let Ok(mut stmt) = conn.prepare("SELECT payload FROM torrents ORDER BY rowid")
        && let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(0))
    {
        let loaded: Vec<Torrent> = rows
            .filter_map(Result::ok)
            .filter_map(|payload| serde_json::from_str(&payload).ok())
            .collect();
        if !loaded.is_empty() || !legacy_path.exists() {
            return loaded;
        }
    }
    let loaded = std::fs::read_to_string(legacy_path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|value| value.get("torrents").cloned())
        .and_then(|value| serde_json::from_value::<Vec<Torrent>>(value).ok())
        .unwrap_or_default();
    save_torrents(db_path, legacy_path, &loaded);
    loaded
}

pub fn save_torrents(db_path: &Path, legacy_path: &Path, torrents: &[Torrent]) {
    init(db_path);
    let Ok(mut conn) = Connection::open(db_path) else {
        return;
    };
    let Ok(tx) = conn.transaction() else { return };
    if tx.execute("DELETE FROM torrents", []).is_err() {
        return;
    }
    for torrent in torrents {
        let Ok(payload) = serde_json::to_string(torrent) else {
            continue;
        };
        if tx
            .execute(
                "INSERT INTO torrents (hash, payload) VALUES (?1, ?2)",
                params![torrent.hash, payload],
            )
            .is_err()
        {
            return;
        }
    }
    let _ = tx.commit();
    let payload = serde_json::json!({ "torrents": torrents });
    if let Ok(data) = serde_json::to_vec_pretty(&payload)
        && let Err(e) = write_atomic(legacy_path, &data)
    {
        eprintln!(
            "[storage] export {} impossible : {e}",
            legacy_path.display()
        );
    }
}

/// Écriture atomique : fichier temporaire (0600) synchronisé puis renommé, de
/// sorte qu'un arrêt brutal ne laisse jamais un fichier tronqué.
pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);
    {
        let mut file = std::fs::File::create(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(data)?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

// --- Sessions web -----------------------------------------------------------

/// Enregistre une session (empreinte du jeton) et purge au passage les
/// sessions expirées.
pub fn insert_session(db_path: &Path, token_hash: &str, expires_at: i64, now: i64, idle: i64) {
    let Ok(conn) = Connection::open(db_path) else {
        return;
    };
    let _ = purge_with(&conn, now, idle);
    if let Err(e) = conn.execute(
        "INSERT OR REPLACE INTO web_sessions (token, expires_at, last_seen) VALUES (?1, ?2, ?3)",
        params![token_hash, expires_at, now],
    ) {
        eprintln!("[storage] création de session impossible : {e}");
    }
}

/// Vérifie une session (expiration absolue et d'inactivité) et met à jour sa
/// dernière activité si elle date de plus de `touch_after` secondes.
pub fn touch_session(
    db_path: &Path,
    token_hash: &str,
    now: i64,
    idle: i64,
    touch_after: i64,
) -> bool {
    let Ok(conn) = Connection::open(db_path) else {
        return false;
    };
    let Ok((expires_at, last_seen)) = conn.query_row(
        "SELECT expires_at, last_seen FROM web_sessions WHERE token = ?1",
        params![token_hash],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
    ) else {
        return false;
    };
    if expires_at <= now || now - last_seen >= idle {
        return false;
    }
    if now - last_seen >= touch_after {
        let _ = conn.execute(
            "UPDATE web_sessions SET last_seen = ?1 WHERE token = ?2",
            params![now, token_hash],
        );
    }
    true
}

/// Date d'expiration absolue d'une session, si elle existe.
#[cfg(test)]
pub fn session_expiry(db_path: &Path, token_hash: &str) -> Option<i64> {
    let conn = Connection::open(db_path).ok()?;
    conn.query_row(
        "SELECT expires_at FROM web_sessions WHERE token = ?1",
        params![token_hash],
        |row| row.get::<_, i64>(0),
    )
    .ok()
}

pub fn delete_session(db_path: &Path, token_hash: &str) {
    if let Ok(conn) = Connection::open(db_path) {
        let _ = conn.execute(
            "DELETE FROM web_sessions WHERE token = ?1",
            params![token_hash],
        );
    }
}

/// Supprime toutes les sessions sauf `keep` (empreinte ; toutes si `None`).
pub fn delete_sessions_except(db_path: &Path, keep: Option<&str>) {
    let Ok(conn) = Connection::open(db_path) else {
        return;
    };
    let result = match keep {
        Some(keep) => conn.execute("DELETE FROM web_sessions WHERE token != ?1", params![keep]),
        None => conn.execute("DELETE FROM web_sessions", []),
    };
    if let Err(e) = result {
        eprintln!("[storage] révocation des sessions impossible : {e}");
    }
}

fn purge_with(conn: &Connection, now: i64, idle: i64) -> rusqlite::Result<usize> {
    conn.execute(
        "DELETE FROM web_sessions WHERE expires_at <= ?1 OR last_seen <= ?2",
        params![now, now - idle],
    )
}

/// Supprime les sessions expirées (absolu ou inactivité) ; renvoie leur nombre.
pub fn purge_sessions(db_path: &Path, now: i64, idle: i64) -> usize {
    Connection::open(db_path)
        .and_then(|conn| purge_with(&conn, now, idle))
        .unwrap_or(0)
}

// --- Statistiques et historique ---------------------------------------------

/// Enregistre un échantillon et purge ceux qui dépassent la rétention.
pub fn insert_sample(db_path: &Path, ts: i64, c: &SampleCounts) {
    let Ok(conn) = Connection::open(db_path) else {
        return;
    };
    let inserted = conn.execute(
        "INSERT OR REPLACE INTO samples
         (ts, speed, downloaded, active, total, completed, fetching, queued, errors, paused,
          downloading)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            ts,
            c.speed as i64,
            c.downloaded as i64,
            c.active as i64,
            c.total as i64,
            c.completed as i64,
            c.fetching as i64,
            c.queued as i64,
            c.errors as i64,
            c.paused as i64,
            c.downloading as i64,
        ],
    );
    if inserted.is_ok() {
        let _ = conn.execute(
            "DELETE FROM samples WHERE ts < ?1",
            params![ts - SAMPLES_RETENTION_SECS],
        );
    }
}

/// Échantillons depuis `since`, agrégés par seaux de `bucket` secondes.
///
/// Toutes les colonnes sont agrégées de la même façon : moyenne arrondie sur
/// le seau (cohérente entre colonnes, contrairement à un maximum pris colonne
/// par colonne qui pouvait mêler des instants différents). Seule la pointe de
/// débit (`speed_max`) est un maximum.
pub fn load_samples(db_path: &Path, since: i64, bucket: i64) -> Vec<StatsSample> {
    let Ok(conn) = Connection::open(db_path) else {
        return Vec::new();
    };
    let Ok(mut stmt) = conn.prepare(
        "SELECT (ts / ?2) * ?2 AS b,
                CAST(ROUND(AVG(speed)) AS INTEGER), CAST(ROUND(AVG(downloaded)) AS INTEGER),
                CAST(ROUND(AVG(active)) AS INTEGER), CAST(ROUND(AVG(total)) AS INTEGER),
                CAST(ROUND(AVG(completed)) AS INTEGER), CAST(ROUND(AVG(fetching)) AS INTEGER),
                CAST(ROUND(AVG(queued)) AS INTEGER), CAST(ROUND(AVG(errors)) AS INTEGER),
                CAST(ROUND(AVG(paused)) AS INTEGER), MAX(speed),
                CAST(ROUND(AVG(downloading)) AS INTEGER)
         FROM samples WHERE ts >= ?1 GROUP BY b ORDER BY b",
    ) else {
        return Vec::new();
    };
    let rows = stmt.query_map(params![since, bucket], |row| {
        Ok(StatsSample {
            ts: row.get(0)?,
            speed: row.get::<_, i64>(1)?.max(0) as u64,
            downloaded: row.get::<_, i64>(2)?.max(0) as u64,
            active: row.get::<_, i64>(3)?.max(0) as usize,
            total: row.get::<_, i64>(4)?.max(0) as usize,
            completed: row.get::<_, i64>(5)?.max(0) as usize,
            downloading: row.get::<_, i64>(11)?.max(0) as usize,
            fetching: row.get::<_, i64>(6)?.max(0) as usize,
            queued: row.get::<_, i64>(7)?.max(0) as usize,
            errors: row.get::<_, i64>(8)?.max(0) as usize,
            paused: row.get::<_, i64>(9)?.max(0) as usize,
            speed_max: row.get::<_, i64>(10)?.max(0) as u64,
        })
    });
    rows.map(|items| items.filter_map(Result::ok).collect())
        .unwrap_or_default()
}

/// Insère des entrées d'historique ; une complétion déjà connue est ignorée.
pub fn insert_history(db_path: &Path, entries: &[HistoryEntry]) {
    if entries.is_empty() {
        return;
    }
    let Ok(conn) = Connection::open(db_path) else {
        return;
    };
    for e in entries {
        let _ = conn.execute(
            "INSERT OR IGNORE INTO history
             (hash, completed_on, name, category, size, files, added_on, ready_on)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                e.hash,
                e.completed_on,
                e.name,
                e.category,
                e.size as i64,
                e.files as i64,
                e.added_on,
                e.ready_on,
            ],
        );
    }
}

/// Téléchargements terminés depuis `since` (plus récents d'abord, au plus
/// [`HISTORY_LIMIT`]), totaux globaux et totaux exacts de la période.
pub fn load_history(
    db_path: &Path,
    since: i64,
) -> (Vec<HistoryEntry>, HistoryTotals, HistoryPeriod) {
    load_history_limited(db_path, since, HISTORY_LIMIT)
}

fn load_history_limited(
    db_path: &Path,
    since: i64,
    limit: i64,
) -> (Vec<HistoryEntry>, HistoryTotals, HistoryPeriod) {
    let Ok(conn) = Connection::open(db_path) else {
        return Default::default();
    };
    let totals = conn
        .query_row(
            "SELECT COUNT(*), COALESCE(SUM(size), 0), MIN(completed_on) FROM history",
            [],
            |row| {
                Ok(HistoryTotals {
                    count: row.get::<_, i64>(0)?.max(0) as u64,
                    bytes: row.get::<_, i64>(1)?.max(0) as u64,
                    first_completed_on: row.get(2)?,
                })
            },
        )
        .unwrap_or_default();
    let mut period = conn
        .query_row(
            "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM history WHERE completed_on >= ?1",
            params![since],
            |row| {
                Ok(HistoryPeriod {
                    count: row.get::<_, i64>(0)?.max(0) as u64,
                    bytes: row.get::<_, i64>(1)?.max(0) as u64,
                    ..Default::default()
                })
            },
        )
        .unwrap_or_default();
    period.limit = limit.max(0) as u64;
    period.truncated = period.count > period.limit;
    let Ok(mut stmt) = conn.prepare(
        "SELECT hash, name, category, size, files, added_on, ready_on, completed_on
         FROM history WHERE completed_on >= ?1 ORDER BY completed_on DESC LIMIT ?2",
    ) else {
        return (Vec::new(), totals, period);
    };
    let items = stmt
        .query_map(params![since, limit], |row| {
            Ok(HistoryEntry {
                hash: row.get(0)?,
                name: row.get(1)?,
                category: row.get(2)?,
                size: row.get::<_, i64>(3)?.max(0) as u64,
                files: row.get::<_, i64>(4)?.max(0) as usize,
                added_on: row.get(5)?,
                ready_on: row.get(6)?,
                completed_on: row.get(7)?,
            })
        })
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default();
    (items, totals, period)
}

#[cfg(test)]
mod tests {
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
}
