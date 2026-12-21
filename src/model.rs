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

/// Étape d'un torrent dans le pipeline AllDebrid (cloud) → disque (local),
/// telle que présentée à l'interface web.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Préparation côté AllDebrid.
    Cloud,
    /// Téléchargement (ou extraction) local.
    Local,
    /// En file d'attente.
    Waiting,
    Paused,
    Done,
    /// Erreur ou torrent indisponible : action requise.
    Problem,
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
    /// Étape du torrent, dérivée uniquement de son état interne.
    pub fn phase(&self) -> Phase {
        match self.state {
            TorrentState::Completed => Phase::Done,
            TorrentState::Error => Phase::Problem,
            TorrentState::Paused => Phase::Paused,
            TorrentState::Downloading => Phase::Local,
            TorrentState::Fetching => Phase::Cloud,
            TorrentState::Queued => Phase::Waiting,
        }
    }

    /// Taille des fichiers sélectionnés, ou taille totale tant qu'elle n'est pas connue.
    pub fn effective_size(&self) -> u64 {
        if self.size > 0 {
            self.size
        } else {
            self.total_size
        }
    }

    /// Octets téléchargés rapportés aux clients : la taille effective une fois terminé.
    pub fn effective_downloaded(&self) -> u64 {
        let size = self.effective_size();
        if self.state == TorrentState::Completed && size > 0 {
            size
        } else {
            self.downloaded
        }
    }

    /// Chemin du contenu, avec repli sur le dossier de destination.
    pub fn effective_content_path(&self) -> &str {
        if self.content_path.is_empty() {
            &self.save_path
        } else {
            &self.content_path
        }
    }

    /// Progression côté AllDebrid (0–1).
    pub fn cloud_progress(&self) -> f64 {
        if self.ad_ready
            || matches!(
                self.state,
                TorrentState::Downloading | TorrentState::Completed
            )
        {
            return 1.0;
        }
        if self.total_size > 0 {
            (self.ad_downloaded as f64 / self.total_size as f64).min(1.0)
        } else {
            0.0
        }
    }

    /// L'extraction des archives est une étape de traitement, sans progression en octets.
    pub fn is_extracting(&self) -> bool {
        let status = self.ad_status.to_lowercase();
        status.contains("extraction") || status.contains("décompression")
    }

    /// Libellé détaillé de l'étape courante, affiché dans l'interface web.
    pub fn stage_label(&self) -> String {
        match self.state {
            TorrentState::Completed => "Terminé".to_string(),
            TorrentState::Paused => "En pause".to_string(),
            TorrentState::Error => {
                if self.availability == Availability::Unavailable {
                    "Indisponible".to_string()
                } else {
                    "Erreur".to_string()
                }
            }
            TorrentState::Queued => {
                if self.ad_ready && self.files_fetched {
                    "En attente d'un créneau de téléchargement".to_string()
                } else {
                    "En attente".to_string()
                }
            }
            TorrentState::Fetching => {
                if self.ad_ready && !self.files_fetched {
                    "Récupération des fichiers AllDebrid…".to_string()
                } else if self.ad_status.starts_with("Envoi") {
                    "Envoi à AllDebrid…".to_string()
                } else if self.alldebrid_id.is_none() {
                    "En attente d'AllDebrid…".to_string()
                } else {
                    let status = self.ad_status.trim();
                    let mut s = format!(
                        "AllDebrid : {}",
                        if status.is_empty() { "en file" } else { status }
                    );
                    if let Some(seed) = self.seeders {
                        s.push_str(&format!(" · {seed} pair(s)"));
                    }
                    if self.total_size > 0 && self.ad_downloaded > 0 {
                        let pct = (self.ad_downloaded as f64 / self.total_size as f64 * 100.0)
                            .clamp(0.0, 100.0);
                        s.push_str(&format!(" · {pct:.0}%"));
                    }
                    s
                }
            }
            TorrentState::Downloading => {
                if self.files.iter().filter(|f| f.selected).count() > 1 {
                    "Téléchargement des fichiers…".to_string()
                } else {
                    "Téléchargement en cours".to_string()
                }
            }
        }
    }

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
        let size = self.effective_size();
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
    fn phase_maps_every_state() {
        let cases = [
            (TorrentState::Completed, Phase::Done),
            (TorrentState::Error, Phase::Problem),
            (TorrentState::Paused, Phase::Paused),
            (TorrentState::Downloading, Phase::Local),
            (TorrentState::Fetching, Phase::Cloud),
            (TorrentState::Queued, Phase::Waiting),
        ];
        for (state, phase) in cases {
            let t = Torrent {
                state,
                ..Default::default()
            };
            assert_eq!(t.phase(), phase, "{state:?}");
        }
        // La phase ne dépend que de l'état : un torrent indisponible reste un problème,
        // un torrent prêt chez AllDebrid mais en file reste en attente.
        let t = Torrent {
            state: TorrentState::Error,
            availability: Availability::Unavailable,
            ..Default::default()
        };
        assert_eq!(t.phase(), Phase::Problem);
        let t = Torrent {
            state: TorrentState::Queued,
            ad_ready: true,
            files_fetched: true,
            ..Default::default()
        };
        assert_eq!(t.phase(), Phase::Waiting);
    }

    #[test]
    fn phase_serializes_in_snake_case() {
        assert_eq!(serde_json::to_value(Phase::Cloud).unwrap(), "cloud");
        assert_eq!(serde_json::to_value(Phase::Problem).unwrap(), "problem");
    }

    #[test]
    fn effective_size_downloaded_and_content_path() {
        let mut t = Torrent {
            total_size: 2000,
            downloaded: 300,
            save_path: "/dl".into(),
            ..Default::default()
        };
        assert_eq!(t.effective_size(), 2000);
        assert_eq!(t.effective_downloaded(), 300);
        assert_eq!(t.effective_content_path(), "/dl");

        t.size = 1000;
        t.content_path = "/dl/movie".into();
        assert_eq!(t.effective_size(), 1000);
        assert_eq!(t.effective_content_path(), "/dl/movie");

        t.state = TorrentState::Completed;
        assert_eq!(t.effective_downloaded(), 1000);

        // Taille inconnue : on garde les octets réellement téléchargés.
        t.size = 0;
        t.total_size = 0;
        assert_eq!(t.effective_size(), 0);
        assert_eq!(t.effective_downloaded(), 300);
    }

    #[test]
    fn cloud_progress_and_extracting() {
        let mut t = Torrent {
            state: TorrentState::Fetching,
            ..Default::default()
        };
        assert_eq!(t.cloud_progress(), 0.0);
        t.total_size = 1000;
        t.ad_downloaded = 250;
        assert!((t.cloud_progress() - 0.25).abs() < 1e-9);
        t.ad_downloaded = 5000;
        assert_eq!(t.cloud_progress(), 1.0);
        t.ad_downloaded = 0;
        t.ad_ready = true;
        assert_eq!(t.cloud_progress(), 1.0);
        t.ad_ready = false;
        t.state = TorrentState::Downloading;
        assert_eq!(t.cloud_progress(), 1.0);
        t.state = TorrentState::Completed;
        assert_eq!(t.cloud_progress(), 1.0);

        assert!(!t.is_extracting());
        t.ad_status = "Extraction des archives…".into();
        assert!(t.is_extracting());
        t.ad_status = "DÉCOMPRESSION".into();
        assert!(t.is_extracting());
        t.ad_status = "Downloading".into();
        assert!(!t.is_extracting());
    }

    #[test]
    fn stage_label_covers_every_branch() {
        let label = |t: Torrent| t.stage_label();
        let base = || Torrent::default();

        assert_eq!(
            label(Torrent {
                state: TorrentState::Completed,
                ..base()
            }),
            "Terminé"
        );
        assert_eq!(
            label(Torrent {
                state: TorrentState::Paused,
                ..base()
            }),
            "En pause"
        );
        assert_eq!(
            label(Torrent {
                state: TorrentState::Error,
                availability: Availability::Unavailable,
                ..base()
            }),
            "Indisponible"
        );
        assert_eq!(
            label(Torrent {
                state: TorrentState::Error,
                ..base()
            }),
            "Erreur"
        );
        assert_eq!(
            label(Torrent {
                state: TorrentState::Queued,
                ad_ready: true,
                files_fetched: true,
                ..base()
            }),
            "En attente d'un créneau de téléchargement"
        );
        assert_eq!(
            label(Torrent {
                state: TorrentState::Queued,
                ..base()
            }),
            "En attente"
        );
        assert_eq!(
            label(Torrent {
                state: TorrentState::Fetching,
                ad_ready: true,
                ..base()
            }),
            "Récupération des fichiers AllDebrid…"
        );
        assert_eq!(
            label(Torrent {
                state: TorrentState::Fetching,
                ad_status: "Envoi du magnet".into(),
                ..base()
            }),
            "Envoi à AllDebrid…"
        );
        assert_eq!(
            label(Torrent {
                state: TorrentState::Fetching,
                ..base()
            }),
            "En attente d'AllDebrid…"
        );
        assert_eq!(
            label(Torrent {
                state: TorrentState::Fetching,
                alldebrid_id: Some(1),
                ad_status: "  ".into(),
                ..base()
            }),
            "AllDebrid : en file"
        );
        assert_eq!(
            label(Torrent {
                state: TorrentState::Fetching,
                alldebrid_id: Some(1),
                ad_status: "Downloading".into(),
                seeders: Some(7),
                total_size: 1000,
                ad_downloaded: 500,
                ..base()
            }),
            "AllDebrid : Downloading · 7 pair(s) · 50%"
        );
        let file = |selected| TorrentFile {
            selected,
            ..Default::default()
        };
        assert_eq!(
            label(Torrent {
                state: TorrentState::Downloading,
                files: vec![file(true), file(true)],
                ..base()
            }),
            "Téléchargement des fichiers…"
        );
        assert_eq!(
            label(Torrent {
                state: TorrentState::Downloading,
                files: vec![file(true), file(false)],
                ..base()
            }),
            "Téléchargement en cours"
        );
    }

    #[test]
    fn timestamps_are_current_unix_seconds() {
        let ts = now();
        assert!(ts > 1_500_000_000);
    }
}
