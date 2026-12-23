//! Self-screenshots for docs and checks: with `BOORU_DL_SNAPSHOT=<dir>` the
//! app shows each tab, saves `<dir>/<tab>.png` from its own frame buffer
//! (no desktop capture), then closes. `BOORU_DL_SNAPSHOT_QUERY=site:tags`
//! runs a search first.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui;

use crate::ui::app::Tab;

/// Time each tab gets to load before it is captured.
const SETTLE: Duration = Duration::from_secs(6);

pub struct Snapshot {
    dir: PathBuf,
    pub query: Option<String>,
    tabs: Vec<Tab>,
    shown_at: Instant,
    requested: bool,
}

impl Snapshot {
    pub fn from_env() -> Option<Self> {
        let dir = PathBuf::from(std::env::var_os("BOORU_DL_SNAPSHOT")?);
        Some(Self {
            dir,
            query: std::env::var("BOORU_DL_SNAPSHOT_QUERY").ok(),
            tabs: vec![Tab::Settings, Tab::Queue, Tab::Search],
            shown_at: Instant::now(),
            requested: false,
        })
    }

    /// The tab to show now.
    pub fn tab(&self) -> Option<Tab> {
        self.tabs.last().copied()
    }

    /// Drives capture; returns false once every tab is saved.
    pub fn step(&mut self, ctx: &egui::Context) -> bool {
        let Some(tab) = self.tab() else {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return false;
        };
        let image = ctx.input(|i| {
            i.raw.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(image) = image {
            let name = match tab {
                Tab::Search => "search",
                Tab::Queue => "queue",
                Tab::Settings => "settings",
            };
            let [w, h] = image.size;
            let pixels: Vec<u8> = image.pixels.iter().flat_map(|p| p.to_array()).collect();
            if let Some(buffer) = image::RgbaImage::from_raw(w as u32, h as u32, pixels) {
                let _ = std::fs::create_dir_all(&self.dir);
                let _ = buffer.save(self.dir.join(format!("{name}.png")));
            }
            self.tabs.pop();
            self.shown_at = Instant::now();
            self.requested = false;
        } else if !self.requested && self.shown_at.elapsed() >= SETTLE {
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            self.requested = true;
        }
        ctx.request_repaint_after(Duration::from_millis(100));
        true
    }
}
