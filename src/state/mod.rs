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
mod tests;
