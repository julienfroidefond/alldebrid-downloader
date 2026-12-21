//! Statistiques de téléchargement (échantillons périodiques) et historique
//! persistant des téléchargements terminés. La persistance passe par `storage`.

use crate::model::{Torrent, TorrentState, now};
use serde::Serialize;
use std::path::PathBuf;

/// Un point de la série statistique.
///
/// Agrégation par seau : tous les compteurs (et `speed`, `downloaded`) sont la
/// moyenne arrondie des échantillons du seau. La moyenne étant linéaire, les
/// étapes empilées restent cohérentes entre elles (`downloading + fetching`
/// ≈ `active`), ce que ne garantissait pas un maximum pris colonne par colonne.
/// Seul `speed_max` est un maximum.
#[derive(Serialize, Clone, Debug)]
pub struct StatsSample {
    pub ts: i64,
    pub speed: u64,
    pub downloaded: u64,
    /// Torrents actifs : vers le disque + chez AllDebrid (sans la file
    /// d'attente), même définition que `active` du tableau de bord.
    pub active: usize,
    pub total: usize,
    pub completed: usize,
    /// Torrents en cours de téléchargement vers le disque.
    pub downloading: usize,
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

/// Totaux de la période demandée, calculés en SQL sur toutes les entrées (la
/// liste détaillée, elle, est plafonnée à `limit` entrées).
#[derive(Serialize, Clone, Debug, Default)]
pub struct HistoryPeriod {
    pub count: u64,
    pub bytes: u64,
    /// Vrai si la liste détaillée ne contient pas toute la période.
    pub truncated: bool,
    /// Nombre maximal d'entrées détaillées renvoyées.
    pub limit: u64,
}

impl HistoryEntry {
    fn from_torrent(t: &Torrent) -> Option<Self> {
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

/// Compteurs instantanés calculés à partir d'un instantané des torrents.
/// Calculés sans attente pour ne pas garder de verrou pendant l'écriture SQLite.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SampleCounts {
    pub(crate) speed: u64,
    pub(crate) downloaded: u64,
    pub(crate) active: usize,
    pub(crate) total: usize,
    pub(crate) completed: usize,
    pub(crate) downloading: usize,
    pub(crate) fetching: usize,
    pub(crate) queued: usize,
    pub(crate) errors: usize,
    pub(crate) paused: usize,
}

impl SampleCounts {
    pub fn from_torrents<'a>(torrents: impl IntoIterator<Item = &'a Torrent>) -> Self {
        let mut c = Self::default();
        for t in torrents {
            c.total += 1;
            c.downloaded += t.downloaded;
            match t.state {
                TorrentState::Downloading => {
                    c.speed += t.dlspeed;
                    c.downloading += 1;
                    c.active += 1;
                }
                TorrentState::Fetching => {
                    c.fetching += 1;
                    c.active += 1;
                }
                // La file d'attente n'est pas « active » (cf. tableau de bord).
                TorrentState::Queued => c.queued += 1,
                TorrentState::Completed => c.completed += 1,
                TorrentState::Error => c.errors += 1,
                TorrentState::Paused => c.paused += 1,
            }
        }
        c
    }
}

/// Statistiques et historique adossés à la base SQLite de l'application.
pub struct StatsHistory {
    db_path: PathBuf,
}

impl StatsHistory {
    /// Le schéma doit avoir été créé par `storage::init`.
    pub fn new(db_path: PathBuf) -> Self {
        Self { db_path }
    }

    /// Reporte dans l'historique les torrents terminés (au démarrage, pour les
    /// complétions antérieures à l'historique). Idempotent.
    pub fn backfill_history<'a>(&self, torrents: impl IntoIterator<Item = &'a Torrent>) {
        let entries: Vec<HistoryEntry> = torrents
            .into_iter()
            .filter(|t| t.state == TorrentState::Completed)
            .filter_map(HistoryEntry::from_torrent)
            .collect();
        crate::storage::insert_history(&self.db_path, &entries);
    }

    /// Persiste un échantillon basse fréquence pour le tableau de bord statistique.
    pub async fn record_sample(&self, counts: SampleCounts) {
        let path = self.db_path.clone();
        let ts = now();
        let _ = tokio::task::spawn_blocking(move || {
            crate::storage::insert_sample(&path, ts, &counts);
        })
        .await;
    }

    /// Échantillons depuis `since`, agrégés par seaux de `bucket` secondes pour
    /// que les longues périodes restent légères (quelques centaines de points).
    pub async fn samples(&self, since: i64, bucket: i64) -> Vec<StatsSample> {
        let path = self.db_path.clone();
        let bucket = bucket.max(1);
        tokio::task::spawn_blocking(move || crate::storage::load_samples(&path, since, bucket))
            .await
            .unwrap_or_default()
    }

    /// Enregistre un téléchargement terminé dans l'historique persistant.
    /// Sans date de complétion, le torrent est ignoré.
    pub async fn record_completion(&self, torrent: &Torrent) {
        let Some(entry) = HistoryEntry::from_torrent(torrent) else {
            return;
        };
        let path = self.db_path.clone();
        let _ = tokio::task::spawn_blocking(move || {
            crate::storage::insert_history(&path, &[entry]);
        })
        .await;
    }

    /// Téléchargements terminés depuis `since` (plus récents d'abord, liste
    /// plafonnée), totaux globaux et totaux exacts de la période.
    pub async fn history(&self, since: i64) -> (Vec<HistoryEntry>, HistoryTotals, HistoryPeriod) {
        let path = self.db_path.clone();
        tokio::task::spawn_blocking(move || crate::storage::load_history(&path, since))
            .await
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests;
