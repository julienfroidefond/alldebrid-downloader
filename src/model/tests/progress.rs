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
    // Terminé : un statut d'extraction résiduel n'est pas une extraction en cours.
    assert!(!t.is_extracting());
    t.state = TorrentState::Downloading;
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
fn refresh_totals_derives_sizes_from_files() {
    // Sans fichiers : les tailles annoncées par AllDebrid sont conservées.
    let mut t = Torrent {
        total_size: 999,
        downloaded: 12,
        ..Default::default()
    };
    t.refresh_totals();
    assert_eq!((t.size, t.total_size, t.downloaded), (0, 999, 12));

    t.files = vec![
        file(100, 40, true, FileStatus::Downloading),
        file(50, 0, false, FileStatus::Skipped),
    ];
    t.refresh_totals();
    assert_eq!((t.size, t.total_size, t.downloaded), (100, 150, 40));

    // Aucune taille sélectionnée : repli sur la taille totale.
    t.files[0].selected = false;
    t.refresh_totals();
    assert_eq!(t.size, 150);

    // Tailles inconnues : la taille totale précédente est conservée.
    t.files = vec![file(0, 25, true, FileStatus::Downloading)];
    t.refresh_totals();
    assert_eq!((t.size, t.total_size, t.downloaded), (150, 150, 25));

    // Terminé : les octets téléchargés valent la taille sélectionnée.
    t.files = vec![file(100, 90, true, FileStatus::Done)];
    t.state = TorrentState::Completed;
    t.refresh_totals();
    assert_eq!((t.size, t.downloaded), (100, 100));
}

#[test]
fn extraction_and_file_tracking() {
    let mut t = Torrent {
        state: TorrentState::Downloading,
        total_size: 500,
        files: vec![file(0, 0, true, FileStatus::Pending)],
        ..Default::default()
    };
    t.discover_file_size(0, 300);
    assert_eq!(t.files[0].size, 300);
    // Une taille déjà connue n'est pas écrasée ; un index invalide est ignoré.
    t.discover_file_size(0, 999);
    t.discover_file_size(5, 1);
    assert_eq!(t.files[0].size, 300);

    t.set_file_status(0, FileStatus::Downloading, 0);
    assert_eq!(t.files[0].downloaded, 0);
    t.record_file_progress(0, 120);
    assert_eq!(t.files[0].downloaded, 120);
    t.set_file_status(0, FileStatus::Done, 300);
    assert_eq!(t.files[0].downloaded, 300);

    t.start_extraction();
    assert_eq!(t.state, TorrentState::Downloading);
    assert!(t.is_extracting());
    t.replace_with_extracted(vec![file(0, 0, true, FileStatus::Done)], "/dl".into());
    t.refresh_totals();
    // Extraction de fichiers vides : les tailles retombent à zéro.
    assert_eq!((t.size, t.total_size), (0, 0));
    assert_eq!(t.content_path, "/dl");
}

#[test]
fn timestamps_are_current_unix_seconds() {
    let ts = now();
    assert!(ts > 1_500_000_000);
}
