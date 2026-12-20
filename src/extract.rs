use std::path::{Path, PathBuf};
use tokio::process::Command;
use uuid::Uuid;

const ARCHIVE_EXTENSIONS: &[&str] = &["rar", "zip", "7z", "tar", "gz", "tgz", "bz2", "xz"];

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

async fn run_extractor(archive: &Path, staging: &Path) -> Result<(), String> {
    let commands = [
        ("unar", vec!["-q", "-f", "-o"]),
        ("unrar", vec!["x", "-o+", "-y"]),
        ("7z", vec!["x", "-y"]),
        ("bsdtar", vec!["-xf"]),
    ];
    let mut failures = Vec::new();
    for (command, args) in commands {
        let mut cmd = Command::new(command);
        match command {
            "unar" => {
                cmd.args(args).arg(staging).arg(archive);
            }
            "unrar" => {
                cmd.args(args)
                    .arg(archive)
                    .arg(format!("{}/", staging.display()));
            }
            "7z" => {
                cmd.args(args)
                    .arg(format!("-o{}", staging.display()))
                    .arg(archive);
            }
            _ => {
                cmd.args(args).arg(archive).arg("-C").arg(staging);
            }
        }
        match cmd.output().await {
            Ok(output) if output.status.success() => return Ok(()),
            Ok(output) => failures.push(format!(
                "{command}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                failures.push(format!("{command}: commande absente"));
            }
            Err(error) => failures.push(format!("{command}: {error}")),
        }
    }
    Err(format!(
        "Extraction impossible (unar/unrar/7z/bsdtar) : {}",
        failures.join("; ")
    ))
}

fn unique_path(base: &Path, name: &str) -> PathBuf {
    let candidate = base.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(name);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    for index in 1.. {
        let filename = if ext.is_empty() {
            format!("{stem} ({index})")
        } else {
            format!("{stem} ({index}).{ext}")
        };
        let candidate = base.join(filename);
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!()
}

pub async fn extract_archives(
    base_dir: &Path,
    archives: &[PathBuf],
    extensions: &[String],
) -> Result<Vec<ExtractedFile>, String> {
    let mut extracted = Vec::new();
    for archive in archives {
        let staging = base_dir.join(format!(".ad-extract-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(&staging)
            .await
            .map_err(|e| format!("Création du staging impossible : {e}"))?;
        let result = async {
            run_extractor(archive, &staging).await?;
            let mut candidates = Vec::new();
            collect_files(&staging, &mut candidates).await?;
            let candidates: Vec<_> = candidates
                .into_iter()
                .filter(|path| is_allowed(path, extensions))
                .collect();
            if candidates.is_empty() {
                return Err(format!(
                    "Aucun fichier autorisé trouvé dans {}",
                    archive.display()
                ));
            }
            for source in candidates {
                let name = source
                    .file_name()
                    .and_then(|name| name.to_str())
                    .ok_or_else(|| "Nom de fichier extrait invalide".to_string())?;
                let destination = unique_path(base_dir, name);
                let size = tokio::fs::metadata(&source)
                    .await
                    .map_err(|e| format!("Taille du fichier extrait impossible : {e}"))?
                    .len();
                tokio::fs::rename(&source, &destination)
                    .await
                    .map_err(|e| format!("Déplacement de l'extrait impossible : {e}"))?;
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
        tokio::fs::remove_file(archive)
            .await
            .map_err(|e| format!("Suppression de l'archive impossible : {e}"))?;
    }
    Ok(extracted)
}
