//! Extraction des archives téléchargées.
//!
//! Chaque archive est extraite dans un dossier de staging caché propre au
//! torrent (`.ad-extract-<uid>-<uuid>`), puis les fichiers autorisés sont
//! déplacés dans le sous-dossier dédié au job. Garanties :
//! - extracteurs sûrs en premier (`bsdtar`, `7z`, puis `unar`, `unrar`, `tar`) ;
//!   seuls les fichiers réguliers (pas les liens symboliques) sont conservés ;
//! - taille extraite bornée (4 × la taille des archives + 64 Mio, et au plus
//!   l'espace disque libre) : un extracteur qui dépasse est tué ;
//! - annulation (pause/suppression) vérifiée avant/après chaque archive et
//!   pendant l'extraction (l'extracteur est tué) ; en cas d'annulation ou
//!   d'échec, les fichiers déjà déplacés pendant cette exécution sont retirés ;
//! - idempotence : une nouvelle exécution écrase les extraits d'une exécution
//!   interrompue au lieu de créer des doublons `nom (1).ext` ; les archives ne
//!   sont pas supprimées ici (l'appelant le fait après avoir persisté l'état).

use crate::downloader::{CANCELLED_ERR, uid_tag};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const ARCHIVE_EXTENSIONS: &[&str] = &["rar", "zip", "7z", "tar", "gz", "tgz", "bz2", "xz"];

/// Rapport maximal taille extraite / taille des archives.
const MAX_EXPANSION_RATIO: u64 = 4;
/// Marge fixe ajoutée à la limite (petites archives très compressées).
const EXPANSION_SLACK: u64 = 64 * 1024 * 1024;

#[cfg(test)]
const SIZE_CHECK_INTERVAL: Duration = Duration::from_millis(20);
#[cfg(not(test))]
const SIZE_CHECK_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Debug)]
pub struct ExtractedFile {
    pub path: PathBuf,
    pub size: u64,
}

pub fn is_archive(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ARCHIVE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

fn is_allowed(path: &Path, extensions: &[String]) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| {
            extensions
                .iter()
                .any(|allowed| allowed == &ext.to_ascii_lowercase())
        })
        .unwrap_or(false)
}

/// Préfixe des dossiers de staging d'un torrent.
pub fn staging_prefix(uid: &str) -> String {
    format!(".ad-extract-{}-", uid_tag(uid))
}

/// Supprime les dossiers de staging laissés par une extraction interrompue
/// (arrêt du serveur, plantage) de ce torrent dans `base_dir`.
pub async fn remove_stale_staging(base_dir: &Path, uid: &str) {
    let prefix = staging_prefix(uid);
    let Ok(mut entries) = tokio::fs::read_dir(base_dir).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let is_ours = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(&prefix));
        let is_dir = entry
            .file_type()
            .await
            .map(|t| t.is_dir() && !t.is_symlink())
            .unwrap_or(false);
        if is_ours && is_dir {
            let _ = tokio::fs::remove_dir_all(entry.path()).await;
        }
    }
}

/// Nom du sous-dossier d'extraction d'un job : nom du torrent assaini, sans
/// ses extensions d'archive (`Jeu.tar.gz` → `Jeu`).
pub fn job_dir_name(torrent_name: &str, uid: &str) -> String {
    let mut name = torrent_name.trim().to_string();
    while let Some((stem, ext)) = name.rsplit_once('.') {
        if stem.is_empty() || !ARCHIVE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()) {
            break;
        }
        name = stem.to_string();
    }
    let clean = crate::config::sanitize_component(&name);
    if clean == "_" {
        format!("extraction-{}", uid_tag(uid))
    } else {
        clean
    }
}

/// Taille maximale autorisée pour l'ensemble des extraits d'un job.
pub fn extraction_limit(archives_size: u64, available: Option<u64>) -> u64 {
    let ratio = archives_size
        .saturating_mul(MAX_EXPANSION_RATIO)
        .saturating_add(EXPANSION_SLACK);
    match available {
        Some(free) => ratio.min(free),
        None => ratio,
    }
}

async fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let mut pending = vec![dir.to_path_buf()];
    while let Some(current) = pending.pop() {
        let mut entries = tokio::fs::read_dir(&current)
            .await
            .map_err(|e| format!("Lecture du staging impossible : {e}"))?;
        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|e| format!("Lecture du staging impossible : {e}"))?
        {
            let path = entry.path();
            let metadata = tokio::fs::symlink_metadata(&path)
                .await
                .map_err(|e| format!("Inspection de {} impossible : {e}", path.display()))?;
            if metadata.file_type().is_symlink() {
                continue;
            }
            if metadata.is_dir() {
                pending.push(path);
            } else if metadata.is_file() {
                out.push(path);
            }
        }
    }
    Ok(())
}

/// Taille totale des fichiers réguliers sous `dir` (liens ignorés).
fn dir_size_blocking(dir: &Path) -> u64 {
    let mut total = 0u64;
    let mut pending = vec![dir.to_path_buf()];
    while let Some(current) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.is_dir() {
                pending.push(entry.path());
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

async fn dir_size(dir: &Path) -> u64 {
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || dir_size_blocking(&dir))
        .await
        .unwrap_or(0)
}

/// Programme d'extraction et construction de sa ligne de commande.
#[derive(Clone, Copy)]
struct Extractor {
    program: &'static str,
    args: fn(&mut Command, &Path, &Path),
}

/// Ordre de préférence : `bsdtar` (refuse `..`, chemins absolus et écriture à
/// travers un lien par défaut) et `7z` d'abord ; `unar`/`unrar` pour les RAR
/// que les premiers ne savent pas lire ; GNU `tar` en dernier recours (il
/// ignore lui aussi les membres contenant `..`).
const EXTRACTORS: &[Extractor] = &[
    Extractor {
        program: "bsdtar",
        args: |cmd, archive, staging| {
            cmd.arg("-x")
                .arg("--no-same-owner")
                .arg("-f")
                .arg(archive)
                .arg("-C")
                .arg(staging);
        },
    },
    Extractor {
        program: "7z",
        args: |cmd, archive, staging| {
            cmd.args(["x", "-y", "-bd"])
                .arg(format!("-o{}", staging.display()))
                .arg("--")
                .arg(archive);
        },
    },
    Extractor {
        program: "unar",
        args: |cmd, archive, staging| {
            cmd.args(["-q", "-f", "-o"]).arg(staging).arg(archive);
        },
    },
    Extractor {
        program: "unrar",
        args: |cmd, archive, staging| {
            cmd.args(["x", "-o+", "-y"])
                .arg(archive)
                .arg(format!("{}/", staging.display()));
        },
    },
    Extractor {
        program: "tar",
        args: |cmd, archive, staging| {
            cmd.arg("-x")
                .arg("--no-same-owner")
                .arg("-f")
                .arg(archive)
                .arg("-C")
                .arg(staging);
        },
    },
];

/// En test : un faux extracteur placé en tête simule une extraction longue
/// pour les archives `*.slowtest.tar` et laisse la main aux vrais sinon.
#[cfg(test)]
fn extractors() -> Vec<Extractor> {
    let mut list = vec![Extractor {
        program: "sh",
        args: |cmd, archive, _staging| {
            cmd.arg("-c")
                .arg("case \"$1\" in *.slowtest.tar) sleep 30; exit 0;; esac; exit 1")
                .arg("sh")
                .arg(archive);
        },
    }];
    list.extend_from_slice(EXTRACTORS);
    list
}

#[cfg(not(test))]
fn extractors() -> Vec<Extractor> {
    EXTRACTORS.to_vec()
}

/// Résultat d'une tentative avec un extracteur.
enum Attempt {
    Done,
    /// Échec de cet extracteur : on essaie le suivant.
    Failed(String),
    /// Arrêt définitif (annulation, limite de taille dépassée).
    Abort(String),
}

async fn run_one(
    extractor: &Extractor,
    archive: &Path,
    staging: &Path,
    limit: u64,
    cancel: &CancellationToken,
) -> Attempt {
    let mut cmd = Command::new(extractor.program);
    (extractor.args)(&mut cmd, archive, staging);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Attempt::Failed(format!("{}: commande absente", extractor.program));
        }
        Err(e) => return Attempt::Failed(format!("{}: {e}", extractor.program)),
    };
    // Lecture de stderr en parallèle (un tuyau plein bloquerait l'extracteur).
    let stderr_task = child.stderr.take().map(|mut stderr| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = stderr.read_to_end(&mut buf).await;
            buf
        })
    });
    let mut ticker = tokio::time::interval(SIZE_CHECK_INTERVAL);
    let status = loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = child.kill().await;
                return Attempt::Abort(CANCELLED_ERR.to_string());
            }
            status = child.wait() => break status,
            _ = ticker.tick() => {
                if dir_size(staging).await > limit {
                    let _ = child.kill().await;
                    return Attempt::Abort(format!(
                        "Extraction interrompue : le contenu de {} dépasse la taille maximale autorisée ({limit} octets)",
                        archive.display()
                    ));
                }
            }
        }
    };
    let stderr = match stderr_task {
        Some(task) => task.await.unwrap_or_default(),
        None => Vec::new(),
    };
    match status {
        Ok(status) if status.success() => {
            // Contrôle final : l'extracteur a pu finir entre deux mesures.
            if dir_size(staging).await > limit {
                return Attempt::Abort(format!(
                    "Extraction interrompue : le contenu de {} dépasse la taille maximale autorisée ({limit} octets)",
                    archive.display()
                ));
            }
            Attempt::Done
        }
        Ok(_) => {
            let mut msg = String::from_utf8_lossy(&stderr).trim().to_string();
            crate::config::truncate_on_char_boundary(&mut msg, 300);
            Attempt::Failed(format!("{}: {msg}", extractor.program))
        }
        Err(e) => Attempt::Failed(format!("{}: {e}", extractor.program)),
    }
}

async fn run_extractor(
    archive: &Path,
    staging: &Path,
    limit: u64,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let mut failures = Vec::new();
    for extractor in extractors() {
        match run_one(&extractor, archive, staging, limit, cancel).await {
            Attempt::Done => return Ok(()),
            Attempt::Abort(e) => return Err(e),
            Attempt::Failed(e) => {
                failures.push(e);
                // Repartir d'un staging vide pour l'extracteur suivant.
                let _ = tokio::fs::remove_dir_all(staging).await;
                tokio::fs::create_dir_all(staging)
                    .await
                    .map_err(|e| format!("Création du staging impossible : {e}"))?;
            }
        }
    }
    Err(format!(
        "Extraction impossible (bsdtar/7z/unar/unrar/tar) : {}",
        failures.join("; ")
    ))
}

/// Chemin de destination d'un extrait : le nom d'origine, sauf s'il a déjà
/// été produit pendant cette exécution (deux archives contenant le même nom),
/// auquel cas `nom (n).ext`. Un fichier présent d'une exécution précédente est
/// écrasé (idempotence après interruption).
fn destination_for(job_dir: &Path, name: &str, produced: &HashSet<PathBuf>) -> PathBuf {
    let candidate = job_dir.join(name);
    if !produced.contains(&candidate) {
        return candidate;
    }
    let path = Path::new(name);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    let mut index = 1u32;
    loop {
        let filename = if ext.is_empty() {
            format!("{stem} ({index})")
        } else {
            format!("{stem} ({index}).{ext}")
        };
        let candidate = job_dir.join(filename);
        if !produced.contains(&candidate) {
            return candidate;
        }
        index += 1;
    }
}

/// Paramètres d'une extraction.
pub struct ExtractJob<'a> {
    /// Dossier où sont créés les stagings (racine du torrent).
    pub base_dir: &'a Path,
    /// Sous-dossier dédié au job, destination des extraits.
    pub job_dir: &'a Path,
    pub archives: &'a [PathBuf],
    pub extensions: &'a [String],
    pub uid: &'a str,
    pub cancel: &'a CancellationToken,
}

/// Extrait les archives du job. Renvoie `CANCELLED_ERR` si le job a été
/// annulé ; dans ce cas comme en cas d'échec, rien de ce qui a été déplacé
/// pendant cette exécution n'est laissé dans `job_dir`.
pub async fn extract_archives(job: ExtractJob<'_>) -> Result<Vec<ExtractedFile>, String> {
    let mut archives_size = 0u64;
    for archive in job.archives {
        archives_size = archives_size.saturating_add(
            tokio::fs::metadata(archive)
                .await
                .map(|m| m.len())
                .unwrap_or(0),
        );
    }
    let available = fs4::available_space(job.base_dir).ok();
    let limit = extraction_limit(archives_size, available);

    let mut extracted: Vec<ExtractedFile> = Vec::new();
    let mut produced: HashSet<PathBuf> = HashSet::new();
    let result = extract_all(&job, limit, &mut extracted, &mut produced).await;
    if let Err(e) = result {
        for file in &extracted {
            let _ = tokio::fs::remove_file(&file.path).await;
        }
        // Retiré seulement s'il est vide (fichiers étrangers préservés).
        let _ = tokio::fs::remove_dir(job.job_dir).await;
        return Err(e);
    }
    Ok(extracted)
}

async fn extract_all(
    job: &ExtractJob<'_>,
    limit: u64,
    extracted: &mut Vec<ExtractedFile>,
    produced: &mut HashSet<PathBuf>,
) -> Result<(), String> {
    let mut used = 0u64;
    for archive in job.archives {
        if job.cancel.is_cancelled() {
            return Err(CANCELLED_ERR.to_string());
        }
        let staging = job
            .base_dir
            .join(format!("{}{}", staging_prefix(job.uid), Uuid::new_v4()));
        tokio::fs::create_dir_all(&staging)
            .await
            .map_err(|e| format!("Création du staging impossible : {e}"))?;
        let result = async {
            run_extractor(archive, &staging, limit.saturating_sub(used), job.cancel).await?;
            let mut candidates = Vec::new();
            collect_files(&staging, &mut candidates).await?;
            candidates.retain(|path| is_allowed(path, job.extensions));
            candidates.sort();
            if candidates.is_empty() {
                return Err(format!(
                    "Aucun fichier autorisé trouvé dans {}",
                    archive.display()
                ));
            }
            // Rien n'est déplacé si le job a été annulé pendant l'extraction.
            if job.cancel.is_cancelled() {
                return Err(CANCELLED_ERR.to_string());
            }
            tokio::fs::create_dir_all(job.job_dir)
                .await
                .map_err(|e| format!("Création du dossier d'extraction impossible : {e}"))?;
            for source in candidates {
                let name = source
                    .file_name()
                    .and_then(|name| name.to_str())
                    .ok_or_else(|| "Nom de fichier extrait invalide".to_string())?;
                let destination = destination_for(job.job_dir, name, produced);
                let size = tokio::fs::metadata(&source)
                    .await
                    .map_err(|e| format!("Taille du fichier extrait impossible : {e}"))?
                    .len();
                tokio::fs::rename(&source, &destination)
                    .await
                    .map_err(|e| format!("Déplacement de l'extrait impossible : {e}"))?;
                used = used.saturating_add(size);
                produced.insert(destination.clone());
                extracted.push(ExtractedFile {
                    path: destination,
                    size,
                });
            }
            Ok::<(), String>(())
        }
        .await;
        let _ = tokio::fs::remove_dir_all(&staging).await;
        result?;
    }
    if job.cancel.is_cancelled() {
        return Err(CANCELLED_ERR.to_string());
    }
    Ok(())
}

/// Supprime les archives une fois leur extraction persistée.
pub async fn remove_archives(archives: &[PathBuf]) -> Result<(), String> {
    for archive in archives {
        match tokio::fs::remove_file(archive).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("Suppression de l'archive impossible : {e}")),
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::test_support::TempDir;

    /// Crée une archive tar contenant `files` (chemins relatifs, contenu).
    pub(crate) fn make_tar(dir: &Path, archive: &Path, files: &[(&str, &[u8])]) {
        let src = dir.join(format!("src-{}", Uuid::new_v4()));
        for (rel, data) in files {
            let p = src.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, data).unwrap();
        }
        let status = std::process::Command::new("tar")
            .arg("-cf")
            .arg(archive)
            .arg("-C")
            .arg(&src)
            .arg(".")
            .status()
            .unwrap();
        assert!(status.success());
        std::fs::remove_dir_all(&src).unwrap();
    }

    #[test]
    fn job_dir_name_strips_archive_extensions() {
        assert_eq!(job_dir_name("Jeu.tar.gz", "abc"), "Jeu");
        assert_eq!(job_dir_name("Pack.v2.zip", "abc"), "Pack.v2");
        assert_eq!(job_dir_name("Film.mkv", "abc"), "Film.mkv");
        assert_eq!(job_dir_name("  ", "abcd-1234"), "extraction-abcd1234");
        assert_eq!(job_dir_name(".zip", "u"), ".zip");
    }

    #[test]
    fn extraction_limit_is_bounded_by_ratio_and_free_space() {
        assert_eq!(extraction_limit(100, None), 400 + EXPANSION_SLACK);
        assert_eq!(extraction_limit(100, Some(50)), 50);
        assert_eq!(extraction_limit(u64::MAX, None), u64::MAX);
    }

    #[tokio::test]
    async fn extracts_into_job_dir_and_is_idempotent() {
        let dir = TempDir::new();
        let base = dir.child("dl");
        std::fs::create_dir_all(&base).unwrap();
        let a1 = base.join("one.tar");
        let a2 = base.join("two.tar");
        make_tar(
            dir.path(),
            &a1,
            &[("game.nsp", b"AAAA"), ("readme.txt", b"x")],
        );
        make_tar(dir.path(), &a2, &[("sub/game.nsp", b"BBBBBB")]);
        let job_dir = base.join("Jeu");
        let cancel = CancellationToken::new();
        let archives = vec![a1.clone(), a2.clone()];
        let exts = vec!["nsp".to_string()];
        let run = || {
            extract_archives(ExtractJob {
                base_dir: &base,
                job_dir: &job_dir,
                archives: &archives,
                extensions: &exts,
                uid: "uid-1",
                cancel: &cancel,
            })
        };
        let first = run().await.unwrap();
        let names: Vec<_> = first
            .iter()
            .map(|f| f.path.strip_prefix(&job_dir).unwrap().to_path_buf())
            .collect();
        assert_eq!(
            names,
            vec![PathBuf::from("game.nsp"), PathBuf::from("game (1).nsp")]
        );
        // Les archives ne sont pas supprimées par l'extraction elle-même.
        assert!(a1.exists() && a2.exists());
        // Une deuxième exécution (reprise) écrase au lieu de dupliquer.
        let second = run().await.unwrap();
        assert_eq!(second.len(), 2);
        let mut entries: Vec<_> = std::fs::read_dir(&job_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        entries.sort();
        assert_eq!(entries, vec!["game (1).nsp", "game.nsp"]);
        // Aucun staging résiduel.
        let leftovers = std::fs::read_dir(&base)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".ad-extract-")
            })
            .count();
        assert_eq!(leftovers, 0);
        remove_archives(&archives).await.unwrap();
        assert!(!a1.exists());
    }

    #[tokio::test]
    async fn cancellation_kills_extractor_and_moves_nothing() {
        let dir = TempDir::new();
        let base = dir.child("dl");
        std::fs::create_dir_all(&base).unwrap();
        let archive = base.join("pack.slowtest.tar");
        make_tar(dir.path(), &archive, &[("game.nsp", b"AAAA")]);
        let job_dir = base.join("pack");
        let cancel = CancellationToken::new();
        let canceller = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            canceller.cancel();
        });
        let started = std::time::Instant::now();
        let err = extract_archives(ExtractJob {
            base_dir: &base,
            job_dir: &job_dir,
            archives: std::slice::from_ref(&archive),
            extensions: &["nsp".to_string()],
            uid: "uid-2",
            cancel: &cancel,
        })
        .await
        .unwrap_err();
        assert_eq!(err, CANCELLED_ERR);
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(!job_dir.exists());
        assert!(archive.exists());
    }

    #[tokio::test]
    async fn oversized_extraction_is_aborted() {
        let dir = TempDir::new();
        let staging = dir.child("staging");
        std::fs::create_dir_all(&staging).unwrap();
        let archive = dir.child("big.tar");
        make_tar(dir.path(), &archive, &[("big.nsp", &[0u8; 4096])]);
        let err = run_extractor(&archive, &staging, 100, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(err.contains("taille maximale"), "{err}");
    }

    #[tokio::test]
    async fn stale_staging_of_this_torrent_only_is_removed() {
        let dir = TempDir::new();
        let base = dir.path();
        let mine = base.join(format!("{}old", staging_prefix("uid-3")));
        let other = base.join(format!("{}old", staging_prefix("other")));
        std::fs::create_dir_all(mine.join("x")).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        remove_stale_staging(base, "uid-3").await;
        assert!(!mine.exists());
        assert!(other.exists());
    }
}
