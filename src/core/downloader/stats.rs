//! Transfer telemetry: per-item speed and ETA, and batch totals.

use std::collections::HashMap;

use tokio::time::Instant;

use crate::core::models::DownloadStatus;

/// Weight of the newest sample in the smoothed speed.
const SPEED_SMOOTHING: f64 = 0.3;

/// Totals across the whole queue, published on a `watch` channel.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BatchStats {
    pub total: usize,
    pub queued: usize,
    pub downloading: usize,
    pub paused: usize,
    pub completed: usize,
    pub failed: usize,
    pub cancelled: usize,
    /// Bytes on disk for unfinished items plus the size of finished ones.
    pub bytes_done: u64,
    /// Sum of the known sizes. Items of unknown size are not counted.
    pub bytes_total: u64,
    /// Combined speed of running downloads.
    pub bytes_per_sec: f64,
    /// Time left for the known remaining bytes at the current speed.
    pub eta_secs: Option<f64>,
}

impl BatchStats {
    /// Finished items (completed, failed or cancelled) over all items, 0–1.
    pub fn progress(&self) -> f64 {
        if self.total == 0 {
            return 0.0;
        }
        let finished = self.completed + self.failed + self.cancelled;
        finished as f64 / self.total as f64
    }
}

/// Speed and ETA of one item.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rate {
    pub bytes_per_sec: f64,
    pub eta_secs: Option<f64>,
}

#[derive(Debug, Clone)]
struct ItemStat {
    status: DownloadStatus,
    bytes_done: u64,
    total: Option<u64>,
    speed: f64,
    last_sample: Option<(Instant, u64)>,
}

/// Running state of every queue item the manager knows about.
#[derive(Debug, Default)]
pub(crate) struct StatsTracker {
    items: HashMap<i64, ItemStat>,
}

impl StatsTracker {
    /// Adds or refreshes an item.
    pub fn track(&mut self, id: i64, status: DownloadStatus, bytes_done: u64, total: Option<u64>) {
        self.items.insert(
            id,
            ItemStat {
                status,
                bytes_done,
                total,
                speed: 0.0,
                last_sample: None,
            },
        );
    }

    pub fn set_status(&mut self, id: i64, status: DownloadStatus) {
        if let Some(item) = self.items.get_mut(&id) {
            item.status = status;
            if status != DownloadStatus::Downloading {
                item.speed = 0.0;
                item.last_sample = None;
            }
        }
    }

    pub fn remove(&mut self, id: i64) {
        self.items.remove(&id);
    }

    /// Records progress and returns the item's smoothed speed and ETA.
    pub fn progress(&mut self, id: i64, bytes_done: u64, total: Option<u64>, now: Instant) -> Rate {
        let Some(item) = self.items.get_mut(&id) else {
            return Rate::default();
        };
        if let Some((at, bytes)) = item.last_sample {
            let dt = now.duration_since(at).as_secs_f64();
            if dt > 0.0 && bytes_done >= bytes {
                let sample = (bytes_done - bytes) as f64 / dt;
                item.speed = if item.speed == 0.0 {
                    sample
                } else {
                    SPEED_SMOOTHING * sample + (1.0 - SPEED_SMOOTHING) * item.speed
                };
            }
        }
        item.last_sample = Some((now, bytes_done));
        item.bytes_done = bytes_done;
        item.total = total.or(item.total);
        Rate {
            bytes_per_sec: item.speed,
            eta_secs: eta(item.total, item.bytes_done, item.speed),
        }
    }

    pub fn snapshot(&self) -> BatchStats {
        let mut stats = BatchStats {
            total: self.items.len(),
            ..BatchStats::default()
        };
        let mut remaining = 0u64;
        for item in self.items.values() {
            match item.status {
                DownloadStatus::Queued => stats.queued += 1,
                DownloadStatus::Downloading => stats.downloading += 1,
                DownloadStatus::Paused => stats.paused += 1,
                DownloadStatus::Completed => stats.completed += 1,
                DownloadStatus::Failed => stats.failed += 1,
                DownloadStatus::Cancelled => stats.cancelled += 1,
            }
            if item.status == DownloadStatus::Cancelled {
                continue;
            }
            stats.bytes_done += item.bytes_done;
            stats.bytes_per_sec += item.speed;
            if let Some(total) = item.total {
                stats.bytes_total += total;
                if !item.status.is_finished() {
                    remaining += total.saturating_sub(item.bytes_done);
                }
            }
        }
        stats.eta_secs =
            (stats.bytes_per_sec > 0.0).then(|| remaining as f64 / stats.bytes_per_sec);
        stats
    }
}

fn eta(total: Option<u64>, done: u64, speed: f64) -> Option<f64> {
    let total = total?;
    (speed > 0.0).then(|| total.saturating_sub(done) as f64 / speed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn speed_eta_and_totals() {
        let mut tracker = StatsTracker::default();
        let t0 = Instant::now();
        tracker.track(1, DownloadStatus::Downloading, 0, Some(1000));
        tracker.track(2, DownloadStatus::Completed, 500, Some(500));
        tracker.track(3, DownloadStatus::Queued, 0, None);

        assert_eq!(tracker.progress(1, 0, Some(1000), t0), Rate::default());
        let rate = tracker.progress(1, 100, None, t0 + Duration::from_secs(1));
        assert!((rate.bytes_per_sec - 100.0).abs() < 1e-9);
        assert!((rate.eta_secs.unwrap() - 9.0).abs() < 1e-9);

        // Smoothed: 0.3 * 300 + 0.7 * 100 = 160.
        let rate = tracker.progress(1, 400, None, t0 + Duration::from_secs(2));
        assert!((rate.bytes_per_sec - 160.0).abs() < 1e-9);

        let stats = tracker.snapshot();
        assert_eq!(
            (
                stats.total,
                stats.downloading,
                stats.completed,
                stats.queued
            ),
            (3, 1, 1, 1)
        );
        assert_eq!((stats.bytes_done, stats.bytes_total), (900, 1500));
        assert!((stats.eta_secs.unwrap() - 600.0 / 160.0).abs() < 1e-9);
        assert!((stats.progress() - 1.0 / 3.0).abs() < 1e-9);

        tracker.set_status(1, DownloadStatus::Paused);
        assert_eq!(tracker.snapshot().bytes_per_sec, 0.0);
        tracker.remove(2);
        assert_eq!(tracker.snapshot().total, 2);
    }
}
