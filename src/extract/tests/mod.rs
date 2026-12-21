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
