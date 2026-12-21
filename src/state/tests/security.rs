use super::*;
use crate::config::Config;
use crate::test_support::TempDir;

async fn make_state(dir: &TempDir) -> AppState {
    let mut cfg = Config::default();
    cfg.default_save_path = dir.child("dl").to_string_lossy().to_string();
    AppState::new(
        dir.path.clone(),
        dir.child("config.json"),
        dir.child("torrents.json"),
        cfg,
        reqwest::Client::new(),
        "http://127.0.0.1:1".into(),
    )
    .await
}

#[tokio::test]
async fn logs_are_sanitized_truncated_and_state_file_is_private() {
    let dir = TempDir::new();
    let state = make_state(&dir).await;
    let nasty = format!("ligne1\nligne2\r\x1b[31m{}", "a".repeat(3000));
    state.log("WARN", nasty);
    let msg = state.logs.lock().unwrap().back().unwrap().message.clone();
    assert!(!msg.contains('\n'));
    assert!(!msg.contains('\r'));
    assert!(!msg.contains('\x1b'));
    assert!(msg.starts_with("ligne1 ligne2 "));
    assert!(msg.ends_with('…'));
    assert!(msg.chars().count() <= 2001);

    state
        .torrents
        .insert(crate::model::Torrent {
            hash: "f".repeat(40),
            ..Default::default()
        })
        .await;
    let state_path = dir.child("torrents.json");
    assert!(state_path.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&state_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}
