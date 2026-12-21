use super::*;
use crate::model::TorrentFile;
use crate::test_support::TempDir;

fn stats(dir: &TempDir) -> StatsHistory {
    let path = dir.child("data.sqlite");
    crate::storage::init(&path);
    StatsHistory::new(path)
}

fn torrent(hash: &str, state: TorrentState) -> Torrent {
    let mut t = Torrent::default();
    t.hash = hash.into();
    t.name = format!("t-{hash}");
    t.state = state;
    t
}

#[test]
fn sample_counts_aggregate_states() {
    let mut dl = torrent("a", TorrentState::Downloading);
    dl.dlspeed = 100;
    dl.downloaded = 10;
    let mut done = torrent("b", TorrentState::Completed);
    done.downloaded = 5;
    let ts = [
        dl,
        done,
        torrent("c", TorrentState::Fetching),
        torrent("d", TorrentState::Queued),
        torrent("e", TorrentState::Error),
        torrent("f", TorrentState::Paused),
    ];
    let c = SampleCounts::from_torrents(&ts);
    assert_eq!(
        c,
        SampleCounts {
            speed: 100,
            downloaded: 15,
            active: 2,
            total: 6,
            completed: 1,
            downloading: 1,
            fetching: 1,
            queued: 1,
            errors: 1,
            paused: 1,
        }
    );
}

#[tokio::test]
async fn completions_are_recorded_once_and_totalled() {
    let dir = TempDir::new();
    let stats = stats(&dir);

    let mut done = torrent(&"a".repeat(40), TorrentState::Completed);
    done.category = "tv".into();
    done.total_size = 4096;
    done.completion_on = Some(now() - 60);
    done.files = vec![
        TorrentFile {
            selected: true,
            ..Default::default()
        },
        TorrentFile::default(),
    ];
    stats.record_completion(&done).await;
    // Idempotent : la même complétion n'est comptée qu'une fois.
    stats.record_completion(&done).await;
    // Sans date de complétion : ignoré.
    stats
        .record_completion(&torrent("x", TorrentState::Downloading))
        .await;

    let (items, totals, period) = stats.history(now() - 3600).await;
    assert_eq!(items.len(), 1);
    assert_eq!(period.count, 1);
    assert_eq!(period.bytes, 4096);
    assert!(!period.truncated);
    assert_eq!(items[0].category, "tv");
    assert_eq!(items[0].size, 4096, "repli sur total_size");
    assert_eq!(items[0].files, 1);
    assert_eq!(totals.count, 1);
    assert_eq!(totals.bytes, 4096);

    // Hors fenêtre : absent de la liste mais compté dans les totaux.
    let (items, totals, period) = stats.history(now() + 10).await;
    assert!(items.is_empty());
    assert_eq!(totals.count, 1);
    assert_eq!(period.count, 0);
}

#[tokio::test]
async fn backfill_only_keeps_completed_torrents() {
    let dir = TempDir::new();
    let stats = stats(&dir);
    let mut done = torrent("a", TorrentState::Completed);
    done.completion_on = Some(now() - 10);
    let mut running = torrent("b", TorrentState::Downloading);
    running.completion_on = Some(now() - 10);
    stats.backfill_history([&done, &running]);
    stats.backfill_history([&done]);
    let (items, totals, _) = stats.history(0).await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].hash, "a");
    assert_eq!(totals.count, 1);
}

#[tokio::test]
async fn samples_are_recorded_and_bucketed() {
    let dir = TempDir::new();
    let stats = stats(&dir);
    let mut dl = torrent("a", TorrentState::Downloading);
    dl.dlspeed = 500;
    stats
        .record_sample(SampleCounts::from_torrents([&dl]))
        .await;
    let samples = stats.samples(now() - 60, 0).await;
    assert_eq!(samples.len(), 1);
    assert_eq!(samples[0].speed, 500);
    assert_eq!(samples[0].speed_max, 500);
    assert_eq!(samples[0].active, 1);
    assert_eq!(samples[0].downloading, 1);
    assert!(stats.samples(now() + 60, 10).await.is_empty());
}
