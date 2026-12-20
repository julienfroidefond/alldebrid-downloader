use crate::alldebrid::{AdPin, AdUserInfo, AllDebrid};
use crate::config::Config;
use crate::model::{FileStatus, Torrent, TorrentState, now};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64};
use time::{OffsetDateTime, UtcOffset};
use tokio::sync::{Notify, RwLock};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct LogEntry {
    pub ts: i64,
    pub level: String,
    pub message: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct StatsSample {
    pub ts: i64,
    pub speed: u64,
    pub downloaded: u64,
    pub active: usize,
    pub total: usize,
    pub completed: usize,
    pub fetching: usize,
    pub queued: usize,
    pub errors: usize,
    pub paused: usize,
    /// Vitesse maximale observée dans le seau d'agrégation
    pub speed_max: u64,
}

/// Un téléchargement terminé, conservé même après suppression du torrent.
#[derive(Serialize, Clone, Debug)]
pub struct HistoryEntry {
    pub hash: String,
    pub name: String,
    pub category: String,
    pub size: u64,
    pub files: usize,
    pub added_on: i64,
    pub ready_on: Option<i64>,
    pub completed_on: i64,
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct HistoryTotals {
    pub count: u64,
    pub bytes: u64,
    pub first_completed_on: Option<i64>,
}

impl HistoryEntry {
    pub fn from_torrent(t: &Torrent) -> Option<Self> {
        let completed_on = t.completion_on?;
        Some(Self {
            hash: t.hash.clone(),
            name: t.name.clone(),
            category: t.category.clone(),
            size: if t.size > 0 { t.size } else { t.total_size },
            files: t.files.iter().filter(|f| f.selected).count(),
            added_on: t.added_on,
            ready_on: t.ready_on,
            completed_on,
        })
    }
}

fn insert_history(conn: &rusqlite::Connection, e: &HistoryEntry) -> rusqlite::Result<usize> {
    conn.execute(
        "INSERT OR IGNORE INTO history
         (hash, completed_on, name, category, size, files, added_on, ready_on)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        rusqlite::params![
            e.hash,
            e.completed_on,
            e.name,
            e.category,
            e.size as i64,
            e.files as i64,
            e.added_on,
            e.ready_on,
        ],
    )
}

#[derive(Clone)]
pub struct DownloadControl {
    pub id: Uuid,
    pub cancel: CancellationToken,
}

#[derive(Clone, Debug, Default)]
pub struct LoginAttempt {
    pub failures: u32,
    pub first_failure_at: i64,
    pub locked_until: i64,
}

const LOGIN_WINDOW_SECS: i64 = 600;
const LOGIN_MAX_FAILURES: u32 = 5;
const LOGIN_LOCK_BASE_SECS: i64 = 60;
const LOGIN_LOCK_MAX_SECS: i64 = 900;
const LOGIN_SUCCESS_LOG_DEDUP_SECS: i64 = 5;

fn sanitize_log_message(message: &str) -> String {
    let cleaned: String = message
        .chars()
        .map(|c| {
            if c == '\n' || c == '\r' || c == '\t' || c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect();
    if cleaned.chars().count() > 2000 {
        let mut out: String = cleaned.chars().take(2000).collect();
        out.push('…');
        out
    } else {
        cleaned
    }
}

pub struct AppState {
    pub data_dir: PathBuf,
    pub config_path: PathBuf,
    pub state_path: PathBuf,
    pub stats_path: PathBuf,
    pub config: RwLock<Config>,
    pub torrents: RwLock<HashMap<String, Torrent>>,
    pub logs: Mutex<VecDeque<LogEntry>>,
    pub sessions: RwLock<HashMap<String, i64>>,
    pub controls: Mutex<HashMap<String, DownloadControl>>,
    pub alldebrid_user: RwLock<Option<AdUserInfo>>,
    pub alldebrid_user_error: RwLock<Option<String>>,
    pub pin_pending: RwLock<Option<AdPin>>,
    pub notify: Notify,
    pub rid: AtomicU64,
    #[allow(dead_code)]
    pub started_at: i64,
    pub http: Client,
    pub api_base: String,
    /// Autorise le téléchargement d'URL .torrent vers des adresses privées
    /// (uniquement activé dans les tests ; toujours false en production).
    pub allow_private_url_fetch: AtomicBool,
    pub last_ad_error: Mutex<Option<String>>,
    pub login_attempts: Mutex<HashMap<String, LoginAttempt>>,
    pub recent_login_success_logs: Mutex<HashMap<String, i64>>,
    save_lock: tokio::sync::Mutex<()>,
}

fn format_ts(ts: i64) -> String {
    let format = time::macros::format_description!("[year]-[month]-[day] [hour]:[minute]:[second]");
    OffsetDateTime::from_unix_timestamp(ts)
        .ok()
        .and_then(|d| {
            let offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
            d.to_offset(offset).format(&format).ok()
        })
        .unwrap_or_else(|| ts.to_string())
}

impl AppState {
    pub async fn new(
        data_dir: PathBuf,
        config_path: PathBuf,
        state_path: PathBuf,
        config: Config,
        http: Client,
        api_base: String,
    ) -> Self {
        let _ = tokio::fs::create_dir_all(&data_dir).await;
        let stats_path = data_dir.join("data.sqlite");
        init_stats_db(&stats_path);
        crate::storage::init(&stats_path);
        let persisted_logs = crate::storage::load_logs(&stats_path);
        let mut torrents: HashMap<String, Torrent> = HashMap::new();
        let persisted = crate::storage::load_torrents(&stats_path, &state_path);
        if let Ok(conn) = rusqlite::Connection::open(&stats_path) {
            for t in persisted
                .iter()
                .filter(|t| t.state == TorrentState::Completed)
            {
                if let Some(entry) = HistoryEntry::from_torrent(t) {
                    let _ = insert_history(&conn, &entry);
                }
            }
        }
        for mut t in persisted {
            if t.uid.is_empty() {
                t.uid = Uuid::new_v4().to_string();
            }
            // Un téléchargement interrompu par l'arrêt du serveur repart en file.
            if t.state == TorrentState::Downloading {
                t.state = if t.paused {
                    TorrentState::Paused
                } else {
                    TorrentState::Queued
                };
            }
            t.dlspeed = 0;
            for f in &mut t.files {
                if f.status == FileStatus::Downloading {
                    f.status = FileStatus::Pending;
                }
            }
            if !t.hash.is_empty() {
                torrents.insert(t.hash.clone(), t);
            }
        }
        Self {
            data_dir,
            config_path,
            state_path,
            stats_path,
            config: RwLock::new(config),
            torrents: RwLock::new(torrents),
            logs: Mutex::new(VecDeque::from(persisted_logs)),
            sessions: RwLock::new(HashMap::new()),
            controls: Mutex::new(HashMap::new()),
            alldebrid_user: RwLock::new(None),
            alldebrid_user_error: RwLock::new(None),
            pin_pending: RwLock::new(None),
            notify: Notify::new(),
            rid: AtomicU64::new(0),
            started_at: now(),
            http,
            api_base,
            allow_private_url_fetch: AtomicBool::new(false),
            last_ad_error: Mutex::new(None),
            login_attempts: Mutex::new(HashMap::new()),
            recent_login_success_logs: Mutex::new(HashMap::new()),
            save_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Retourne le nombre de secondes avant autorisation de nouvelle tentative,
    /// si la clé (ip + utilisateur) est temporairement bloquée.
    pub fn login_retry_after(&self, key: &str) -> Option<i64> {
        let mut attempts = self.login_attempts.lock().unwrap();
        let now_ts = now();
        let entry = attempts.get(key)?;
        if entry.locked_until > now_ts {
            Some(entry.locked_until - now_ts)
        } else {
            if entry.locked_until != 0 {
                attempts.remove(key);
            }
            None
        }
    }

    /// Enregistre un échec de connexion et applique un verrouillage progressif.
    pub fn record_login_failure(&self, key: &str) {
        let mut attempts = self.login_attempts.lock().unwrap();
        let now_ts = now();
        if attempts.len() > 1024 {
            attempts.retain(|_, a| now_ts - a.first_failure_at < 3600);
        }
        let entry = attempts.entry(key.to_string()).or_default();
        if entry.locked_until != 0 && entry.locked_until <= now_ts {
            *entry = LoginAttempt::default();
        }
        if entry.first_failure_at == 0 || now_ts - entry.first_failure_at > LOGIN_WINDOW_SECS {
            entry.failures = 0;
            entry.first_failure_at = now_ts;
        }
        entry.failures = entry.failures.saturating_add(1);
        if entry.failures >= LOGIN_MAX_FAILURES {
            let extra = (entry.failures - LOGIN_MAX_FAILURES).min(4);
            let lock = (LOGIN_LOCK_BASE_SECS << extra).min(LOGIN_LOCK_MAX_SECS);
            entry.locked_until = now_ts + lock;
        }
    }

    pub fn record_login_success(&self, key: &str) {
        self.login_attempts.lock().unwrap().remove(key);
    }

    /// Returns whether a successful-login event should be added to the activity log.
    ///
    /// Login clients are allowed to create fresh sessions, but repeated identical
    /// requests within a short window must not flood the visible activity journal.
    pub fn should_log_login_success(&self, key: &str) -> bool {
        let now_ts = now();
        let mut recent = self.recent_login_success_logs.lock().unwrap();
        recent.retain(|_, ts| now_ts.saturating_sub(*ts) < LOGIN_SUCCESS_LOG_DEDUP_SECS);
        if recent
            .get(key)
            .is_some_and(|ts| now_ts.saturating_sub(*ts) < LOGIN_SUCCESS_LOG_DEDUP_SECS)
        {
            return false;
        }
        recent.insert(key.to_string(), now_ts);
        true
    }

    pub fn alldebrid(&self, token: impl Into<String>) -> AllDebrid {
        AllDebrid::with_base(self.http.clone(), token, self.api_base.clone())
    }

    /// Persists one low-frequency sample used by the statistics dashboard.
    pub async fn record_stats_sample(&self) {
        let (speed, downloaded, active, total, completed, fetching, queued, errors, paused): (
            u64,
            u64,
            usize,
            usize,
            usize,
            usize,
            usize,
            usize,
            usize,
        ) = {
            let torrents = self.torrents.read().await;
            (
                torrents
                    .values()
                    .filter(|t| t.state == crate::model::TorrentState::Downloading)
                    .map(|t| t.dlspeed)
                    .sum(),
                torrents.values().map(|t| t.downloaded).sum(),
                torrents
                    .values()
                    .filter(|t| {
                        matches!(
                            t.state,
                            crate::model::TorrentState::Downloading
                                | crate::model::TorrentState::Fetching
                                | crate::model::TorrentState::Queued
                        )
                    })
                    .count(),
                torrents.len(),
                torrents
                    .values()
                    .filter(|t| t.state == crate::model::TorrentState::Completed)
                    .count(),
                torrents
                    .values()
                    .filter(|t| t.state == crate::model::TorrentState::Fetching)
                    .count(),
                torrents
                    .values()
                    .filter(|t| t.state == crate::model::TorrentState::Queued)
                    .count(),
                torrents
                    .values()
                    .filter(|t| t.state == crate::model::TorrentState::Error)
                    .count(),
                torrents
                    .values()
                    .filter(|t| t.state == crate::model::TorrentState::Paused)
                    .count(),
            )
        };
        let path = self.stats_path.clone();
        let ts = now();
        let _ = tokio::task::spawn_blocking(move || -> rusqlite::Result<()> {
            let conn = rusqlite::Connection::open(path)?;
            conn.execute(
                "INSERT OR REPLACE INTO samples
                 (ts, speed, downloaded, active, total, completed, fetching, queued, errors, paused)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                rusqlite::params![
                    ts,
                    speed as i64,
                    downloaded as i64,
                    active as i64,
                    total as i64,
                    completed as i64,
                    fetching as i64,
                    queued as i64,
                    errors as i64,
                    paused as i64,
                ],
            )?;
            conn.execute(
                "DELETE FROM samples WHERE ts < ?1",
                rusqlite::params![ts - 30 * 24 * 3600],
            )?;
            rusqlite::Result::Ok(())
        })
        .await;
    }

    /// Returns samples since `since`, aggregated in buckets of `bucket` seconds
    /// so that long ranges stay light (≈ a few hundred points).
    pub async fn stats_samples(&self, since: i64, bucket: i64) -> Vec<StatsSample> {
        let path = self.stats_path.clone();
        let bucket = bucket.max(1);
        tokio::task::spawn_blocking(move || {
            let Ok(conn) = rusqlite::Connection::open(path) else {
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
            let rows = stmt.query_map(rusqlite::params![since, bucket], |row| {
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
        })
        .await
        .unwrap_or_default()
    }

    /// Records a finished download in the persistent history.
    pub async fn record_completion(&self, torrent: &Torrent) {
        let Some(entry) = HistoryEntry::from_torrent(torrent) else {
            return;
        };
        let path = self.stats_path.clone();
        let _ = tokio::task::spawn_blocking(move || -> rusqlite::Result<()> {
            let conn = rusqlite::Connection::open(path)?;
            insert_history(&conn, &entry)?;
            Ok(())
        })
        .await;
    }

    /// Finished downloads since `since` (most recent first) and all-time totals.
    pub async fn history(&self, since: i64) -> (Vec<HistoryEntry>, HistoryTotals) {
        let path = self.stats_path.clone();
        tokio::task::spawn_blocking(move || {
            let Ok(conn) = rusqlite::Connection::open(path) else {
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
                 FROM history WHERE completed_on >= ?1 ORDER BY completed_on DESC LIMIT 5000",
            ) else {
                return (Vec::new(), totals);
            };
            let items = stmt
                .query_map(rusqlite::params![since], |row| {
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
        })
        .await
        .unwrap_or_default()
    }

    pub fn log(&self, level: &str, message: impl Into<String>) {
        let message = sanitize_log_message(&message.into());
        let ts = now();
        eprintln!("{} [{}] {}", format_ts(ts), level, message);
        let entry = LogEntry {
            ts,
            level: level.to_string(),
            message,
        };
        crate::storage::append_log(&self.stats_path, &entry);
        if let Ok(mut logs) = self.logs.lock() {
            logs.push_back(entry);
            while logs.len() > 500 {
                logs.pop_front();
            }
        }
    }

    pub fn log_once_ad_error(&self, err: &str) {
        let mut last = self.last_ad_error.lock().unwrap();
        if last.as_deref() != Some(err) {
            *last = Some(err.to_string());
            drop(last);
            self.log("WARN", format!("AllDebrid: {err}"));
        }
    }

    pub fn clear_ad_error(&self) {
        *self.last_ad_error.lock().unwrap() = None;
    }

    pub async fn save(&self) {
        let _guard = self.save_lock.lock().await;
        let torrents: Vec<Torrent> = {
            let map = self.torrents.read().await;
            map.values().cloned().collect()
        };
        crate::storage::save_torrents(&self.stats_path, &self.state_path, &torrents);
    }

    pub async fn save_config(&self) {
        let cfg = self.config.read().await.clone();
        if let Err(e) = crate::storage::save_config(&self.stats_path, &self.config_path, &cfg) {
            self.log(
                "ERROR",
                format!("Sauvegarde de la configuration impossible: {e}"),
            );
        }
    }

    pub fn notify_worker(&self) {
        self.notify.notify_one();
    }

    pub async fn create_session(&self) -> String {
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let expires = now() + 30 * 24 * 3600;
        let mut sessions = self.sessions.write().await;
        sessions.retain(|_, exp| *exp > now());
        sessions.insert(token.clone(), expires);
        drop(sessions);

        let path = self.stats_path.clone();
        let stored_token = token.clone();
        let _ = tokio::task::spawn_blocking(move || -> rusqlite::Result<()> {
            let conn = rusqlite::Connection::open(path)?;
            conn.execute(
                "DELETE FROM web_sessions WHERE expires_at <= ?1",
                rusqlite::params![now()],
            )?;
            conn.execute(
                "INSERT OR REPLACE INTO web_sessions (token, expires_at) VALUES (?1, ?2)",
                rusqlite::params![stored_token, expires],
            )?;
            Ok(())
        })
        .await;
        token
    }

    pub async fn is_session_valid(&self, token: &str) -> bool {
        let token = token.to_owned();
        let cleanup_token = token.clone();
        let path = self.stats_path.clone();
        let valid = tokio::task::spawn_blocking(move || {
            let conn = rusqlite::Connection::open(path).ok()?;
            conn.query_row(
                "SELECT expires_at FROM web_sessions WHERE token = ?1",
                rusqlite::params![token],
                |row| row.get::<_, i64>(0),
            )
            .ok()
        })
        .await
        .ok()
        .flatten()
        .is_some_and(|expires| expires > now());

        if !valid {
            self.sessions.write().await.remove(&cleanup_token);
        }
        valid
    }

    pub async fn drop_session(&self, token: &str) {
        self.sessions.write().await.remove(token);
        let path = self.stats_path.clone();
        let token = token.to_owned();
        let _ = tokio::task::spawn_blocking(move || -> rusqlite::Result<()> {
            let conn = rusqlite::Connection::open(path)?;
            conn.execute(
                "DELETE FROM web_sessions WHERE token = ?1",
                rusqlite::params![token],
            )?;
            Ok(())
        })
        .await;
    }

    pub async fn revoke_other_sessions(&self, current: Option<&str>) {
        let current = current.map(str::to_owned);
        {
            let mut sessions = self.sessions.write().await;
            if let Some(current) = &current {
                sessions.retain(|token, _| token == current);
            } else {
                sessions.clear();
            }
        }
        let path = self.stats_path.clone();
        let _ = tokio::task::spawn_blocking(move || -> rusqlite::Result<()> {
            let conn = rusqlite::Connection::open(path)?;
            if let Some(current) = current {
                conn.execute(
                    "DELETE FROM web_sessions WHERE token != ?1",
                    rusqlite::params![current],
                )?;
            } else {
                conn.execute("DELETE FROM web_sessions", [])?;
            }
            Ok(())
        })
        .await;
    }

    pub async fn snapshot(&self, hash: &str) -> Option<Torrent> {
        self.torrents.read().await.get(hash).cloned()
    }
}

fn init_stats_db(path: &std::path::Path) {
    let Ok(conn) = rusqlite::Connection::open(path) else {
        return;
    };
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
    // Migrate databases created before the status counters were added.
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{FileStatus, Torrent, TorrentState};
    use crate::test_support::{MockAd, TempDir};

    fn test_config() -> Config {
        let mut c = Config::default();
        c.alldebrid_token = "test-token".to_string();
        c
    }

    async fn make_state(dir: &TempDir, cfg: Config, base: &str) -> AppState {
        let http = reqwest::Client::builder()
            .user_agent("state-test")
            .build()
            .unwrap();
        AppState::new(
            dir.path.clone(),
            dir.child("config.json"),
            dir.child("torrents.json"),
            cfg,
            http,
            base.to_string(),
        )
        .await
    }

    #[tokio::test]
    async fn new_loads_persisted_torrents_and_normalizes_running_states() {
        let dir = TempDir::new();
        let mut t1 = Torrent::default();
        t1.uid = String::new();
        t1.hash = "a".repeat(40);
        t1.name = "downloading".into();
        t1.state = TorrentState::Downloading;
        t1.dlspeed = 1234;
        t1.files = vec![crate::model::TorrentFile {
            name: "f.mkv".into(),
            rel_path: "f.mkv".into(),
            status: FileStatus::Downloading,
            ..Default::default()
        }];
        t1.paused = false;

        let mut t2 = Torrent::default();
        t2.uid = "uid-2".into();
        t2.hash = "b".repeat(40);
        t2.state = TorrentState::Downloading;
        t2.paused = true;

        let mut t3 = Torrent::default();
        t3.uid = "uid-3".into();
        t3.hash = "c".repeat(40);
        t3.state = TorrentState::Completed;

        let mut t4 = Torrent::default();
        t4.uid = "uid-4".into();
        t4.hash = String::new();
        t4.state = TorrentState::Queued;

        let raw = serde_json::json!({"torrents": [t1, t2, t3, t4]});
        std::fs::write(
            dir.child("torrents.json"),
            serde_json::to_vec(&raw).unwrap(),
        )
        .unwrap();

        let state = make_state(&dir, test_config(), "http://127.0.0.1:1").await;
        let map = state.torrents.read().await;
        assert_eq!(map.len(), 3);

        let a = map.get(&"a".repeat(40)).unwrap();
        assert_eq!(a.state, TorrentState::Queued);
        assert_eq!(a.dlspeed, 0);
        assert!(!a.uid.is_empty());
        assert_eq!(a.files[0].status, FileStatus::Pending);

        let b = map.get(&"b".repeat(40)).unwrap();
        assert_eq!(b.state, TorrentState::Paused);
        assert_eq!(b.uid, "uid-2");

        let c = map.get(&"c".repeat(40)).unwrap();
        assert_eq!(c.state, TorrentState::Completed);
    }

    #[tokio::test]
    async fn new_ignores_invalid_state_file() {
        let dir = TempDir::new();
        std::fs::write(dir.child("torrents.json"), b"not json").unwrap();
        let state = make_state(&dir, test_config(), "http://127.0.0.1:1").await;
        assert!(state.torrents.read().await.is_empty());
    }

    #[tokio::test]
    async fn save_and_reload_roundtrip() {
        let dir = TempDir::new();
        let state = make_state(&dir, test_config(), "http://127.0.0.1:1").await;
        let mut t = Torrent::default();
        t.uid = "uid-save".into();
        t.hash = "d".repeat(40);
        t.name = "saved".into();
        t.state = TorrentState::Downloading;
        t.size = 100;
        t.downloaded = 50;
        state.torrents.write().await.insert(t.hash.clone(), t);
        state.save().await;

        assert!(dir.child("torrents.json").exists());
        assert!(!dir.child("torrents.json.tmp").exists());

        let raw = std::fs::read_to_string(dir.child("torrents.json")).unwrap();
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["torrents"].as_array().unwrap().len(), 1);

        let reloaded = make_state(&dir, test_config(), "http://127.0.0.1:1").await;
        let map = reloaded.torrents.read().await;
        let t = map.get(&"d".repeat(40)).unwrap();
        assert_eq!(t.name, "saved");
        assert_eq!(t.state, TorrentState::Queued);
        assert_eq!(t.downloaded, 50);
    }

    #[tokio::test]
    async fn snapshot_returns_clone_or_none() {
        let dir = TempDir::new();
        let state = make_state(&dir, test_config(), "http://127.0.0.1:1").await;
        assert!(state.snapshot("missing").await.is_none());
        let mut t = Torrent::default();
        t.uid = "u".into();
        t.hash = "e".repeat(40);
        t.name = "snap".into();
        state.torrents.write().await.insert(t.hash.clone(), t);
        let snap = state.snapshot(&"e".repeat(40)).await.unwrap();
        assert_eq!(snap.name, "snap");
    }

    #[tokio::test]
    async fn logs_are_capped_and_ad_errors_are_deduplicated() {
        let dir = TempDir::new();
        let state = make_state(&dir, test_config(), "http://127.0.0.1:1").await;
        for i in 0..510 {
            state.log("INFO", format!("message {i}"));
        }
        {
            let logs = state.logs.lock().unwrap();
            assert_eq!(logs.len(), 500);
            assert_eq!(logs.front().unwrap().message, "message 10");
            assert_eq!(logs.back().unwrap().message, "message 509");
        }

        state.log_once_ad_error("même erreur");
        state.log_once_ad_error("même erreur");
        state.log_once_ad_error("autre erreur");
        let errs: Vec<String> = state
            .logs
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.level == "WARN")
            .map(|l| l.message.clone())
            .collect();
        assert_eq!(errs.len(), 2);
        assert!(errs[0].contains("même erreur"));
        assert!(errs[1].contains("autre erreur"));

        state.clear_ad_error();
        state.log_once_ad_error("même erreur");
        let warns = state
            .logs
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.level == "WARN")
            .count();
        assert_eq!(warns, 3);
    }

    #[tokio::test]
    async fn logs_survive_restart_from_sqlite() {
        let dir = TempDir::new();
        let state = make_state(&dir, test_config(), "http://127.0.0.1:1").await;
        state.log("INFO", "entrée conservée");
        state.log("ERROR", "erreur conservée");

        let reloaded = make_state(&dir, test_config(), "http://127.0.0.1:1").await;
        let logs: Vec<LogEntry> = reloaded.logs.lock().unwrap().iter().cloned().collect();
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].message, "entrée conservée");
        assert_eq!(logs[0].level, "INFO");
        assert_eq!(logs[1].message, "erreur conservée");
        assert_eq!(logs[1].level, "ERROR");
        assert!(dir.child("data.sqlite").exists());
    }

    #[tokio::test]
    async fn sessions_create_validate_and_expire() {
        let dir = TempDir::new();
        let state = make_state(&dir, test_config(), "http://127.0.0.1:1").await;
        assert!(!state.is_session_valid("nope").await);

        let token = state.create_session().await;
        assert!(state.is_session_valid(&token).await);
        state.drop_session(&token).await;
        assert!(!state.is_session_valid(&token).await);

        // Session expirée : refusée puis nettoyée.
        state
            .sessions
            .write()
            .await
            .insert("old".into(), now() - 10);
        assert!(!state.is_session_valid("old").await);
        assert!(!state.sessions.read().await.contains_key("old"));
        assert!(state.sessions.read().await.is_empty());
    }

    #[tokio::test]
    async fn save_config_persists_current_configuration() {
        let dir = TempDir::new();
        let state = make_state(&dir, test_config(), "http://127.0.0.1:1").await;
        state.config.write().await.listen_port = 4321;
        state.save_config().await;
        let loaded = Config::load(&dir.child("config.json"));
        assert_eq!(loaded.listen_port, 4321);
        assert_eq!(loaded.alldebrid_token, "test-token");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn alldebrid_helper_uses_injected_base_url() {
        let mock = MockAd::start().await;
        let dir = TempDir::new();
        let mut cfg = test_config();
        cfg.default_save_path = dir.child("dl").to_string_lossy().to_string();
        let state = make_state(&dir, cfg, &mock.base).await;
        let user = state.alldebrid("test-token").user().await.unwrap();
        assert_eq!(user.username, "mockuser");
        assert!(user.is_premium);
        assert_eq!(mock.with_inner(|s| s.user_calls), 1);
    }
}

#[cfg(test)]
mod security_tests {
    use super::*;
    use crate::config::Config;
    use crate::test_support::TempDir;

    async fn make_state(dir: &TempDir) -> AppState {
        let mut cfg = Config::default();
        cfg.default_save_path = dir.child("dl").to_string_lossy().to_string();
        AppState::new(
            dir.path.clone(),
            dir.child("config.json"),
            dir.child("torrents.json"),
            cfg,
            reqwest::Client::new(),
            "http://127.0.0.1:1".into(),
        )
        .await
    }

    #[tokio::test]
    async fn login_attempts_lock_progressively_and_reset() {
        let dir = TempDir::new();
        let state = make_state(&dir).await;
        let key = "1.2.3.4|admin";
        assert!(state.login_retry_after(key).is_none());

        for _ in 0..4 {
            state.record_login_failure(key);
            assert!(state.login_retry_after(key).is_none());
        }
        state.record_login_failure(key);
        let first = state.login_retry_after(key).unwrap();
        assert!(first > 0 && first <= 60);
        state.record_login_failure(key);
        let second = state.login_retry_after(key).unwrap();
        assert!(
            second >= 120,
            "verrouillage progressif attendu, got {second}"
        );

        // Une autre clé (IP) n'est pas affectée.
        state.record_login_failure("5.6.7.8|admin");
        assert!(state.login_retry_after("5.6.7.8|admin").is_none());

        // Succès : réinitialisation.
        state.record_login_success(key);
        assert!(state.login_retry_after(key).is_none());

        // Verrouillage expiré : nettoyé automatiquement.
        for _ in 0..5 {
            state.record_login_failure(key);
        }
        assert!(state.login_retry_after(key).is_some());
        {
            let mut attempts = state.login_attempts.lock().unwrap();
            let entry = attempts.get_mut(key).unwrap();
            entry.locked_until = now() - 1;
        }
        assert!(state.login_retry_after(key).is_none());
        assert!(!state.login_attempts.lock().unwrap().contains_key(key));

        // Fenêtre expirée : les échecs repartent de zéro.
        let key2 = "9.9.9.9|admin";
        for _ in 0..4 {
            state.record_login_failure(key2);
        }
        {
            let mut attempts = state.login_attempts.lock().unwrap();
            attempts.get_mut(key2).unwrap().first_failure_at = now() - LOGIN_WINDOW_SECS - 10;
        }
        state.record_login_failure(key2);
        assert!(state.login_retry_after(key2).is_none());
        assert_eq!(state.login_attempts.lock().unwrap()[key2].failures, 1);
    }

    #[tokio::test]
    async fn successful_login_logs_are_deduplicated_per_client_key() {
        let dir = TempDir::new();
        let state = make_state(&dir).await;

        assert!(state.should_log_login_success("127.0.0.1|admin"));
        assert!(!state.should_log_login_success("127.0.0.1|admin"));
        assert!(state.should_log_login_success("127.0.0.2|admin"));
    }

    #[tokio::test]
    async fn logs_are_sanitized_truncated_and_state_file_is_private() {
        let dir = TempDir::new();
        let state = make_state(&dir).await;
        let nasty = format!("ligne1\nligne2\r\x1b[31m{}", "a".repeat(3000));
        state.log("WARN", nasty);
        let msg = state.logs.lock().unwrap().back().unwrap().message.clone();
        assert!(!msg.contains('\n'));
        assert!(!msg.contains('\r'));
        assert!(!msg.contains('\x1b'));
        assert!(msg.starts_with("ligne1 ligne2 "));
        assert!(msg.ends_with('…'));
        assert!(msg.chars().count() <= 2001);

        state.save().await;
        let state_path = dir.child("torrents.json");
        assert!(state_path.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&state_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
}
