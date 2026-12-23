//! Download Queue tab: live table of queue items with progress and
//! per-item and global controls.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use booru_dl::core::config::{CONCURRENCY_RANGE, Config};
use booru_dl::core::downloader::{BatchStats, DownloadEvent};
use booru_dl::core::models::DownloadStatus;
use booru_dl::core::storage::QueueItem;
use eframe::egui::{self, Color32, RichText};

use crate::ui::app::BooruApp;
use crate::ui::backend::Command;

const ROW_HEIGHT: f32 = 26.0;
/// Shortest gap between two queue reloads.
const REFRESH_GAP: Duration = Duration::from_millis(400);

/// Which items the table shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Show {
    All,
    Active,
    Failed,
    Completed,
}

impl Show {
    const ALL: [Show; 4] = [Show::All, Show::Active, Show::Failed, Show::Completed];

    fn label(self) -> &'static str {
        match self {
            Show::All => "All",
            Show::Active => "Active",
            Show::Failed => "Failed",
            Show::Completed => "Completed",
        }
    }

    fn includes(self, status: DownloadStatus) -> bool {
        match self {
            Show::All => true,
            Show::Active => matches!(
                status,
                DownloadStatus::Queued | DownloadStatus::Downloading | DownloadStatus::Paused
            ),
            Show::Failed => matches!(status, DownloadStatus::Failed | DownloadStatus::Cancelled),
            Show::Completed => status == DownloadStatus::Completed,
        }
    }
}

pub struct QueueState {
    items: Vec<QueueItem>,
    index: HashMap<i64, usize>,
    speeds: HashMap<i64, f64>,
    pub stats: BatchStats,
    pub concurrency: usize,
    show: Show,
    /// Set when the item list changed and should be reloaded.
    refresh_due: Option<Instant>,
    last_refresh: Option<Instant>,
}

impl QueueState {
    pub fn new(config: &Config) -> Self {
        Self {
            items: Vec::new(),
            index: HashMap::new(),
            speeds: HashMap::new(),
            stats: BatchStats::default(),
            concurrency: config.concurrency,
            show: Show::All,
            refresh_due: None,
            last_refresh: None,
        }
    }

    pub fn set_items(&mut self, items: Vec<QueueItem>) {
        self.index = items
            .iter()
            .enumerate()
            .map(|(i, item)| (item.id, i))
            .collect();
        self.speeds.retain(|id, _| self.index.contains_key(id));
        self.items = items;
        self.last_refresh = Some(Instant::now());
    }

    fn item_mut(&mut self, id: i64) -> Option<&mut QueueItem> {
        let index = *self.index.get(&id)?;
        self.items.get_mut(index)
    }

    pub fn on_event(&mut self, event: DownloadEvent) {
        match event {
            DownloadEvent::Queued { .. } | DownloadEvent::Removed { .. } => {
                self.refresh_due.get_or_insert_with(Instant::now);
            }
            DownloadEvent::Status { id, status, error } => {
                if let Some(item) = self.item_mut(id) {
                    item.status = status;
                    if error.is_some() {
                        item.last_error = error;
                    }
                } else {
                    self.refresh_due.get_or_insert_with(Instant::now);
                }
                if status != DownloadStatus::Downloading {
                    self.speeds.remove(&id);
                }
            }
            DownloadEvent::Progress {
                id,
                bytes_done,
                total_bytes,
                rate,
            } => {
                if let Some(item) = self.item_mut(id) {
                    item.bytes_done = bytes_done;
                    if total_bytes.is_some() {
                        item.total_bytes = total_bytes;
                    }
                }
                self.speeds.insert(id, rate.bytes_per_sec);
            }
            DownloadEvent::Completed {
                id, path, bytes, ..
            } => {
                if let Some(item) = self.item_mut(id) {
                    item.status = DownloadStatus::Completed;
                    item.target_path = path;
                    item.bytes_done = bytes;
                    item.total_bytes = Some(bytes);
                }
                self.speeds.remove(&id);
            }
            DownloadEvent::ScanProgress { .. } => {}
        }
    }
}

pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn human_duration(secs: f64) -> String {
    let secs = secs.max(0.0).round() as u64;
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m {:02}s", secs / 60, secs % 60),
        _ => format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60),
    }
}

/// One-line summary for the status bar.
pub fn stats_line(stats: &BatchStats) -> String {
    if stats.total == 0 {
        return "Queue empty".to_owned();
    }
    let mut line = format!(
        "{} of {} done · {} active",
        stats.completed,
        stats.total,
        stats.downloading + stats.queued
    );
    if stats.failed > 0 {
        line.push_str(&format!(" · {} failed", stats.failed));
    }
    if stats.bytes_per_sec > 0.0 {
        line.push_str(&format!(" · {}/s", human_bytes(stats.bytes_per_sec as u64)));
    }
    if let Some(eta) = stats.eta_secs {
        line.push_str(&format!(" · ETA {}", human_duration(eta)));
    }
    line
}

/// A left-aligned table cell of a fixed width.
fn cell(ui: &mut egui::Ui, width: f32, height: f32, widget: impl egui::Widget) -> egui::Response {
    ui.allocate_ui_with_layout(
        egui::vec2(width, height),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_size(egui::vec2(width, height));
            ui.add(widget)
        },
    )
    .inner
}

fn status_badge(status: DownloadStatus) -> (&'static str, Color32) {
    match status {
        DownloadStatus::Queued => ("Queued", Color32::from_rgb(150, 150, 160)),
        DownloadStatus::Downloading => ("Downloading", Color32::from_rgb(90, 150, 220)),
        DownloadStatus::Paused => ("Paused", Color32::from_rgb(225, 180, 60)),
        DownloadStatus::Completed => ("Completed", Color32::from_rgb(90, 180, 110)),
        DownloadStatus::Failed => ("Failed", Color32::from_rgb(220, 80, 80)),
        DownloadStatus::Cancelled => ("Cancelled", Color32::from_rgb(130, 130, 130)),
    }
}

impl BooruApp {
    pub fn queue_tab(&mut self, ui: &mut egui::Ui) {
        let mut commands = Vec::new();
        self.queue_toolbar(ui, &mut commands);
        ui.separator();
        self.queue_table(ui, &mut commands);
        for command in commands {
            self.send(command);
        }
    }

    fn queue_toolbar(&mut self, ui: &mut egui::Ui, commands: &mut Vec<Command>) {
        let q = &mut self.queue;
        let progress = q.stats.progress() as f32;
        ui.horizontal(|ui| {
            ui.add(
                egui::ProgressBar::new(progress)
                    .desired_width(260.0)
                    .show_percentage(),
            );
            ui.label(stats_line(&q.stats));
            if q.stats.bytes_total > 0 {
                ui.label(
                    RichText::new(format!(
                        "{} / {}",
                        human_bytes(q.stats.bytes_done),
                        human_bytes(q.stats.bytes_total)
                    ))
                    .weak(),
                );
            }
        });
        ui.horizontal(|ui| {
            if ui.button("⏸ Pause all").clicked() {
                commands.push(Command::PauseAll);
            }
            if ui.button("▶ Resume all").clicked() {
                commands.push(Command::ResumeAll);
            }
            if ui.button("Clear completed").clicked() {
                commands.push(Command::ClearCompleted);
            }
            if ui
                .button("Scan library")
                .on_hover_text(
                    "Hash files already in the download folder so they are not downloaded again",
                )
                .clicked()
            {
                commands.push(Command::ScanLibrary);
            }
            ui.separator();
            ui.label("Parallel downloads");
            let slider = ui.add(egui::Slider::new(
                &mut q.concurrency,
                *CONCURRENCY_RANGE.start()..=*CONCURRENCY_RANGE.end(),
            ));
            if slider.changed() {
                commands.push(Command::SetConcurrency(q.concurrency));
            }
            ui.separator();
            for show in Show::ALL {
                ui.selectable_value(&mut q.show, show, show.label());
            }
        });
    }

    fn queue_table(&mut self, ui: &mut egui::Ui, commands: &mut Vec<Command>) {
        let q = &self.queue;
        let rows: Vec<usize> = q
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| q.show.includes(item.status))
            .map(|(i, _)| i)
            .collect();
        if rows.is_empty() {
            ui.label(RichText::new("Nothing here. Queue posts from the Search tab.").weak());
            return;
        }

        let header = |ui: &mut egui::Ui| {
            ui.horizontal(|ui| {
                for (text, width) in [
                    ("File", 340.0),
                    ("Site", 110.0),
                    ("Status", 100.0),
                    ("Progress", 230.0),
                    ("Speed", 90.0),
                ] {
                    cell(
                        ui,
                        width,
                        18.0,
                        egui::Label::new(RichText::new(text).strong()),
                    );
                }
            });
        };
        header(ui);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show_rows(ui, ROW_HEIGHT, rows.len(), |ui, range| {
                for &index in &rows[range] {
                    let Some(item) = q.items.get(index) else {
                        continue;
                    };
                    self.queue_row(ui, item, commands);
                }
            });
    }

    fn queue_row(&self, ui: &mut egui::Ui, item: &QueueItem, commands: &mut Vec<Command>) {
        let q = &self.queue;
        ui.horizontal(|ui| {
            ui.set_height(ROW_HEIGHT);
            let name = item
                .target_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            cell(ui, 340.0, ROW_HEIGHT, egui::Label::new(&name).truncate())
                .on_hover_text(item.target_path.display().to_string());
            cell(
                ui,
                110.0,
                ROW_HEIGHT,
                egui::Label::new(self.config.display_name(item.post.source_site)).truncate(),
            );
            let (label, color) = status_badge(item.status);
            let badge = cell(
                ui,
                100.0,
                ROW_HEIGHT,
                egui::Label::new(RichText::new(label).color(color).strong()),
            );
            if let Some(error) = &item.last_error
                && matches!(item.status, DownloadStatus::Failed | DownloadStatus::Paused)
            {
                badge.on_hover_text(error);
            }

            let fraction = match item.total_bytes {
                Some(total) if total > 0 => (item.bytes_done as f32 / total as f32).clamp(0.0, 1.0),
                _ if item.status == DownloadStatus::Completed => 1.0,
                _ => 0.0,
            };
            let text = match item.total_bytes {
                Some(total) => format!("{} / {}", human_bytes(item.bytes_done), human_bytes(total)),
                None if item.bytes_done > 0 => human_bytes(item.bytes_done),
                None => String::new(),
            };
            ui.add_sized(
                [230.0, ROW_HEIGHT - 6.0],
                egui::ProgressBar::new(fraction).text(text),
            );
            let speed = q
                .speeds
                .get(&item.id)
                .filter(|_| item.status == DownloadStatus::Downloading)
                .map(|s| format!("{}/s", human_bytes(*s as u64)))
                .unwrap_or_default();
            cell(ui, 90.0, ROW_HEIGHT, egui::Label::new(speed));

            match item.status {
                DownloadStatus::Queued | DownloadStatus::Downloading => {
                    if ui.small_button("⏸").on_hover_text("Pause").clicked() {
                        commands.push(Command::Pause(item.id));
                    }
                }
                DownloadStatus::Paused => {
                    if ui.small_button("▶").on_hover_text("Resume").clicked() {
                        commands.push(Command::Resume(item.id));
                    }
                }
                DownloadStatus::Failed | DownloadStatus::Cancelled => {
                    if ui.small_button("⟳").on_hover_text("Retry").clicked() {
                        commands.push(Command::Retry(item.id));
                    }
                }
                DownloadStatus::Completed => {}
            }
            if !item.status.is_finished()
                && ui
                    .small_button("✖")
                    .on_hover_text("Cancel and delete the partial file")
                    .clicked()
            {
                commands.push(Command::Cancel(item.id));
            }
        });
    }

    /// Reloads the item list after items were added or removed, at most a
    /// few times a second.
    pub fn queue_background(&mut self, ctx: &egui::Context) {
        if self.queue.refresh_due.is_none() {
            return;
        }
        let since_last = self
            .queue
            .last_refresh
            .map_or(REFRESH_GAP, |at| at.elapsed());
        if since_last < REFRESH_GAP {
            ctx.request_repaint_after(REFRESH_GAP - since_last);
            return;
        }
        self.queue.refresh_due = None;
        self.queue.last_refresh = Some(Instant::now());
        self.send(Command::RefreshQueue);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(1536), "1.5 KiB");
        assert_eq!(human_bytes(5 * 1024 * 1024), "5.0 MiB");
        assert_eq!(human_duration(42.4), "42s");
        assert_eq!(human_duration(125.0), "2m 05s");
        assert_eq!(human_duration(7300.0), "2h 01m");
        assert_eq!(stats_line(&BatchStats::default()), "Queue empty");
    }
}
