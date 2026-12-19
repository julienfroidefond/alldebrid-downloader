use crate::config::Config;
use crate::model::Torrent;
use crate::state::LogEntry;
use rusqlite::{Connection, params};
use std::path::Path;

const CONFIG_KEY: &str = "config";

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
