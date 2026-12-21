use crate::alldebrid::{AdPin, AdUserInfo, AllDebrid};
use crate::config::Config;
use crate::model::{FileStatus, Torrent, TorrentState, now};
use crate::sessions::Sessions;
use crate::stats::{SampleCounts, StatsHistory};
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

#[derive(Clone)]
pub struct DownloadControl {
    pub id: Uuid,
    pub cancel: CancellationToken,
}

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
    state_path: PathBuf,
    /// Base SQLite unique (`data.sqlite`), accédée exclusivement via `storage`.
    db_path: PathBuf,
    pub config: RwLock<Config>,
    pub torrents: RwLock<HashMap<String, Torrent>>,
    pub logs: Mutex<VecDeque<LogEntry>>,
    /// Sessions web et limitation des tentatives de connexion.
    pub sessions: Sessions,
    /// Échantillons statistiques et historique des téléchargements terminés.
    pub stats: StatsHistory,
    pub controls: Mutex<HashMap<String, DownloadControl>>,
    pub alldebrid_user: RwLock<Option<AdUserInfo>>,
    pub alldebrid_user_error: RwLock<Option<String>>,
    pub pin_pending: RwLock<Option<AdPin>>,
    pub notify: Notify,
    pub rid: AtomicU64,
    #[allow(dead_code)]
    started_at: i64,
    pub http: Client,
    api_base: String,
    /// Autorise le téléchargement d'URL .torrent vers des adresses privées
    /// (uniquement activé dans les tests ; toujours false en production).
    pub allow_private_url_fetch: AtomicBool,
    pub last_ad_error: Mutex<Option<String>>,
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
        let db_path = data_dir.join("data.sqlite");
        crate::storage::init(&db_path);
        let persisted_logs = crate::storage::load_logs(&db_path);
        let sessions = Sessions::new(db_path.clone());
        let stats = StatsHistory::new(db_path.clone());
        let mut torrents: HashMap<String, Torrent> = HashMap::new();
        let persisted = crate::storage::load_torrents(&db_path, &state_path);
        stats.backfill_history(&persisted);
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
            db_path,
            config: RwLock::new(config),
            torrents: RwLock::new(torrents),
            logs: Mutex::new(VecDeque::from(persisted_logs)),
            sessions,
            stats,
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
            save_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn alldebrid(&self, token: impl Into<String>) -> AllDebrid {
        AllDebrid::with_base(self.http.clone(), token, self.api_base.clone())
    }

    /// Persiste un échantillon statistique à partir de l'état courant des torrents.
    pub async fn record_stats_sample(&self) {
        let counts = SampleCounts::from_torrents(self.torrents.read().await.values());
        self.stats.record_sample(counts).await;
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
        crate::storage::append_log(&self.db_path, &entry);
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
        crate::storage::save_torrents(&self.db_path, &self.state_path, &torrents);
    }

    pub async fn save_config(&self) {
        let cfg = self.config.read().await.clone();
        if let Err(e) = crate::storage::save_config(&self.db_path, &self.config_path, &cfg) {
            self.log(
                "ERROR",
                format!("Sauvegarde de la configuration impossible: {e}"),
            );
        }
    }

    pub fn notify_worker(&self) {
        self.notify.notify_one();
    }

    pub async fn snapshot(&self, hash: &str) -> Option<Torrent> {
        self.torrents.read().await.get(hash).cloned()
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
