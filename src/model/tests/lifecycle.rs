use super::*;

#[test]
fn recover_after_restart_requeues_interrupted_downloads() {
    let mut t = Torrent {
        state: TorrentState::Downloading,
        dlspeed: 10,
        files: vec![file(10, 5, true, FileStatus::Downloading)],
        ..Default::default()
    };
    t.recover_after_restart();
    assert_eq!(t.state, TorrentState::Queued);
    assert_eq!(t.dlspeed, 0);
    assert_eq!(t.files[0].status, FileStatus::Pending);

    let mut paused = Torrent {
        state: TorrentState::Downloading,
        paused: true,
        ..Default::default()
    };
    paused.recover_after_restart();
    assert_eq!(paused.state, TorrentState::Paused);

    let mut done = Torrent {
        state: TorrentState::Completed,
        ..Default::default()
    };
    done.recover_after_restart();
    assert_eq!(done.state, TorrentState::Completed);
}

#[test]
fn failures_set_error_and_availability() {
    let mut t = Torrent {
        state: TorrentState::Downloading,
        availability: Availability::Available,
        dlspeed: 100,
        files: vec![
            file(10, 5, true, FileStatus::Downloading),
            file(10, 10, true, FileStatus::Done),
        ],
        ..Default::default()
    };
    t.fail("boom");
    assert_eq!(t.state, TorrentState::Error);
    assert_eq!(t.error.as_deref(), Some("boom"));
    assert_eq!(t.availability, Availability::Available);
    assert_eq!(t.dlspeed, 0);
    assert_eq!(t.files[0].status, FileStatus::Pending);
    assert_eq!(t.files[1].status, FileStatus::Done);

    let mut t = Torrent::default();
    t.mark_unavailable("absent", None);
    assert_eq!(t.state, TorrentState::Error);
    assert_eq!(t.availability, Availability::Unavailable);
    assert_eq!(t.next_retry_at, None);

    let mut t = Torrent::default();
    t.reject("refusé");
    assert_eq!(t.availability, Availability::Error);
    assert_eq!(t.ad_status, "Erreur");
    assert_eq!(t.error.as_deref(), Some("refusé"));
}

#[test]
fn debrid_failed_schedules_retry_only_when_unavailable_and_running() {
    let mut t = Torrent::default();
    t.debrid_failed("pas de pair", true, Some(42));
    assert_eq!(t.state, TorrentState::Error);
    assert_eq!(t.availability, Availability::Unavailable);
    assert_eq!(t.next_retry_at, Some(42));

    let mut t = Torrent::default();
    t.debrid_failed("interne", false, Some(42));
    assert_eq!(t.availability, Availability::Error);
    assert_eq!(t.next_retry_at, None);

    let mut t = Torrent {
        paused: true,
        ..Default::default()
    };
    t.debrid_failed("pas de pair", true, Some(42));
    assert_eq!(t.next_retry_at, None);

    let mut t = Torrent::default();
    t.debrid_failed("pas de pair", true, None);
    assert_eq!(t.next_retry_at, None);
}

#[test]
fn missing_tick_needs_three_ticks_and_sixty_seconds_unless_ready() {
    let mut t = Torrent {
        state: TorrentState::Fetching,
        ..Default::default()
    };
    assert!(!t.missing_tick(1000, None));
    assert!(!t.missing_tick(1003, None));
    // Trois absences en ~9 s : pas encore introuvable (audit : seuil trop court).
    assert!(!t.missing_tick(1009, None));
    assert_eq!(t.state, TorrentState::Fetching);
    assert!(t.missing_tick(1060, Some(2000)));
    assert_eq!(t.state, TorrentState::Error);
    assert_eq!(t.availability, Availability::Unavailable);
    assert_eq!(t.ad_status, "Introuvable");
    // Raison interne : pas de faux code AllDebrid (15 = « aucun pair »).
    assert_eq!(t.ad_status_code, AD_CODE_NONE);
    // La relance automatique est programmée.
    assert_eq!(t.next_retry_at, Some(2000));
    // Déjà en erreur : plus de nouvelle transition.
    assert!(!t.missing_tick(1100, None));
    assert_eq!(t.missing_ticks, 5);

    // Magnet retrouvé : la série d'absences repart de zéro.
    let mut t = Torrent {
        state: TorrentState::Fetching,
        ..Default::default()
    };
    t.missing_tick(0, None);
    t.found_on_debrid();
    assert_eq!((t.missing_ticks, t.missing_since), (0, None));

    let mut ready = Torrent {
        state: TorrentState::Fetching,
        ad_ready: true,
        missing_ticks: 5,
        missing_since: Some(0),
        ..Default::default()
    };
    assert!(!ready.missing_tick(1000, None));
    assert_eq!(ready.state, TorrentState::Fetching);
}

#[test]
fn debrid_progress_transitions_respect_pause_and_completion() {
    let mut t = Torrent {
        state: TorrentState::Error,
        error: Some("x".into()),
        ..Default::default()
    };
    t.debrid_downloading();
    assert_eq!(t.state, TorrentState::Fetching);
    assert_eq!(t.availability, Availability::DebridDownloading);
    assert!(t.error.is_none());

    let mut paused = Torrent {
        state: TorrentState::Paused,
        paused: true,
        ..Default::default()
    };
    paused.debrid_downloading();
    assert_eq!(paused.state, TorrentState::Paused);
    assert!(paused.debrid_ready());
    assert_eq!(paused.state, TorrentState::Paused);
    assert!(paused.ad_ready);
    assert!(paused.ready_on.is_some());
    assert_eq!(paused.availability, Availability::Available);
    // Déjà prêt : pas de nouvelle annonce.
    assert!(!paused.debrid_ready());

    // Un torrent en erreur mais marqué en pause repasse en pause.
    let mut t = Torrent {
        state: TorrentState::Error,
        paused: true,
        ..Default::default()
    };
    t.debrid_ready();
    assert_eq!(t.state, TorrentState::Paused);

    let mut done = Torrent {
        state: TorrentState::Completed,
        ..Default::default()
    };
    done.debrid_ready();
    done.debrid_downloading();
    assert_eq!(done.state, TorrentState::Completed);
}

#[test]
fn files_ready_then_start_then_complete() {
    let mut t = Torrent {
        state: TorrentState::Fetching,
        ad_ready: true,
        error: Some("old".into()),
        downloaded: 7,
        ..Default::default()
    };
    assert!(!t.start_downloading());
    t.files_ready(
        vec![file(100, 0, true, FileStatus::Pending)],
        "/dl/x".into(),
        "/dl/x/a".into(),
    );
    assert_eq!(t.state, TorrentState::Queued);
    assert!(t.files_fetched);
    assert_eq!(t.base_dir, "/dl/x");
    assert_eq!(t.content_path, "/dl/x/a");
    assert_eq!(t.availability, Availability::Available);
    assert!(t.error.is_none());
    assert_eq!(t.downloaded, 0);

    assert!(t.can_start());
    t.dlspeed = 5;
    assert!(t.start_downloading());
    assert_eq!(t.state, TorrentState::Downloading);
    assert_eq!(t.dlspeed, 0);
    assert!(t.last_activity > 0);
    // Déjà démarré : refusé.
    assert!(!t.start_downloading());

    t.set_file_status(0, FileStatus::Done, 100);
    assert!(t.all_selected_done());
    t.complete();
    assert_eq!(t.state, TorrentState::Completed);
    assert!(t.completion_on.is_some());
    assert_eq!(t.availability, Availability::Available);

    let mut paused = Torrent {
        paused: true,
        ..Default::default()
    };
    paused.files_ready(Vec::new(), String::new(), String::new());
    assert_eq!(paused.state, TorrentState::Paused);
    assert!(!paused.start_downloading());
}

#[test]
fn pause_and_resume_rules() {
    let mut done = Torrent {
        state: TorrentState::Completed,
        ..Default::default()
    };
    assert!(!done.pause());
    assert!(!done.paused);

    let mut err = Torrent {
        state: TorrentState::Error,
        ..Default::default()
    };
    assert!(err.pause());
    assert!(err.paused);
    assert_eq!(err.state, TorrentState::Error);
    assert!(err.resume());
    assert_eq!(err.state, TorrentState::Error);
    assert!(!err.resume());

    let mut t = Torrent {
        state: TorrentState::Downloading,
        dlspeed: 9,
        ad_ready: true,
        files_fetched: true,
        ..Default::default()
    };
    assert!(t.pause());
    assert_eq!(t.state, TorrentState::Paused);
    assert_eq!(t.dlspeed, 0);
    assert!(t.resume());
    assert_eq!(t.state, TorrentState::Queued);

    let mut cloud = Torrent {
        state: TorrentState::Fetching,
        alldebrid_id: Some(1),
        ..Default::default()
    };
    cloud.pause();
    cloud.resume();
    assert_eq!(cloud.state, TorrentState::Fetching);

    // Envoi en cours (pause pendant l'ajout) : la reprise attend la réponse.
    let mut sending = Torrent {
        state: TorrentState::Paused,
        paused: true,
        ad_status: "Envoi à AllDebrid…".into(),
        ..Default::default()
    };
    sending.resume();
    assert_eq!(sending.state, TorrentState::Fetching);
}

#[test]
fn limit_pause_transitions_track_only_automatic_pauses() {
    let mut t = Torrent {
        state: TorrentState::Downloading,
        dlspeed: 42,
        ad_ready: true,
        files_fetched: true,
        ..Default::default()
    };
    assert!(!t.paused_by_limit);
    assert!(t.limit_eligible());
    assert!(t.pause_by_limit());
    assert!(t.paused);
    assert!(t.paused_by_limit);
    assert_eq!(t.state, TorrentState::Paused);
    assert_eq!(t.dlspeed, 0);
    assert!(t.is_limit_paused());
    assert!(!t.limit_eligible());
    assert!(!t.pause_by_limit());
    assert!(t.resume_by_limit());
    assert!(!t.paused);
    assert!(!t.paused_by_limit);
    assert_eq!(t.state, TorrentState::Queued);
    assert!(!t.resume_by_limit());
    assert!(t.limit_eligible());

    // Pause manuelle d'un torrent mis en pause par la limite : ne sera pas
    // reprise automatiquement.
    let mut t = Torrent {
        state: TorrentState::Queued,
        ad_ready: true,
        files_fetched: true,
        ..Default::default()
    };
    assert!(t.pause_by_limit());
    assert!(t.pause());
    assert!(!t.paused_by_limit);
    assert!(!t.is_limit_paused());
    assert!(!t.resume_by_limit());
    assert!(t.resume());
    assert!(!t.paused);
    assert_eq!(t.state, TorrentState::Queued);

    // Reprise manuelle d'une pause due à la limite : efface aussi le marqueur.
    let mut t = Torrent {
        state: TorrentState::Queued,
        ad_ready: true,
        files_fetched: true,
        ..Default::default()
    };
    assert!(t.pause_by_limit());
    assert!(t.resume());
    assert!(!t.paused_by_limit);
    assert_eq!(t.state, TorrentState::Queued);

    // Déjà en pause manuelle : jamais ré-étiqueté par la limite.
    let mut manual = Torrent {
        state: TorrentState::Paused,
        paused: true,
        ad_ready: true,
        files_fetched: true,
        ..Default::default()
    };
    assert!(!manual.limit_eligible());
    assert!(!manual.pause_by_limit());
    assert!(!manual.paused_by_limit);

    // En attente d'envoi AllDebrid : ni pausable ni reprenable par la limite.
    let mut pending = Torrent {
        state: TorrentState::Queued,
        ad_ready: true,
        files_fetched: true,
        ad_upload_pending: true,
        ..Default::default()
    };
    assert!(!pending.limit_eligible());
    assert!(!pending.pause_by_limit());
    pending.paused_by_limit = true;
    assert!(!pending.is_limit_paused());
    pending.paused_by_limit = false;
    pending.defer_ad_upload(123);
    assert!(!pending.paused_by_limit);
    assert_eq!(pending.state, TorrentState::Paused);
    assert!(!pending.resume_by_limit());

    // États non concernés par la limite.
    for state in [
        TorrentState::Fetching,
        TorrentState::Completed,
        TorrentState::Error,
    ] {
        let mut t = Torrent {
            state,
            ad_ready: true,
            files_fetched: true,
            ..Default::default()
        };
        assert!(!t.limit_eligible());
        assert!(!t.pause_by_limit());
        assert!(!t.paused_by_limit);
    }
}

#[test]
fn persisted_torrent_without_limit_flag_defaults_to_false() {
    let mut value = serde_json::to_value(Torrent::default()).unwrap();
    value.as_object_mut().unwrap().remove("paused_by_limit");
    let t: Torrent = serde_json::from_value(value).unwrap();
    assert!(!t.paused_by_limit);
}

#[test]
fn resume_of_never_sent_torrent_becomes_recoverable_error() {
    // Audit H1 : en pause sans identifiant AllDebrid ni envoi en cours, la
    // reprise laissait le torrent « en attente d'AllDebrid » à vie.
    let mut t = Torrent {
        state: TorrentState::Paused,
        paused: true,
        magnet: Some("magnet:?xt=urn:btih:x".into()),
        ad_status: "Queued".into(),
        ..Default::default()
    };
    assert!(t.resume());
    assert_eq!(t.state, TorrentState::Error);
    assert_eq!(t.phase(), Phase::Problem);
    assert_eq!(t.error.as_deref(), Some(UPLOAD_INTERRUPTED_MSG));
}

#[test]
fn recover_after_restart_fails_interrupted_uploads() {
    // Audit H1 : redémarrage pendant l'envoi → `Fetching` sans identifiant.
    for (state, paused) in [
        (TorrentState::Fetching, false),
        (TorrentState::Paused, true),
        (TorrentState::Queued, false),
    ] {
        let mut t = Torrent {
            state,
            paused,
            ad_status: "Envoi à AllDebrid…".into(),
            ad_status_code: AD_CODE_NONE,
            availability: Availability::DebridDownloading,
            ..Default::default()
        };
        t.recover_after_restart();
        assert_eq!(t.state, TorrentState::Error, "{state:?}");
        assert_eq!(t.availability, Availability::Error);
        assert_eq!(t.error.as_deref(), Some(UPLOAD_INTERRUPTED_MSG));
    }

    // Envoyé (identifiant connu) ou lien direct (prêt) : intact.
    let mut sent = Torrent {
        state: TorrentState::Fetching,
        alldebrid_id: Some(3),
        ..Default::default()
    };
    sent.recover_after_restart();
    assert_eq!(sent.state, TorrentState::Fetching);
    let mut direct = Torrent {
        state: TorrentState::Queued,
        ad_ready: true,
        files_fetched: true,
        ..Default::default()
    };
    direct.recover_after_restart();
    assert_eq!(direct.state, TorrentState::Queued);
}

#[test]
fn mark_unavailable_schedules_auto_retry_unless_paused() {
    // Audit H3 : l'échéance n'était jamais posée par ce chemin.
    let mut t = Torrent::default();
    t.mark_unavailable("absent", Some(42));
    assert_eq!(t.next_retry_at, Some(42));
    let mut paused = Torrent {
        paused: true,
        ..Default::default()
    };
    paused.mark_unavailable("absent", Some(42));
    assert_eq!(paused.next_retry_at, None);
}

#[test]
fn files_listing_failure_forgets_readiness() {
    // Audit H2 : `ad_ready` restait vrai, « Réessayer » relistait en boucle.
    let mut t = Torrent {
        state: TorrentState::Fetching,
        ad_ready: true,
        ..Default::default()
    };
    t.files_listing_failed("introuvable", Some(7));
    assert_eq!(t.state, TorrentState::Error);
    assert_eq!(t.availability, Availability::Unavailable);
    assert!(!t.ad_ready);
    assert!(!t.files_fetched);
    assert_eq!(t.next_retry_at, Some(7));
}

#[test]
fn unknown_debrid_status_fails_after_timeout() {
    let mut t = Torrent {
        state: TorrentState::Fetching,
        alldebrid_id: Some(1),
        ..Default::default()
    };
    assert!(!t.unknown_debrid_status(100));
    assert!(!t.unknown_debrid_status(100 + UNKNOWN_STATUS_TIMEOUT_SECS - 1));
    assert_eq!(t.state, TorrentState::Fetching);
    assert!(t.unknown_debrid_status(100 + UNKNOWN_STATUS_TIMEOUT_SECS));
    assert_eq!(t.state, TorrentState::Error);
    assert_eq!(t.availability, Availability::Error);
}

#[test]
fn begin_retry_only_from_error_and_once_at_a_time() {
    // Audit M5 : relance d'un torrent terminé / en cours, relances concurrentes.
    for state in [
        TorrentState::Completed,
        TorrentState::Downloading,
        TorrentState::Fetching,
        TorrentState::Queued,
        TorrentState::Paused,
    ] {
        let mut t = Torrent {
            state,
            ..Default::default()
        };
        assert!(t.begin_retry(false).is_err(), "{state:?}");
        assert!(!t.retrying);
    }
    let mut t = Torrent {
        state: TorrentState::Error,
        auto_retries: 4,
        auto_retry_exhausted: true,
        ..Default::default()
    };
    assert!(t.begin_retry(true).is_ok());
    assert_eq!(t.auto_retries, 5);
    assert!(t.begin_retry(false).unwrap_err().contains("déjà en cours"));
    t.end_retry();
    // Une relance manuelle remet le compteur d'auto-retry à zéro.
    assert!(t.begin_retry(false).is_ok());
    assert_eq!(t.auto_retries, 0);
    assert!(!t.auto_retry_exhausted);
}

#[test]
fn definitive_failure_rule() {
    let dead = || Torrent {
        state: TorrentState::Error,
        availability: Availability::Unavailable,
        ..Default::default()
    };
    let no_retry = ArrFailurePolicy {
        auto_retry: false,
        after: 3,
    };
    let retry = ArrFailurePolicy {
        auto_retry: true,
        after: 3,
    };
    // Sans relance automatique : définitif dès le premier échec.
    assert!(dead().definitive_failure(no_retry));
    // Avec relance automatique : seulement au seuil…
    let mut t = dead();
    t.auto_retries = 2;
    assert!(!t.definitive_failure(retry));
    t.auto_retries = 3;
    assert!(t.definitive_failure(retry));
    // … ou une fois le plafond atteint.
    let mut t = dead();
    t.auto_retry_exhausted = true;
    assert!(t.definitive_failure(retry));

    // Exclus : pause, relance en cours, erreur locale ou refus AllDebrid,
    // torrent hors erreur.
    let mut paused = dead();
    paused.paused = true;
    assert!(!paused.definitive_failure(no_retry));
    let mut retrying = dead();
    retrying.retrying = true;
    assert!(!retrying.definitive_failure(no_retry));
    for availability in [
        Availability::Available,
        Availability::Error,
        Availability::Unknown,
        Availability::DebridDownloading,
    ] {
        let mut t = dead();
        t.availability = availability;
        assert!(!t.definitive_failure(no_retry), "{availability:?}");
    }
    let mut fetching = dead();
    fetching.state = TorrentState::Fetching;
    assert!(!fetching.definitive_failure(no_retry));

    // Option inactive : jamais masqué.
    assert!(!dead().hidden_from_arr(None));
    assert!(dead().hidden_from_arr(Some(no_retry)));

    // Relance manuelle : compteur remis à zéro, le torrent redevient visible.
    let mut t = dead();
    t.auto_retries = 5;
    assert!(t.hidden_from_arr(Some(retry)));
    t.begin_retry(false).unwrap();
    assert!(!t.hidden_from_arr(Some(retry)));
    t.end_retry();
    assert!(!t.hidden_from_arr(Some(retry)));
}

#[test]
fn exhaust_auto_retry_reports_once() {
    let mut t = Torrent {
        next_retry_at: Some(5),
        ..Default::default()
    };
    assert!(t.exhaust_auto_retry());
    assert!(t.auto_retry_exhausted);
    assert_eq!(t.next_retry_at, None);
    assert!(!t.exhaust_auto_retry());
    // De nouveau prêt chez AllDebrid : le compteur repart de zéro.
    t.auto_retries = MAX_AUTO_RETRIES;
    t.debrid_ready();
    assert_eq!(t.auto_retries, 0);
    assert!(!t.auto_retry_exhausted);
}

#[test]
fn ad_warning_overrides_waiting_stage_label() {
    let t = Torrent {
        state: TorrentState::Fetching,
        alldebrid_id: Some(1),
        ad_warning: Some("Clé API AllDebrid refusée".into()),
        ..Default::default()
    };
    assert_eq!(t.stage_label(), "Clé API AllDebrid refusée");
}

#[test]
fn failed_on_debrid_links_detects_unlock_errors() {
    let mut t = Torrent {
        error: Some("Déverrouillage impossible pour a.mkv : lien mort (LINK_DOWN)".into()),
        files: vec![TorrentFile {
            selected: true,
            link_via: "alldebrid".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(t.failed_on_debrid_links());
    t.files[0].link_via = "direct".into();
    assert!(!t.failed_on_debrid_links());
    t.files[0].link_via = "alldebrid".into();
    t.error = Some("Disque plein".into());
    assert!(!t.failed_on_debrid_links());
}

#[test]
fn retry_transitions() {
    let mut t = Torrent {
        state: TorrentState::Error,
        error: Some("x".into()),
        dlspeed: 3,
        files: vec![
            file(10, 10, true, FileStatus::Error),
            TorrentFile {
                error: Some("e".into()),
                ..file(10, 3, true, FileStatus::Error)
            },
            file(10, 0, false, FileStatus::Skipped),
        ],
        ..Default::default()
    };
    t.retry_download();
    assert_eq!(t.state, TorrentState::Queued);
    assert_eq!(t.availability, Availability::Available);
    assert!(t.error.is_none());
    assert_eq!(t.files[0].status, FileStatus::Done);
    assert_eq!(t.files[1].status, FileStatus::Pending);
    assert!(t.files[1].error.is_none());
    assert_eq!(t.files[2].status, FileStatus::Skipped);

    let mut t = Torrent {
        state: TorrentState::Error,
        paused: true,
        error: Some("x".into()),
        ..Default::default()
    };
    t.availability = Availability::Unavailable;
    t.retry_file_listing();
    assert_eq!(t.state, TorrentState::Paused);
    assert!(t.error.is_none());
    // Plus « indisponible » pendant le nouveau listage.
    assert_eq!(t.availability, Availability::Unknown);

    let mut t = Torrent {
        state: TorrentState::Error,
        ad_ready: true,
        files_fetched: true,
        ready_on: Some(9),
        seeders: Some(4),
        ad_downloaded: 5,
        ad_speed: 5,
        missing_ticks: 2,
        missing_since: Some(3),
        next_retry_at: Some(1),
        retry_count: 1,
        ..Default::default()
    };
    t.restart_on_debrid();
    assert_eq!(t.state, TorrentState::Fetching);
    assert!(!t.ad_ready);
    // Préparation reprise de zéro : liens à relister, dates et pairs oubliés.
    assert!(!t.files_fetched);
    assert_eq!((t.ready_on, t.seeders, t.missing_since), (None, None, None));
    assert_eq!(t.ad_status, "Queued");
    assert_eq!(t.ad_status_code, 0);
    assert_eq!((t.ad_downloaded, t.ad_speed, t.missing_ticks), (0, 0, 0));
    assert_eq!(t.availability, Availability::DebridDownloading);
    assert_eq!(t.retry_count, 2);
    assert!(t.next_retry_at.is_none());
}

#[test]
fn extraction_status_is_reset_by_complete_fail_and_pause() {
    let mut t = Torrent {
        state: TorrentState::Downloading,
        ..Default::default()
    };
    t.start_extraction();
    assert!(t.is_extracting());
    t.complete();
    assert!(!t.is_extracting());
    assert_eq!(t.ad_status, EXTRACTION_DONE_STATUS);

    let mut t = Torrent::default();
    t.start_extraction();
    t.fail("Extraction impossible");
    assert!(!t.is_extracting());
    assert_eq!(t.ad_status, EXTRACTION_FAILED_STATUS);

    let mut t = Torrent::default();
    t.start_extraction();
    t.suspend_extraction();
    assert!(!t.is_extracting());
    assert_eq!(t.ad_status, EXTRACTION_PENDING_STATUS);

    // Un statut résiduel (arrêt pendant l'extraction) n'est pas une extraction en cours.
    let t = Torrent {
        ad_status: EXTRACTION_STATUS.into(),
        state: TorrentState::Queued,
        ..Default::default()
    };
    assert!(!t.is_extracting());

    // Statut AllDebrid ordinaire : intact.
    let mut t = Torrent {
        ad_status: "Ready".into(),
        ..Default::default()
    };
    t.complete();
    assert_eq!(t.ad_status, "Ready");
}
