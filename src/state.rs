use crate::ad_account::AdAccount;
use crate::alldebrid::AllDebrid;
use crate::config::Config;
use crate::config_store::ConfigStore;
use crate::downloads::Downloads;
use crate::model::now;
use crate::sessions::Sessions;
use crate::stats::{SampleCounts, StatsHistory};
use crate::torrent_store::TorrentStore;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::PathBuf;
#[cfg(test)]
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use time::{OffsetDateTime, UtcOffset};
use tokio::sync::Notify;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct LogEntry {
    pub ts: i64,
    pub level: String,
    pub message: String,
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

/// Message du thread d'écriture du journal.
enum LogMsg {
    Entry(LogEntry),
    /// Accusé de réception une fois toutes les entrées précédentes écrites.
    Flush(std::sync::mpsc::Sender<()>),
}

/// Écrit le journal dans SQLite depuis un thread dédié : `AppState::log` ne
/// bloque jamais un worker async et n'ouvre pas la base à chaque entrée.
fn spawn_log_writer(db_path: PathBuf) -> std::sync::mpsc::Sender<LogMsg> {
    let (tx, rx) = std::sync::mpsc::channel::<LogMsg>();
    let spawned = std::thread::Builder::new()
        .name("log-writer".into())
        .spawn(move || {
            let mut writer: Option<crate::storage::LogWriter> = None;
            for msg in rx {
                match msg {
                    LogMsg::Entry(entry) => {
                        if writer.is_none() {
                            writer = crate::storage::LogWriter::open(&db_path);
                        }
                        if let Some(w) = writer.as_mut() {
                            w.append(&entry);
                        }
                    }
                    LogMsg::Flush(ack) => {
                        let _ = ack.send(());
                    }
                }
            }
        });
    if let Err(e) = spawned {
        eprintln!("Thread d'écriture du journal impossible : {e}");
    }
    tx
}

pub struct AppState {
    pub data_dir: PathBuf,
    /// Base SQLite unique (`data.sqlite`), accédée exclusivement via `storage`.
    #[allow(dead_code)]
    db_path: PathBuf,
    /// Canal vers le thread d'écriture du journal (voir `spawn_log_writer`).
    log_tx: std::sync::mpsc::Sender<LogMsg>,
    /// Configuration : lecture et modification exclusivement via le store.
    pub config: ConfigStore,
    /// Registre des torrents (seul point de mutation et de persistance).
    pub torrents: TorrentStore,
    pub logs: Mutex<VecDeque<LogEntry>>,
    /// Sessions web et limitation des tentatives de connexion.
    pub sessions: Sessions,
    /// Échantillons statistiques et historique des téléchargements terminés.
    pub stats: StatsHistory,
    /// Registre des téléchargements en cours (créneaux de téléchargement).
    pub downloads: Downloads,
    /// Compte AllDebrid : utilisateur, PIN en attente, déduplication des erreurs.
    pub ad_account: AdAccount,
    /// Réveil de `manager_loop` ; partagé avec le registre des torrents.
    pub notify: Arc<Notify>,
    #[allow(dead_code)]
    started_at: i64,
    pub http: Client,
    api_base: String,
    /// Autorise les téléchargements vers des adresses privées : n'existe que
    /// dans les tests (faux serveurs locaux), voir `private_url_fetch_allowed`.
    #[cfg(test)]
    pub allow_private_url_fetch: AtomicBool,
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
        let notify = Arc::new(Notify::new());
        let torrents = TorrentStore::open(db_path.clone(), state_path, notify.clone());
        torrents.read(|ts| stats.backfill_history(ts)).await;
        let config = ConfigStore::new(config, db_path.clone(), config_path);
        Self {
            data_dir,
            log_tx: spawn_log_writer(db_path.clone()),
            db_path,
            config,
            torrents,
            logs: Mutex::new(VecDeque::from(persisted_logs)),
            sessions,
            stats,
            downloads: Downloads::new(notify.clone()),
            ad_account: AdAccount::default(),
            notify,
            started_at: now(),
            http,
            api_base,
            #[cfg(test)]
            allow_private_url_fetch: AtomicBool::new(false),
        }
    }

    pub fn alldebrid(&self, token: impl Into<String>) -> AllDebrid {
        AllDebrid::with_base(self.http.clone(), token, self.api_base.clone())
    }

    /// Persiste un échantillon statistique à partir de l'état courant des torrents.
    pub async fn record_stats_sample(&self) {
        let counts = self
            .torrents
            .read(|ts| SampleCounts::from_torrents(ts))
            .await;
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
        let _ = self.log_tx.send(LogMsg::Entry(entry.clone()));
        if let Ok(mut logs) = self.logs.lock() {
            logs.push_back(entry);
            while logs.len() > 500 {
                logs.pop_front();
            }
        }
    }

    /// Attend (au plus `timeout`) que les entrées de journal en attente soient
    /// écrites en base. Appelé à l'arrêt du serveur.
    pub fn flush_logs(&self, timeout: std::time::Duration) -> bool {
        let (ack_tx, ack_rx) = std::sync::mpsc::channel();
        self.log_tx.send(LogMsg::Flush(ack_tx)).is_ok() && ack_rx.recv_timeout(timeout).is_ok()
    }

    /// Journalise une erreur AllDebrid sauf si c'est la même que la précédente.
    pub fn log_once_ad_error(&self, err: &str) {
        if self.ad_account.should_log_error(err) {
            self.log("WARN", format!("AllDebrid: {err}"));
        }
    }

    /// Les cibles réseau privées (loopback, LAN) sont toujours refusées en
    /// production ; seuls les tests peuvent les autoriser.
    pub fn private_url_fetch_allowed(&self) -> bool {
        #[cfg(test)]
        {
            self.allow_private_url_fetch
                .load(std::sync::atomic::Ordering::Relaxed)
        }
        #[cfg(not(test))]
        {
            false
        }
    }

    /// Réveille `manager_loop` pour un événement qui n'est pas une mutation
    /// de torrent (réglages modifiés, fin d'une tâche de téléchargement…) :
    /// les mutations immédiates du registre réveillent déjà la boucle.
    pub fn notify_worker(&self) {
        self.notify.notify_one();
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
        assert_eq!(state.torrents.list().await.len(), 3);

        let a = state.torrents.get(&"a".repeat(40)).await.unwrap();
        assert_eq!(a.state, TorrentState::Queued);
        assert_eq!(a.dlspeed, 0);
        assert!(!a.uid.is_empty());
        assert_eq!(a.files[0].status, FileStatus::Pending);

        let b = state.torrents.get(&"b".repeat(40)).await.unwrap();
        assert_eq!(b.state, TorrentState::Paused);
        assert_eq!(b.uid, "uid-2");

        let c = state.torrents.get(&"c".repeat(40)).await.unwrap();
        assert_eq!(c.state, TorrentState::Completed);
    }

    #[tokio::test]
    async fn new_ignores_invalid_state_file() {
        let dir = TempDir::new();
        std::fs::write(dir.child("torrents.json"), b"not json").unwrap();
        let state = make_state(&dir, test_config(), "http://127.0.0.1:1").await;
        assert!(state.torrents.list().await.is_empty());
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
        state.torrents.insert(t).await;

        assert!(dir.child("torrents.json").exists());
        assert!(!dir.child("torrents.json.tmp").exists());

        let raw = std::fs::read_to_string(dir.child("torrents.json")).unwrap();
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["torrents"].as_array().unwrap().len(), 1);

        let reloaded = make_state(&dir, test_config(), "http://127.0.0.1:1").await;
        let t = reloaded.torrents.get(&"d".repeat(40)).await.unwrap();
        assert_eq!(t.name, "saved");
        assert_eq!(t.state, TorrentState::Queued);
        assert_eq!(t.downloaded, 50);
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

        state.ad_account.clear_error();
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
        // L'écriture est asynchrone (thread dédié) : attendre qu'elle soit faite.
        assert!(state.flush_logs(std::time::Duration::from_secs(5)));

        let reloaded = make_state(&dir, test_config(), "http://127.0.0.1:1").await;
        let logs: Vec<LogEntry> = reloaded.logs.lock().unwrap().iter().cloned().collect();
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].message, "entrée conservée");
        assert_eq!(logs[0].level, "INFO");
        assert_eq!(logs[1].message, "erreur conservée");
        assert_eq!(logs[1].level, "ERROR");
        assert!(dir.child("data.sqlite").exists());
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

        state
            .torrents
            .insert(crate::model::Torrent {
                hash: "f".repeat(40),
                ..Default::default()
            })
            .await;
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
