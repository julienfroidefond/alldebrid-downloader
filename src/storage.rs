//! Seam de persistance : seul module à ouvrir la base SQLite (`data.sqlite`).
//! Le schéma complet est créé (et migré) ici, dans [`init`].

use crate::config::Config;
use crate::model::Torrent;
use crate::state::LogEntry;
use crate::stats::{HistoryEntry, HistoryTotals, SampleCounts, StatsSample};
use rusqlite::{Connection, params};
use std::path::Path;

const CONFIG_KEY: &str = "config";
/// Durée de rétention des échantillons statistiques.
const SAMPLES_RETENTION_SECS: i64 = 30 * 24 * 3600;
/// Nombre maximal d'entrées d'historique renvoyées.
const HISTORY_LIMIT: i64 = 5000;

/// Crée toutes les tables (idempotent) et applique les migrations de colonnes.
/// Les noms de tables et de colonnes doivent rester stables : les bases
/// existantes en production sont relues telles quelles.
pub fn init(path: &Path) {
    let Ok(conn) = Connection::open(path) else {
        return;
    };
    let _ = conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS app_config (key TEXT PRIMARY KEY, payload TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS torrents (hash TEXT PRIMARY KEY, payload TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS logs (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            ts INTEGER NOT NULL,
            level TEXT NOT NULL,
            message TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_logs_id ON logs(id);",
    );
    let _ = conn.execute_batch(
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
            paused INTEGER NOT NULL DEFAULT 0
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
    );
    let _ = conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS web_sessions (
            token TEXT PRIMARY KEY,
            expires_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_web_sessions_expires ON web_sessions(expires_at);",
    );
    // Migration des bases créées avant l'ajout des compteurs par statut.
    for column in ["completed", "fetching", "queued", "errors", "paused"] {
        let _ = conn.execute(
            &format!("ALTER TABLE samples ADD COLUMN {column} INTEGER NOT NULL DEFAULT 0"),
            [],
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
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

pub fn append_log(db_path: &Path, entry: &LogEntry) {
    init(db_path);
    let Ok(conn) = Connection::open(db_path) else {
        return;
    };
    let _ = conn.execute(
        "INSERT INTO logs (ts, level, message) VALUES (?1, ?2, ?3)",
        params![entry.ts, entry.level, entry.message],
    );
    let _ = conn.execute(
        "DELETE FROM logs WHERE id NOT IN (SELECT id FROM logs ORDER BY id DESC LIMIT 500)",
        [],
    );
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
    if let Ok(data) = serde_json::to_vec_pretty(&payload) {
        let _ = std::fs::write(legacy_path, data);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(legacy_path, std::fs::Permissions::from_mode(0o600));
        }
    }
}

// --- Sessions web -----------------------------------------------------------

/// Enregistre une session et purge au passage les sessions expirées.
pub fn insert_session(db_path: &Path, token: &str, expires_at: i64, now: i64) {
    let Ok(conn) = Connection::open(db_path) else {
        return;
    };
    let _ = conn.execute(
        "DELETE FROM web_sessions WHERE expires_at <= ?1",
        params![now],
    );
    let _ = conn.execute(
        "INSERT OR REPLACE INTO web_sessions (token, expires_at) VALUES (?1, ?2)",
        params![token, expires_at],
    );
}

/// Date d'expiration d'une session, si elle existe.
pub fn session_expiry(db_path: &Path, token: &str) -> Option<i64> {
    let conn = Connection::open(db_path).ok()?;
    conn.query_row(
        "SELECT expires_at FROM web_sessions WHERE token = ?1",
        params![token],
        |row| row.get::<_, i64>(0),
    )
    .ok()
}

pub fn delete_session(db_path: &Path, token: &str) {
    if let Ok(conn) = Connection::open(db_path) {
        let _ = conn.execute("DELETE FROM web_sessions WHERE token = ?1", params![token]);
    }
}

/// Supprime toutes les sessions sauf `keep` (toutes si `None`).
pub fn delete_sessions_except(db_path: &Path, keep: Option<&str>) {
    let Ok(conn) = Connection::open(db_path) else {
        return;
    };
    let _ = match keep {
        Some(keep) => conn.execute("DELETE FROM web_sessions WHERE token != ?1", params![keep]),
        None => conn.execute("DELETE FROM web_sessions", []),
    };
}

// --- Statistiques et historique ---------------------------------------------

/// Enregistre un échantillon et purge ceux qui dépassent la rétention.
pub fn insert_sample(db_path: &Path, ts: i64, c: &SampleCounts) {
    let Ok(conn) = Connection::open(db_path) else {
        return;
    };
    let inserted = conn.execute(
        "INSERT OR REPLACE INTO samples
         (ts, speed, downloaded, active, total, completed, fetching, queued, errors, paused)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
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
pub fn load_samples(db_path: &Path, since: i64, bucket: i64) -> Vec<StatsSample> {
    let Ok(conn) = Connection::open(db_path) else {
        return Vec::new();
    };
    let Ok(mut stmt) = conn.prepare(
        "SELECT (ts / ?2) * ?2 AS b, CAST(AVG(speed) AS INTEGER), MAX(downloaded), MAX(active),
                MAX(total), MAX(completed), MAX(fetching), MAX(queued), MAX(errors),
                MAX(paused), MAX(speed)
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

/// Téléchargements terminés depuis `since` (plus récents d'abord) et totaux globaux.
pub fn load_history(db_path: &Path, since: i64) -> (Vec<HistoryEntry>, HistoryTotals) {
    let Ok(conn) = Connection::open(db_path) else {
        return (Vec::new(), HistoryTotals::default());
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
    let Ok(mut stmt) = conn.prepare(
        "SELECT hash, name, category, size, files, added_on, ready_on, completed_on
         FROM history WHERE completed_on >= ?1 ORDER BY completed_on DESC LIMIT ?2",
    ) else {
        return (Vec::new(), totals);
    };
    let items = stmt
        .query_map(params![since, HISTORY_LIMIT], |row| {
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
    (items, totals)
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
    }
}
