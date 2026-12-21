use super::*;
use crate::model::{FileStatus, Torrent, TorrentState};
use crate::test_support::{MockAd, TempDir};

fn test_config() -> Config {
    let mut c = Config::default();
    c.alldebrid_token = "test-token".to_string();
    c
}

async fn make_state(dir: &TempDir, cfg: Config, base: &str) -> AppState {
    let http = reqwest::Client::builder()
        .user_agent("state-test")
        .build()
        .unwrap();
    AppState::new(
        dir.path.clone(),
        dir.child("config.json"),
        dir.child("torrents.json"),
        cfg,
        http,
        base.to_string(),
    )
    .await
}

#[tokio::test]
async fn new_loads_persisted_torrents_and_normalizes_running_states() {
    let dir = TempDir::new();
    let mut t1 = Torrent::default();
    t1.uid = String::new();
    t1.hash = "a".repeat(40);
    t1.name = "downloading".into();
    t1.state = TorrentState::Downloading;
    t1.dlspeed = 1234;
    t1.files = vec![crate::model::TorrentFile {
        name: "f.mkv".into(),
        rel_path: "f.mkv".into(),
        status: FileStatus::Downloading,
        ..Default::default()
    }];
    t1.paused = false;

    let mut t2 = Torrent::default();
    t2.uid = "uid-2".into();
    t2.hash = "b".repeat(40);
    t2.state = TorrentState::Downloading;
    t2.paused = true;

    let mut t3 = Torrent::default();
    t3.uid = "uid-3".into();
    t3.hash = "c".repeat(40);
    t3.state = TorrentState::Completed;

    let mut t4 = Torrent::default();
    t4.uid = "uid-4".into();
    t4.hash = String::new();
    t4.state = TorrentState::Queued;

    let raw = serde_json::json!({"torrents": [t1, t2, t3, t4]});
    std::fs::write(
        dir.child("torrents.json"),
        serde_json::to_vec(&raw).unwrap(),
    )
    .unwrap();

    let state = make_state(&dir, test_config(), "http://127.0.0.1:1").await;
    assert_eq!(state.torrents.list().await.len(), 3);

    let a = state.torrents.get(&"a".repeat(40)).await.unwrap();
    assert_eq!(a.state, TorrentState::Queued);
    assert_eq!(a.dlspeed, 0);
    assert!(!a.uid.is_empty());
    assert_eq!(a.files[0].status, FileStatus::Pending);

    let b = state.torrents.get(&"b".repeat(40)).await.unwrap();
    assert_eq!(b.state, TorrentState::Paused);
    assert_eq!(b.uid, "uid-2");

    let c = state.torrents.get(&"c".repeat(40)).await.unwrap();
    assert_eq!(c.state, TorrentState::Completed);
}

#[tokio::test]
async fn new_ignores_invalid_state_file() {
    let dir = TempDir::new();
    std::fs::write(dir.child("torrents.json"), b"not json").unwrap();
    let state = make_state(&dir, test_config(), "http://127.0.0.1:1").await;
    assert!(state.torrents.list().await.is_empty());
}

#[tokio::test]
async fn save_and_reload_roundtrip() {
    let dir = TempDir::new();
    let state = make_state(&dir, test_config(), "http://127.0.0.1:1").await;
    let mut t = Torrent::default();
    t.uid = "uid-save".into();
    t.hash = "d".repeat(40);
    t.name = "saved".into();
    t.state = TorrentState::Downloading;
    t.size = 100;
    t.downloaded = 50;
    state.torrents.insert(t).await;

    assert!(dir.child("torrents.json").exists());
    assert!(!dir.child("torrents.json.tmp").exists());

    let raw = std::fs::read_to_string(dir.child("torrents.json")).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v["torrents"].as_array().unwrap().len(), 1);

    let reloaded = make_state(&dir, test_config(), "http://127.0.0.1:1").await;
    let t = reloaded.torrents.get(&"d".repeat(40)).await.unwrap();
    assert_eq!(t.name, "saved");
    assert_eq!(t.state, TorrentState::Queued);
    assert_eq!(t.downloaded, 50);
}

#[tokio::test]
async fn logs_are_capped_and_ad_errors_are_deduplicated() {
    let dir = TempDir::new();
    let state = make_state(&dir, test_config(), "http://127.0.0.1:1").await;
    for i in 0..510 {
        state.log("INFO", format!("message {i}"));
    }
    {
        let logs = state.logs.lock().unwrap();
        assert_eq!(logs.len(), 500);
        assert_eq!(logs.front().unwrap().message, "message 10");
        assert_eq!(logs.back().unwrap().message, "message 509");
    }

    state.log_once_ad_error("même erreur");
    state.log_once_ad_error("même erreur");
    state.log_once_ad_error("autre erreur");
    let errs: Vec<String> = state
        .logs
        .lock()
        .unwrap()
        .iter()
        .filter(|l| l.level == "WARN")
        .map(|l| l.message.clone())
        .collect();
    assert_eq!(errs.len(), 2);
    assert!(errs[0].contains("même erreur"));
    assert!(errs[1].contains("autre erreur"));

    state.ad_account.clear_error();
    state.log_once_ad_error("même erreur");
    let warns = state
        .logs
        .lock()
        .unwrap()
        .iter()
        .filter(|l| l.level == "WARN")
        .count();
    assert_eq!(warns, 3);
}

#[tokio::test]
async fn logs_survive_restart_from_sqlite() {
    let dir = TempDir::new();
    let state = make_state(&dir, test_config(), "http://127.0.0.1:1").await;
    state.log("INFO", "entrée conservée");
    state.log("ERROR", "erreur conservée");
    // L'écriture est asynchrone (thread dédié) : attendre qu'elle soit faite.
    assert!(state.flush_logs(std::time::Duration::from_secs(5)));

    let reloaded = make_state(&dir, test_config(), "http://127.0.0.1:1").await;
    let logs: Vec<LogEntry> = reloaded.logs.lock().unwrap().iter().cloned().collect();
    assert_eq!(logs.len(), 2);
    assert_eq!(logs[0].message, "entrée conservée");
    assert_eq!(logs[0].level, "INFO");
    assert_eq!(logs[1].message, "erreur conservée");
    assert_eq!(logs[1].level, "ERROR");
    assert!(dir.child("data.sqlite").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn alldebrid_helper_uses_injected_base_url() {
    let mock = MockAd::start().await;
    let dir = TempDir::new();
    let mut cfg = test_config();
    cfg.default_save_path = dir.child("dl").to_string_lossy().to_string();
    let state = make_state(&dir, cfg, &mock.base).await;
    let user = state.alldebrid("test-token").user().await.unwrap();
    assert_eq!(user.username, "mockuser");
    assert!(user.is_premium);
    assert_eq!(mock.with_inner(|s| s.user_calls), 1);
}

mod security;
