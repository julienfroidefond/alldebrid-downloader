use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TorrentState {
    Queued,
    #[default]
    Fetching,
    Downloading,
    Paused,
    Completed,
    Error,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    #[default]
    Unknown,
    DebridDownloading,
    Available,
    Unavailable,
    Error,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    #[default]
    Pending,
    Downloading,
    Done,
    Error,
    Skipped,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct TorrentFile {
    /// Nom affiché (chemin relatif d'origine dans le torrent)
    pub name: String,
    /// Chemin relatif assaini utilisé sur le disque
    pub rel_path: String,
    pub size: u64,
    /// Lien de fichier AllDebrid (`l`) à déverrouiller via /link/unlock
    pub link: String,
    /// `direct` garde le lien tel quel ; `alldebrid` le déverrouille d'abord.
    #[serde(default = "default_link_via")]
    pub link_via: String,
    pub selected: bool,
    pub downloaded: u64,
    pub status: FileStatus,
    pub error: Option<String>,
}

fn default_link_via() -> String {
    "alldebrid".to_string()
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Torrent {
    /// Identifiant interne unique (permet d'ignorer les mises à jour d'une ancienne tâche)
    pub uid: String,
    pub hash: String,
    pub name: String,
    pub magnet: Option<String>,
    pub alldebrid_id: Option<u64>,
    pub ad_status: String,
    pub ad_status_code: i32,
    pub ad_downloaded: u64,
    pub ad_speed: u64,
    pub seeders: Option<u32>,
    pub ad_ready: bool,
    pub files: Vec<TorrentFile>,
    pub files_fetched: bool,
    pub save_path: String,
    /// Racine réelle où sont écrits les fichiers (save_path ou save_path/<dossier>)
    pub base_dir: String,
    /// Chemin du contenu du torrent (dossier ou fichier)
    pub content_path: String,
    pub category: String,
    pub tags: String,
    /// Extrait les archives téléchargées avant de marquer le job terminé.
    pub extract: bool,
    /// Extensions autorisées lors de l'extraction, sans point.
    pub extract_extensions: Vec<String>,
    pub state: TorrentState,
    pub availability: Availability,
    pub paused: bool,
    pub error: Option<String>,
    /// Taille des fichiers sélectionnés
    pub size: u64,
    /// Taille totale de tous les fichiers du torrent
    pub total_size: u64,
    pub downloaded: u64,
    pub dlspeed: u64,
    pub added_on: i64,
    pub completion_on: Option<i64>,
    /// Moment où AllDebrid a fini de préparer le torrent (fichiers prêts)
    pub ready_on: Option<i64>,
    pub tracker: String,
    pub last_activity: i64,
    pub retry_count: u32,
    pub next_retry_at: Option<i64>,
    #[serde(skip)]
    pub missing_ticks: u32,
}

impl Torrent {
    pub fn progress(&self) -> f64 {
        if self.state == TorrentState::Completed {
            return 1.0;
        }
        if self.size > 0 {
            (self.downloaded as f64 / self.size as f64).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    pub fn eta_seconds(&self) -> Option<u64> {
        if self.state == TorrentState::Completed {
            return Some(0);
        }
        let size = if self.size > 0 {
            self.size
        } else {
            self.total_size
        };
        if self.dlspeed > 0 && size > self.downloaded {
            Some((size - self.downloaded) / self.dlspeed)
        } else {
            None
        }
    }

    pub fn qbit_state(&self) -> &'static str {
        match self.state {
            TorrentState::Queued => "queuedDL",
            TorrentState::Fetching => {
                if self.ad_ready {
                    "queuedDL"
                } else if self.ad_status_code == 1 && self.seeders == Some(0) {
                    // AllDebrid still reports the magnet as downloading, but
                    // there are no seeders available at the moment.
                    "stalledDL"
                } else {
                    "downloading"
                }
            }
            TorrentState::Downloading => "downloading",
            TorrentState::Paused => "pausedDL",
            // Completed files are not seeded by this client. Report them as
            // paused after upload completion so Sonarr/Radarr recognize the
            // torrent as finished and can remove it and its data after import.
            TorrentState::Completed => "pausedUP",
            TorrentState::Error => "error",
        }
    }

    pub fn recompute_downloaded(&mut self) {
        self.downloaded = self
            .files
            .iter()
            .filter(|f| f.selected)
            .map(|f| {
                if f.size > 0 {
                    f.downloaded.min(f.size)
                } else {
                    f.downloaded
                }
            })
            .sum();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_uses_selected_size_and_completed_state() {
        let mut t = Torrent::default();
        assert_eq!(t.progress(), 0.0);

        t.size = 1000;
        t.downloaded = 250;
        assert!((t.progress() - 0.25).abs() < 1e-9);

        // Une valeur supérieure à la taille est bornée à 1.
        t.downloaded = 5000;
        assert_eq!(t.progress(), 1.0);

        t.state = TorrentState::Completed;
        t.size = 0;
        assert_eq!(t.progress(), 1.0);
    }

    #[test]
    fn eta_seconds_depends_on_speed_and_remaining_bytes() {
        let mut t = Torrent::default();
        t.size = 1000;
        t.downloaded = 400;
        assert_eq!(t.eta_seconds(), None);

        t.dlspeed = 100;
        assert_eq!(t.eta_seconds(), Some(6));

        // Repli sur total_size lorsque size n'est pas encore connu.
        t.size = 0;
        t.total_size = 2000;
        t.downloaded = 500;
        t.dlspeed = 100;
        assert_eq!(t.eta_seconds(), Some(15));

        t.downloaded = 2000;
        assert_eq!(t.eta_seconds(), None);

        t.state = TorrentState::Completed;
        assert_eq!(t.eta_seconds(), Some(0));
    }

    #[test]
    fn qbit_state_maps_all_internal_states() {
        let mut t = Torrent::default();

        t.state = TorrentState::Queued;
        assert_eq!(t.qbit_state(), "queuedDL");

        t.state = TorrentState::Fetching;
        t.ad_ready = false;
        assert_eq!(t.qbit_state(), "downloading");
        t.ad_status_code = 1;
        t.seeders = Some(0);
        assert_eq!(t.qbit_state(), "stalledDL");
        t.seeders = Some(2);
        assert_eq!(t.qbit_state(), "downloading");
        t.seeders = Some(0);
        t.ad_status_code = 2;
        assert_eq!(t.qbit_state(), "downloading");
        t.ad_status_code = 1;
        t.seeders = None;
        assert_eq!(t.qbit_state(), "downloading");
        t.ad_ready = true;
        assert_eq!(t.qbit_state(), "queuedDL");

        t.state = TorrentState::Downloading;
        assert_eq!(t.qbit_state(), "downloading");

        t.state = TorrentState::Paused;
        assert_eq!(t.qbit_state(), "pausedDL");

        t.state = TorrentState::Completed;
        assert_eq!(t.qbit_state(), "pausedUP");

        t.state = TorrentState::Error;
        assert_eq!(t.qbit_state(), "error");
    }

    #[test]
    fn recompute_downloaded_ignores_unselected_and_clamps() {
        let mut t = Torrent::default();
        t.files = vec![
            TorrentFile {
                size: 100,
                downloaded: 40,
                selected: true,
                ..Default::default()
            },
            TorrentFile {
                size: 100,
                downloaded: 999,
                selected: true,
                ..Default::default()
            },
            TorrentFile {
                size: 500,
                downloaded: 500,
                selected: false,
                ..Default::default()
            },
            // Taille inconnue : on compte les octets téléchargés tels quels.
            TorrentFile {
                size: 0,
                downloaded: 25,
                selected: true,
                ..Default::default()
            },
        ];
        t.recompute_downloaded();
        assert_eq!(t.downloaded, 40 + 100 + 25);
    }

    #[test]
    fn timestamps_are_current_unix_seconds() {
        let ts = now();
        assert!(ts > 1_500_000_000);
    }
}
