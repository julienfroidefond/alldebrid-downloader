use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

/// Valeur de `ad_status_code` quand le statut ne provient pas d'AllDebrid
/// (envoi en cours, échec d'envoi, magnet introuvable…) : `ad_status_code` ne
/// porte que des codes AllDebrid, la raison interne est dans `ad_status`.
pub const AD_CODE_NONE: i32 = -1;

/// Nombre maximal de relances automatiques consécutives d'un torrent indisponible.
pub const MAX_AUTO_RETRIES: u32 = 10;

/// Un magnet absent des réponses AllDebrid n'est déclaré introuvable qu'après
/// ce nombre de sondages consécutifs…
pub const MISSING_MIN_TICKS: u32 = 3;
/// … et au moins cette durée (secondes) depuis la première absence.
pub const MISSING_MIN_SECS: i64 = 60;

/// Durée (secondes) au-delà de laquelle un statut AllDebrid sans `statusCode`
/// fait passer le torrent en erreur.
pub const UNKNOWN_STATUS_TIMEOUT_SECS: i64 = 600;

/// Message d'un envoi à AllDebrid qui n'a jamais abouti (redémarrage pendant l'envoi).
pub const UPLOAD_INTERRUPTED_MSG: &str =
    "Envoi à AllDebrid interrompu : utilisez « Réessayer » pour renvoyer le torrent";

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

/// Statut affiché pendant l'extraction des archives.
pub const EXTRACTION_STATUS: &str = "Extraction des archives…";
/// Statuts de fin d'extraction : ne contiennent ni « extraction » ni
/// « décompression », pour que `is_extracting` redevienne faux.
pub const EXTRACTION_DONE_STATUS: &str = "Archives extraites";
pub const EXTRACTION_FAILED_STATUS: &str = "Archives non extraites";
pub const EXTRACTION_PENDING_STATUS: &str = "Archives à extraire";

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
    /// Mis en pause automatiquement parce que la limite de téléchargements
    /// simultanés a été abaissée (repris dès qu'un créneau se libère).
    pub paused_by_limit: bool,
    /// En attente d'un créneau AllDebrid (limite de magnets actifs atteinte).
    pub ad_upload_pending: bool,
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
    /// Relances automatiques consécutives (remis à zéro quand AllDebrid a le
    /// torrent prêt ou lors d'une relance manuelle).
    pub auto_retries: u32,
    /// Plafond de relances automatiques atteint : plus de relance programmée.
    pub auto_retry_exhausted: bool,
    /// Dernier état connu du signalement d'échec aux *arr (masquage de l'API
    /// qBittorrent) : sert uniquement à ne journaliser le masquage qu'une fois.
    /// La visibilité réelle est recalculée par [`Torrent::hidden_from_arr`].
    pub arr_failure_reported: bool,
    /// Problème AllDebrid transitoire (jeton refusé…) qui bloque un torrent en
    /// attente sans le passer en erreur ; retiré dès que l'API répond de nouveau.
    pub ad_warning: Option<String>,
    #[serde(skip)]
    pub missing_ticks: u32,
    /// Moment de la première absence consécutive du magnet chez AllDebrid.
    #[serde(skip)]
    pub missing_since: Option<i64>,
    /// Moment depuis lequel AllDebrid renvoie un statut sans `statusCode`.
    #[serde(skip)]
    pub status_unknown_since: Option<i64>,
    /// Relance en cours (bouton ou auto-retry) : empêche deux relances concurrentes.
    #[serde(skip)]
    pub retrying: bool,
}

/// Politique de signalement des échecs définitifs aux *arr (option
/// `report_failures_to_arr` active), dérivée de la configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArrFailurePolicy {
    /// Relance automatique des torrents indisponibles activée.
    pub auto_retry: bool,
    /// Nombre de relances automatiques consécutives infructueuses au-delà
    /// duquel l'échec est définitif (`report_failure_after`).
    pub after: u32,
}

impl Torrent {
    /// Échec définitif chez AllDebrid, à signaler à Sonarr/Radarr.
    ///
    /// Le torrent doit être en erreur avec une indisponibilité AllDebrid
    /// (`availability == Unavailable` : introuvable, sans source, listage
    /// impossible), hors pause et hors relance en cours ; les erreurs locales
    /// (disque, chemin refusé, liens à déverrouiller) et les refus AllDebrid
    /// (`Availability::Error`) ne sont pas concernés. L'échec est alors
    /// définitif si :
    /// - la relance automatique est désactivée (aucune nouvelle tentative
    ///   n'aura lieu sans action de l'utilisateur) ;
    /// - ou le plafond de relances automatiques est atteint
    ///   (`auto_retry_exhausted`) ;
    /// - ou `auto_retries`, le nombre de relances automatiques consécutives
    ///   déjà tentées (toutes échouées puisque le torrent est de nouveau en
    ///   erreur), atteint le seuil `policy.after`.
    ///
    /// `auto_retries` est remis à zéro par une relance manuelle et quand
    /// AllDebrid a de nouveau le torrent prêt : le torrent redevient alors
    /// visible des *arr.
    pub fn definitive_failure(&self, policy: ArrFailurePolicy) -> bool {
        self.state == TorrentState::Error
            && self.availability == Availability::Unavailable
            && !self.paused
            && !self.retrying
            && (!policy.auto_retry
                || self.auto_retry_exhausted
                || self.auto_retries >= policy.after)
    }

    /// Torrent masqué de l'API qBittorrent : option active (`policy`
    /// renseignée) et échec définitif.
    pub fn hidden_from_arr(&self, policy: Option<ArrFailurePolicy>) -> bool {
        policy.is_some_and(|p| self.definitive_failure(p))
    }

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

    /// L'extraction des archives est une étape de traitement, sans progression
    /// en octets. Seul un torrent en cours de téléchargement local peut être en
    /// extraction : un statut résiduel (arrêt pendant l'extraction) ne fait
    /// pas afficher `extracting: true` à vie.
    pub fn is_extracting(&self) -> bool {
        if self.state != TorrentState::Downloading {
            return false;
        }
        let status = self.ad_status.to_lowercase();
        status.contains("extraction") || status.contains("décompression")
    }

    /// Statut AllDebrid résiduel de l'extraction, quel que soit l'état.
    fn has_extraction_status(&self) -> bool {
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
            TorrentState::Queued | TorrentState::Fetching if self.ad_warning.is_some() => {
                self.ad_warning.clone().unwrap_or_default()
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

    /// Recalcule les agrégats dérivés des fichiers : taille totale, taille
    /// sélectionnée et octets téléchargés. Sans liste de fichiers, les tailles
    /// annoncées par AllDebrid sont conservées telles quelles.
    pub fn refresh_totals(&mut self) {
        if self.files.is_empty() {
            return;
        }
        let total: u64 = self.files.iter().map(|f| f.size).sum();
        if total > 0 {
            self.total_size = total;
        }
        let selected = self.selected_size();
        self.size = if selected > 0 {
            selected
        } else {
            self.total_size
        };
        if self.state == TorrentState::Completed && selected > 0 {
            self.downloaded = selected;
        } else {
            self.recompute_downloaded();
        }
    }

    fn selected_size(&self) -> u64 {
        self.files
            .iter()
            .filter(|f| f.selected)
            .map(|f| f.size)
            .sum()
    }

    /// Tous les fichiers sélectionnés sont-ils téléchargés ?
    pub fn all_selected_done(&self) -> bool {
        self.files
            .iter()
            .filter(|f| f.selected)
            .all(|f| f.status == FileStatus::Done)
    }

    /// Les fichiers sont connus et le torrent attend un créneau de téléchargement.
    pub fn can_start(&self) -> bool {
        self.state == TorrentState::Queued && !self.paused && self.ad_ready && self.files_fetched
    }

    /// Téléchargement prêt ou actif pouvant être suspendu par la limite de
    /// téléchargements simultanés (hors attente d'envoi AllDebrid).
    pub fn limit_eligible(&self) -> bool {
        !self.ad_upload_pending
            && ((self.state == TorrentState::Downloading && !self.paused) || self.can_start())
    }

    /// Mis en pause au titre de la limite de téléchargements simultanés, et
    /// toujours reprenable automatiquement (jamais confondu avec une pause
    /// manuelle ou une attente d'envoi AllDebrid).
    pub fn is_limit_paused(&self) -> bool {
        self.paused_by_limit
            && self.paused
            && self.state == TorrentState::Paused
            && !self.ad_upload_pending
            && self.ad_ready
            && self.files_fetched
    }

    // --- Transitions d'état -------------------------------------------------
    //
    // Chaque transition encode une règle métier ; les champs dérivés (tailles,
    // octets téléchargés) sont recalculés par le `TorrentStore` après mutation.

    /// Torrent jamais confié à AllDebrid (pas d'identifiant, pas prêt) alors
    /// qu'il attend AllDebrid : seul un envoi en cours explique cet état.
    fn awaiting_upload(&self) -> bool {
        self.alldebrid_id.is_none()
            && !self.ad_ready
            && matches!(
                self.state,
                TorrentState::Fetching | TorrentState::Queued | TorrentState::Paused
            )
    }

    /// L'envoi à AllDebrid n'a jamais abouti : erreur récupérable via « Réessayer »
    /// (ou par un nouvel ajout du même magnet, qui remplace l'entrée en erreur).
    pub fn upload_interrupted(&mut self) {
        self.reject(UPLOAD_INTERRUPTED_MSG);
        self.ad_status_code = AD_CODE_NONE;
    }

    /// Remise en état au chargement : un téléchargement interrompu par l'arrêt
    /// du serveur repart en file (ou reste en pause) ; un envoi à AllDebrid
    /// interrompu (aucun identifiant AllDebrid ni lien direct) passe en erreur,
    /// sinon le torrent resterait « en attente d'AllDebrid » indéfiniment.
    pub fn recover_after_restart(&mut self) {
        if self.ad_upload_pending && self.alldebrid_id.is_none() {
            // Toujours en attente d'un créneau AllDebrid : repris rapidement.
            self.paused = true;
            self.state = TorrentState::Paused;
            self.next_retry_at = None;
        } else if self.awaiting_upload() {
            self.upload_interrupted();
        } else if self.state == TorrentState::Downloading {
            self.state = if self.paused {
                TorrentState::Paused
            } else {
                TorrentState::Queued
            };
        }
        self.interrupt();
    }

    /// Arrêt du transfert local (pause, suppression, erreur) : vitesse nulle et
    /// fichiers en cours repassés en attente pour une reprise ultérieure.
    pub fn interrupt(&mut self) {
        self.dlspeed = 0;
        for f in &mut self.files {
            if f.status == FileStatus::Downloading {
                f.status = FileStatus::Pending;
            }
        }
    }

    /// Passage en erreur ; la disponibilité est laissée intacte.
    pub fn fail(&mut self, msg: impl Into<String>) {
        self.state = TorrentState::Error;
        self.error = Some(msg.into());
        if self.has_extraction_status() {
            self.ad_status = EXTRACTION_FAILED_STATUS.to_string();
        }
        self.interrupt();
    }

    /// Torrent introuvable ou sans source chez AllDebrid. `retry_at` programme
    /// la prochaine relance automatique (option active), sauf en pause : la
    /// relance sera alors due dès la reprise.
    pub fn mark_unavailable(&mut self, msg: impl Into<String>, retry_at: Option<i64>) {
        self.fail(msg);
        self.availability = Availability::Unavailable;
        if !self.paused
            && let Some(at) = retry_at
        {
            self.next_retry_at = Some(at);
        }
    }

    /// Le listage des fichiers a échoué côté AllDebrid (magnet expiré, liste
    /// vide) : le magnet n'est plus considéré prêt, pour que « Réessayer »
    /// relance le magnet (puis le renvoie) au lieu de relister en boucle.
    pub fn files_listing_failed(&mut self, msg: impl Into<String>, retry_at: Option<i64>) {
        self.mark_unavailable(msg, retry_at);
        self.ad_ready = false;
        self.files_fetched = false;
    }

    /// Refus d'AllDebrid (ou configuration manquante) au moment de l'envoi.
    pub fn reject(&mut self, msg: impl Into<String>) {
        self.fail(msg);
        self.availability = Availability::Error;
        self.ad_status = "Erreur".to_string();
    }

    /// AllDebrid signale un échec ; les codes « indisponible » programment une
    /// nouvelle tentative automatique si `retry_at` est fourni et que le
    /// torrent n'est pas en pause.
    pub fn debrid_failed(
        &mut self,
        msg: impl Into<String>,
        unavailable: bool,
        retry_at: Option<i64>,
    ) {
        self.fail(msg);
        self.availability = if unavailable {
            Availability::Unavailable
        } else {
            Availability::Error
        };
        if unavailable
            && !self.paused
            && let Some(at) = retry_at
        {
            self.next_retry_at = Some(at);
        }
    }

    /// Un sondage AllDebrid n'a pas retrouvé le magnet. Après au moins
    /// [`MISSING_MIN_TICKS`] échecs consécutifs étalés sur au moins
    /// [`MISSING_MIN_SECS`] secondes, le torrent est déclaré indisponible
    /// (renvoie `true`).
    pub fn missing_tick(&mut self, now_ts: i64, retry_at: Option<i64>) -> bool {
        self.missing_ticks = self.missing_ticks.saturating_add(1);
        let since = *self.missing_since.get_or_insert(now_ts);
        if self.missing_ticks >= MISSING_MIN_TICKS
            && now_ts - since >= MISSING_MIN_SECS
            && self.state != TorrentState::Error
            && !self.ad_ready
        {
            self.mark_unavailable(
                "Torrent introuvable chez AllDebrid (expiré ou supprimé)",
                retry_at,
            );
            self.ad_status = "Introuvable".to_string();
            self.ad_status_code = AD_CODE_NONE;
            return true;
        }
        false
    }

    /// Le magnet a été retrouvé chez AllDebrid : fin de la série d'absences.
    pub fn found_on_debrid(&mut self) {
        self.missing_ticks = 0;
        self.missing_since = None;
    }

    /// AllDebrid renvoie un statut sans `statusCode`. Le torrent garde son
    /// état ; au-delà de [`UNKNOWN_STATUS_TIMEOUT_SECS`], il passe en erreur
    /// (renvoie `true`) plutôt que de rester « en préparation » indéfiniment.
    pub fn unknown_debrid_status(&mut self, now_ts: i64) -> bool {
        let since = *self.status_unknown_since.get_or_insert(now_ts);
        if now_ts - since >= UNKNOWN_STATUS_TIMEOUT_SECS && self.state != TorrentState::Error {
            self.debrid_failed(
                "Statut AllDebrid inconnu depuis plus de 10 minutes",
                false,
                None,
            );
            self.status_unknown_since = None;
            return true;
        }
        false
    }

    /// En attente d'AllDebrid (préparation ou listage des fichiers), sauf en pause.
    pub fn wait_for_debrid(&mut self) {
        self.state = if self.paused {
            TorrentState::Paused
        } else {
            TorrentState::Fetching
        };
    }

    /// En file d'attente de téléchargement local, sauf en pause.
    pub fn queue(&mut self) {
        self.state = if self.paused {
            TorrentState::Paused
        } else {
            TorrentState::Queued
        };
    }

    /// AllDebrid prépare encore le torrent : retour en préparation, sauf en
    /// pause ou si le torrent est déjà terminé.
    pub fn debrid_downloading(&mut self) {
        self.availability = Availability::DebridDownloading;
        if self.state != TorrentState::Paused && self.state != TorrentState::Completed {
            self.state = TorrentState::Fetching;
        }
        self.error = None;
    }

    /// AllDebrid a terminé la préparation. Renvoie `true` si le torrent vient
    /// de devenir prêt.
    pub fn debrid_ready(&mut self) -> bool {
        let was_ready = self.ad_ready;
        self.ad_ready = true;
        // Le torrent est de nouveau disponible : le compteur d'auto-retry repart de zéro.
        self.auto_retries = 0;
        self.auto_retry_exhausted = false;
        if self.ready_on.is_none() {
            self.ready_on = Some(now());
        }
        self.availability = Availability::Available;
        self.error = None;
        if self.state != TorrentState::Paused && self.state != TorrentState::Completed {
            self.wait_for_debrid();
        }
        !was_ready
    }

    /// Les fichiers AllDebrid sont connus : le torrent entre en file locale.
    pub fn files_ready(&mut self, files: Vec<TorrentFile>, base_dir: String, content_path: String) {
        self.files = files;
        self.files_fetched = true;
        self.base_dir = base_dir;
        self.content_path = content_path;
        self.availability = Availability::Available;
        self.error = None;
        self.downloaded = 0;
        self.queue();
    }

    /// Démarrage du téléchargement local, si le torrent est éligible.
    pub fn start_downloading(&mut self) -> bool {
        if !self.can_start() {
            return false;
        }
        self.state = TorrentState::Downloading;
        self.error = None;
        self.dlspeed = 0;
        self.last_activity = now();
        true
    }

    /// Étape d'extraction des archives, comptée comme téléchargement local.
    pub fn start_extraction(&mut self) {
        self.ad_status = EXTRACTION_STATUS.to_string();
        self.state = TorrentState::Downloading;
    }

    /// Extraction interrompue (pause) : elle sera refaite à la reprise.
    pub fn suspend_extraction(&mut self) {
        if self.has_extraction_status() {
            self.ad_status = EXTRACTION_PENDING_STATUS.to_string();
        }
    }

    /// Remplace les fichiers par le résultat de l'extraction. `content_path`
    /// est le sous-dossier dédié au job (jamais le dossier de destination).
    pub fn replace_with_extracted(&mut self, files: Vec<TorrentFile>, content_path: String) {
        self.files = files;
        self.total_size = 0;
        self.content_path = content_path;
    }

    /// Fin du téléchargement local : tous les fichiers sélectionnés sont prêts.
    pub fn complete(&mut self) {
        if self.has_extraction_status() {
            self.ad_status = EXTRACTION_DONE_STATUS.to_string();
        }
        self.state = TorrentState::Completed;
        self.availability = Availability::Available;
        self.completion_on = Some(now());
        self.error = None;
        self.dlspeed = 0;
        self.last_activity = now();
        self.refresh_totals();
    }

    /// Mise en pause par l'utilisateur. Sans effet sur un torrent terminé
    /// (renvoie `false`) ; un torrent en erreur garde son état d'erreur.
    pub fn pause(&mut self) -> bool {
        if self.state == TorrentState::Completed {
            return false;
        }
        self.paused = true;
        self.paused_by_limit = false;
        self.dlspeed = 0;
        if self.state != TorrentState::Error {
            self.state = TorrentState::Paused;
        }
        true
    }

    /// Mise en pause automatique pour respecter la limite de téléchargements
    /// simultanés. Ne touche qu'un torrent prêt ou actif non déjà en pause.
    pub fn pause_by_limit(&mut self) -> bool {
        if !self.limit_eligible() {
            return false;
        }
        self.paused = true;
        self.paused_by_limit = true;
        self.dlspeed = 0;
        self.state = TorrentState::Paused;
        true
    }

    /// Reprise automatique d'une pause due à la limite, uniquement quand le
    /// torrent reste prêt à démarrer (fichiers connus, hors envoi AllDebrid).
    pub fn resume_by_limit(&mut self) -> bool {
        if !self.is_limit_paused() {
            return false;
        }
        self.paused = false;
        self.paused_by_limit = false;
        self.dlspeed = 0;
        self.state = TorrentState::Queued;
        true
    }

    /// Reprise par l'utilisateur. Renvoie `false` si le torrent n'était pas en pause.
    ///
    /// Un torrent en erreur reste en erreur (no-op volontaire) : la reprise
    /// (bouton ou `torrents/resume` de Sonarr/Radarr) ne doit pas relancer
    /// implicitement un torrent ; seule l'action « Réessayer » (ou l'auto-retry)
    /// le fait. Un torrent en pause jamais envoyé à AllDebrid (et dont l'envoi
    /// n'est pas en cours) passe en erreur récupérable au lieu d'attendre
    /// indéfiniment un identifiant AllDebrid.
    pub fn resume(&mut self) -> bool {
        if !self.paused {
            self.paused_by_limit = false;
            return false;
        }
        self.paused = false;
        self.paused_by_limit = false;
        if self.ad_upload_pending {
            self.state = TorrentState::Queued;
            self.next_retry_at = None;
            return true;
        }
        if self.state == TorrentState::Paused {
            if self.ad_ready && self.files_fetched {
                self.queue();
            } else if self.alldebrid_id.is_none()
                && !self.ad_ready
                && !self.ad_status.starts_with("Envoi")
            {
                self.upload_interrupted();
            } else {
                self.wait_for_debrid();
            }
        }
        true
    }

    /// AllDebrid a refusé l'envoi car trop de magnets sont actifs : le torrent
    /// est accepté localement en pause et renvoyé plus tard automatiquement.
    pub fn defer_ad_upload(&mut self, retry_at: i64) {
        self.ad_upload_pending = true;
        self.paused = true;
        self.paused_by_limit = false;
        self.state = TorrentState::Paused;
        self.ad_status = "En attente AllDebrid".to_string();
        self.ad_status_code = AD_CODE_NONE;
        self.availability = Availability::DebridDownloading;
        self.error = None;
        self.next_retry_at = Some(retry_at);
    }

    /// Réserve la relance d'un torrent : seul un torrent en erreur, sans autre
    /// relance en cours, peut être relancé (vérifié sous le verrou du registre).
    /// Une relance manuelle remet à zéro le compteur d'auto-retry.
    pub fn begin_retry(&mut self, auto: bool) -> Result<(), String> {
        if self.retrying {
            return Err("Relance déjà en cours".to_string());
        }
        if self.state != TorrentState::Error {
            return Err("Seul un torrent en erreur peut être relancé".to_string());
        }
        self.retrying = true;
        if auto {
            self.auto_retries = self.auto_retries.saturating_add(1);
        } else {
            self.auto_retries = 0;
            self.auto_retry_exhausted = false;
        }
        Ok(())
    }

    /// Fin de relance (succès ou échec).
    pub fn end_retry(&mut self) {
        self.retrying = false;
    }

    /// Plafond d'auto-retry atteint : plus aucune relance automatique programmée.
    /// Renvoie `true` à la première constatation.
    pub fn exhaust_auto_retry(&mut self) -> bool {
        self.next_retry_at = None;
        !std::mem::replace(&mut self.auto_retry_exhausted, true)
    }

    /// L'erreur vient de liens AllDebrid morts (déverrouillage refusé) : relancer
    /// le téléchargement local avec les mêmes liens ne servirait à rien.
    pub fn failed_on_debrid_links(&self) -> bool {
        self.error
            .as_deref()
            .is_some_and(|e| e.starts_with("Déverrouillage impossible"))
            && self
                .files
                .iter()
                .any(|f| f.selected && f.link_via != "direct")
    }

    /// Nouvelle tentative après une erreur de téléchargement local : les
    /// fichiers complets sont conservés, les autres repartent en attente.
    pub fn retry_download(&mut self) {
        for f in self.files.iter_mut().filter(|f| f.selected) {
            if f.size > 0 && f.downloaded >= f.size {
                f.status = FileStatus::Done;
            } else {
                f.status = FileStatus::Pending;
                f.error = None;
            }
        }
        self.error = None;
        self.dlspeed = 0;
        self.availability = Availability::Available;
        self.queue();
    }

    /// Nouvelle tentative de récupération de la liste des fichiers AllDebrid.
    pub fn retry_file_listing(&mut self) {
        self.error = None;
        self.availability = Availability::Unknown;
        self.wait_for_debrid();
    }

    /// Le magnet a été relancé (ou renvoyé) chez AllDebrid : préparation à
    /// reprendre de zéro, liste des fichiers comprise (liens frais).
    pub fn restart_on_debrid(&mut self) {
        self.ad_ready = false;
        self.files_fetched = false;
        self.ready_on = None;
        self.seeders = None;
        self.ad_status = "Queued".to_string();
        self.ad_status_code = 0;
        self.ad_downloaded = 0;
        self.ad_speed = 0;
        self.missing_since = None;
        self.status_unknown_since = None;
        self.availability = Availability::DebridDownloading;
        self.error = None;
        self.retry_count = self.retry_count.saturating_add(1);
        self.next_retry_at = None;
        self.missing_ticks = 0;
        self.wait_for_debrid();
    }

    // --- Suivi des fichiers --------------------------------------------------

    /// Progression d'un fichier en cours de téléchargement.
    pub fn record_file_progress(&mut self, idx: usize, written: u64) {
        if let Some(f) = self.files.get_mut(idx) {
            f.downloaded = written;
        }
        self.last_activity = now();
    }

    /// Changement de statut d'un fichier (début, fin de téléchargement…).
    pub fn set_file_status(&mut self, idx: usize, status: FileStatus, downloaded: u64) {
        if let Some(f) = self.files.get_mut(idx) {
            f.status = status;
            if downloaded > 0 || status == FileStatus::Done {
                f.downloaded = downloaded;
            }
            f.error = None;
        }
        self.last_activity = now();
    }

    /// Taille d'un fichier découverte au téléchargement (Content-Length),
    /// uniquement si elle était inconnue.
    pub fn discover_file_size(&mut self, idx: usize, size: u64) {
        if let Some(f) = self.files.get_mut(idx)
            && f.size == 0
        {
            f.size = size;
        }
    }
}

#[cfg(test)]
mod tests;
