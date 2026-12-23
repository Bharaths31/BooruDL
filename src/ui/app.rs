//! UI state and the per-frame loop. The three tabs live in `search.rs`,
//! `queue.rs` and `settings.rs`.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use booru_dl::core::config::Config;
use booru_dl::core::downloader::DownloadEvent;
use booru_dl::core::models::Post;
use eframe::egui;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::ui::backend::{Command, Level, Reply};
use crate::ui::queue::QueueState;
use crate::ui::search::SearchState;
use crate::ui::settings::SettingsState;
use crate::ui::snapshot::Snapshot;
use crate::ui::thumbs::ThumbKey;

/// How long a notice stays in the status bar.
const NOTICE_TTL: Duration = Duration::from_secs(8);
const ERROR_TTL: Duration = Duration::from_secs(15);
/// Most thumbnails kept as textures.
const MAX_TEXTURES: usize = 600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Search,
    Queue,
    Settings,
}

/// A thumbnail's state.
pub enum Thumb {
    Loading,
    Ready(egui::TextureHandle),
    Failed,
}

/// The double-click preview: the post, its key and the loaded image.
pub struct PreviewState {
    pub key: ThumbKey,
    pub post: Post,
    pub image: Option<egui::TextureHandle>,
    pub loading: bool,
}

pub struct BooruApp {
    tx: UnboundedSender<Command>,
    rx: UnboundedReceiver<Reply>,
    pub tab: Tab,
    /// The config as last saved.
    pub config: Config,
    pub search: SearchState,
    pub queue: QueueState,
    pub settings: SettingsState,
    pub thumbs: HashMap<ThumbKey, Thumb>,
    pub preview: Option<PreviewState>,
    notices: Vec<(Level, String, Instant)>,
    next_request: u64,
    snapshot: Option<Snapshot>,
}

impl BooruApp {
    pub fn new(
        tx: UnboundedSender<Command>,
        rx: UnboundedReceiver<Reply>,
        config: Config,
        load_error: Option<String>,
    ) -> Self {
        let mut app = Self {
            tx,
            rx,
            tab: Tab::Search,
            search: SearchState::new(&config),
            queue: QueueState::new(&config),
            settings: SettingsState::new(&config),
            config,
            thumbs: HashMap::new(),
            preview: None,
            notices: Vec::new(),
            next_request: 0,
            snapshot: Snapshot::from_env(),
        };
        let query = app.snapshot.as_ref().and_then(|s| s.query.clone());
        if let Some((site, tags)) = query.as_deref().and_then(|q| q.split_once(':'))
            && let Ok(site) = site.parse()
        {
            app.search.site = site;
            app.search.tags = tags.to_owned();
            app.start_search();
        }
        if let Some(error) = load_error {
            app.notify(
                Level::Error,
                format!("Could not read the config, using defaults until you save: {error}"),
            );
            app.tab = Tab::Settings;
        }
        app
    }

    pub fn send(&self, command: Command) {
        // Fails only once the backend is gone, at shutdown.
        let _ = self.tx.send(command);
    }

    pub fn next_request(&mut self) -> u64 {
        self.next_request += 1;
        self.next_request
    }

    pub fn notify(&mut self, level: Level, text: impl Into<String>) {
        self.notices.push((level, text.into(), Instant::now()));
        if self.notices.len() > 20 {
            self.notices.remove(0);
        }
    }

    /// Saves `config` through the backend; the UI adopts it once saved.
    pub fn save_config(&self, config: Config) {
        self.send(Command::SaveConfig(Box::new(config)));
    }

    fn drain_replies(&mut self, ctx: &egui::Context) {
        while let Ok(reply) = self.rx.try_recv() {
            match reply {
                Reply::Search { request, result } => self.search.on_results(request, result),
                Reply::Suggestions { request, items } => self.search.on_suggestions(request, items),
                Reply::Preview { key, image } => {
                    if let Some(preview) = &mut self.preview
                        && preview.key == key
                    {
                        preview.loading = false;
                        preview.image = image.map(|image| {
                            ctx.load_texture(
                                format!("preview-{}-{}", key.site, key.id),
                                image,
                                egui::TextureOptions::LINEAR,
                            )
                        });
                    }
                }
                Reply::Thumbnail { key, image } => {
                    let thumb = match image {
                        Some(image) => Thumb::Ready(ctx.load_texture(
                            format!("thumb-{}-{}-{}", key.site, key.id, key.blurred),
                            image,
                            egui::TextureOptions::LINEAR,
                        )),
                        None => Thumb::Failed,
                    };
                    self.thumbs.insert(key, thumb);
                }
                Reply::Queue(items) => self.queue.set_items(items),
                Reply::Download(event) => {
                    if let DownloadEvent::Status {
                        status: booru_dl::core::models::DownloadStatus::Failed,
                        error: Some(error),
                        id,
                    } = &event
                    {
                        let text = format!("Download #{id} failed: {error}");
                        self.notify(Level::Error, text);
                    }
                    self.queue.on_event(event);
                }
                Reply::Stats(stats) => self.queue.stats = stats,
                Reply::Collecting(text) => self.search.collecting = text,
                Reply::Notice(level, text) => self.notify(level, text),
                Reply::ConfigSaved(config) => {
                    self.config = *config;
                    self.settings.on_saved(&self.config);
                    self.queue.concurrency = self.config.concurrency;
                    self.notify(Level::Info, "Settings saved");
                }
                Reply::ConfigRejected(error) => {
                    self.settings.error = Some(error.clone());
                    self.notify(Level::Error, format!("Settings not saved: {error}"));
                }
                Reply::FolderPicked(path) => {
                    self.settings.draft.base_dir = path;
                }
            }
        }
    }

    /// Opens the large view for `post`, fetching a bigger copy of its preview.
    pub fn open_preview(&mut self, post: &Post, key: ThumbKey, url: String, blur: bool) {
        self.preview = Some(PreviewState {
            key,
            post: post.clone(),
            image: None,
            loading: true,
        });
        self.send(Command::Preview { key, url, blur });
    }

    /// Draws the double-click preview window; Esc or the close button closes it.
    fn preview_modal(&mut self, ctx: &egui::Context) {
        let Some(preview) = &mut self.preview else {
            return;
        };
        let mut open = true;
        let mut close = false;
        let title = format!(
            "{} · #{}",
            self.config.display_name(preview.post.source_site),
            preview.post.id
        );
        egui::Window::new(title)
            .id(egui::Id::new("post_preview"))
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .collapsible(false)
            .resizable(false)
            .order(egui::Order::Foreground)
            .open(&mut open)
            .show(ctx, |ui| {
                if let Some(texture) = &preview.image {
                    let max = (ctx.screen_rect().size() - egui::vec2(80.0, 140.0)).max(egui::Vec2::splat(64.0));
                    let size = texture.size_vec2();
                    let scale = (max.x / size.x).min(max.y / size.y).min(4.0);
                    ui.add(egui::Image::new(texture).fit_to_exact_size(size * scale));
                } else if preview.loading {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Loading preview…");
                    });
                } else {
                    ui.label(egui::RichText::new("Preview could not be loaded.").weak());
                }
                ui.separator();
                ui.horizontal(|ui| {
                    if preview.post.width > 0 || preview.post.height > 0 {
                        ui.label(format!("{} × {}", preview.post.width, preview.post.height));
                    }
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                    ui.label(
                        egui::RichText::new("Double-click a card to preview · Esc closes")
                            .weak(),
                    );
                });
            });
        if close || !open || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.preview = None;
        }
    }

    /// Drops textures of posts no longer shown once there are too many.
    fn trim_textures(&mut self) {
        if self.thumbs.len() <= MAX_TEXTURES {
            return;
        }
        let shown: std::collections::HashSet<(booru_dl::core::models::Site, u64)> = self
            .search
            .results
            .as_ref()
            .map(|r| r.posts.iter().map(|p| (p.source_site, p.id)).collect())
            .unwrap_or_default();
        self.thumbs
            .retain(|key, _| shown.contains(&(key.site, key.id)));
    }

    fn tab_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("BooruDL");
            ui.add_space(16.0);
            let active = self.queue.stats.downloading + self.queue.stats.queued;
            let queue_label = if active > 0 {
                format!("Download Queue ({active})")
            } else {
                "Download Queue".to_owned()
            };
            ui.selectable_value(&mut self.tab, Tab::Search, "Search & Preview");
            ui.selectable_value(&mut self.tab, Tab::Queue, queue_label);
            ui.selectable_value(&mut self.tab, Tab::Settings, "Settings");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.config.safe_mode {
                    ui.label(
                        egui::RichText::new("SAFE MODE")
                            .color(egui::Color32::from_rgb(120, 200, 120))
                            .strong(),
                    )
                    .on_hover_text("Only General and Sensitive posts are shown or queued.");
                }
            });
        });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let now = Instant::now();
        self.notices.retain(|(level, _, at)| {
            let ttl = if *level == Level::Error {
                ERROR_TTL
            } else {
                NOTICE_TTL
            };
            now.duration_since(*at) < ttl
        });
        ui.horizontal(|ui| {
            ui.label(crate::ui::queue::stats_line(&self.queue.stats));
            if let Some((level, text, _)) = self.notices.last() {
                ui.separator();
                let color = match level {
                    Level::Info => ui.visuals().text_color(),
                    Level::Error => ui.visuals().error_fg_color,
                };
                ui.label(egui::RichText::new(text).color(color));
            }
        });
        if let Some((_, _, at)) = self.notices.last() {
            // Repaint once the notice expires, so it disappears on time.
            ui.ctx().request_repaint_after(
                (*at + ERROR_TTL).saturating_duration_since(now) + Duration::from_millis(50),
            );
        }
    }
}

impl eframe::App for BooruApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_replies(ctx);
        self.trim_textures();
        if let Some(snapshot) = &mut self.snapshot {
            if let Some(tab) = snapshot.tab() {
                self.tab = tab;
            }
            if !snapshot.step(ctx) {
                self.snapshot = None;
            }
        }

        egui::TopBottomPanel::top("tabs").show(ctx, |ui| {
            ui.add_space(4.0);
            self.tab_bar(ui);
            ui.add_space(2.0);
        });
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| self.status_bar(ui));
        egui::CentralPanel::default().show(ctx, |ui| match self.tab {
            Tab::Search => self.search_tab(ui),
            Tab::Queue => self.queue_tab(ui),
            Tab::Settings => self.settings_tab(ui),
        });

        self.preview_modal(ctx);
        self.search_background(ctx);
        self.queue_background(ctx);
    }
}
