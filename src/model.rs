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
        self.dlspeed = 0;
        if self.state != TorrentState::Error {
            self.state = TorrentState::Paused;
        }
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
            return false;
        }
        self.paused = false;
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

    fn file(size: u64, downloaded: u64, selected: bool, status: FileStatus) -> TorrentFile {
        TorrentFile {
            size,
            downloaded,
            selected,
            status,
            ..Default::default()
        }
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
}
