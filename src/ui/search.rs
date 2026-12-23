//! Search & Preview tab: site picker, tag search with autocomplete, rating
//! chips, a thumbnail grid and the queue buttons.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use booru_dl::core::config::{Config, SiteStatus};
use booru_dl::core::models::{Post, Rating, Site};
use booru_dl::core::providers::TagSuggestion;
use eframe::egui::{self, Color32, RichText, Sense, Vec2};

use crate::ui::app::{BooruApp, Thumb};
use crate::ui::backend::{Command, SearchPage};
use crate::ui::thumbs::ThumbKey;

/// Pause after typing before autocomplete is asked.
const AUTOCOMPLETE_DELAY: Duration = Duration::from_millis(300);
const CARD: Vec2 = Vec2::new(176.0, 214.0);
const IMAGE_SIDE: f32 = 168.0;

pub struct SearchState {
    pub site: Site,
    pub tags: String,
    pub page: u32,
    /// Pages for "Queue All Pages".
    pub pages_to_queue: u32,
    /// The request whose results are awaited.
    pending: Option<u64>,
    pub results: Option<SearchPage>,
    /// Tags the shown results were searched with.
    results_tags: String,
    pub error: Option<String>,
    pub selected: HashSet<u64>,
    suggestions: Vec<TagSuggestion>,
    suggest_request: u64,
    edited_at: Option<Instant>,
    suggested_for: String,
    /// Shown while "Queue All Pages" runs.
    pub collecting: Option<String>,
}

impl SearchState {
    pub fn new(config: &Config) -> Self {
        let site = config
            .all_sites()
            .into_iter()
            .find(|s| config.site_status(*s) == SiteStatus::Ready)
            .unwrap_or(Site::Safebooru);
        Self {
            site,
            tags: String::new(),
            page: 1,
            pages_to_queue: 5,
            pending: None,
            results: None,
            results_tags: String::new(),
            error: None,
            selected: HashSet::new(),
            suggestions: Vec::new(),
            suggest_request: 0,
            edited_at: None,
            suggested_for: String::new(),
            collecting: None,
        }
    }

    pub fn on_results(&mut self, request: u64, result: Result<SearchPage, String>) {
        if self.pending != Some(request) {
            return;
        }
        self.pending = None;
        self.selected.clear();
        match result {
            Ok(page) => {
                self.error = None;
                self.results = Some(page);
            }
            Err(error) => {
                self.error = Some(error);
                self.results = None;
            }
        }
    }

    pub fn on_suggestions(&mut self, request: u64, items: Vec<TagSuggestion>) {
        if request == self.suggest_request {
            self.suggestions = items;
        }
    }

    /// The word being typed: the text after the last space.
    fn current_word(&self) -> &str {
        self.tags.rsplit(' ').next().unwrap_or("")
    }

    /// Replaces the word being typed with `name`, keeping a leading `-`
    /// (exclude), and adds a space for the next tag.
    fn accept_suggestion(&mut self, name: &str) {
        let word = self.current_word();
        let exclude = word.starts_with('-');
        let keep = self.tags.len() - word.len();
        self.tags.truncate(keep);
        if exclude {
            self.tags.push('-');
        }
        self.tags.push_str(name);
        self.tags.push(' ');
        self.suggestions.clear();
        self.suggested_for.clear();
    }
}

pub fn rating_color(rating: Rating) -> Color32 {
    match rating {
        Rating::General => Color32::from_rgb(90, 180, 110),
        Rating::Sensitive => Color32::from_rgb(90, 150, 220),
        Rating::Questionable => Color32::from_rgb(225, 160, 60),
        Rating::Explicit => Color32::from_rgb(220, 80, 80),
    }
}

fn rating_label(rating: Rating) -> &'static str {
    match rating {
        Rating::General => "General",
        Rating::Sensitive => "Sensitive",
        Rating::Questionable => "Questionable",
        Rating::Explicit => "Explicit",
    }
}

impl BooruApp {
    pub fn search_tab(&mut self, ui: &mut egui::Ui) {
        self.search_bar(ui);
        ui.add_space(4.0);
        self.rating_chips(ui);
        ui.separator();
        self.result_actions(ui);
        ui.add_space(4.0);
        self.grid(ui);
    }

    pub fn start_search(&mut self) {
        let request = self.next_request();
        let s = &mut self.search;
        s.pending = Some(request);
        s.error = None;
        s.suggestions.clear();
        s.results_tags = s.tags.trim().to_owned();
        let command = Command::Search {
            request,
            site: s.site,
            tags: s.results_tags.clone(),
            page: s.page,
        };
        self.send(command);
    }

    fn search_bar(&mut self, ui: &mut egui::Ui) {
        let config = &self.config;
        let mut submit = false;
        let mut accept: Option<String> = None;
        let mut edit_id = None;
        let mut clear_suggestions = false;
        ui.horizontal(|ui| {
            let s = &mut self.search;
            egui::ComboBox::from_id_salt("site")
                .width(170.0)
                .selected_text(config.display_name(s.site))
                .show_ui(ui, |ui| {
                    for site in config.all_sites() {
                        let status = config.site_status(site);
                        let mut label = config.display_name(site);
                        match status {
                            SiteStatus::Ready => {}
                            SiteStatus::NeedsCredentials => label.push_str("  (needs API key)"),
                            SiteStatus::Disabled => label.push_str("  (off)"),
                            SiteStatus::Unknown => continue,
                        }
                        let enabled = status == SiteStatus::Ready;
                        let response = ui
                            .add_enabled(enabled, egui::Button::selectable(s.site == site, label));
                        if response.clicked() {
                            s.site = site;
                            s.page = 1;
                            s.suggestions.clear();
                        }
                    }
                });

            let hint = if s.site == Site::Rule34Video {
                "one tag, category:<name>, artist:<name>, a link, or empty for newest"
            } else {
                "tags… (Tab completes)"
            };
            let edit = ui.add(
                egui::TextEdit::singleline(&mut s.tags)
                    .hint_text(hint)
                    .desired_width(ui.available_width() - 330.0),
            );
            if edit.changed() {
                s.edited_at = Some(Instant::now());
            }
            edit_id = Some(edit.id);
            if edit.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Tab)) {
                if let Some(first) = s.suggestions.first() {
                    accept = Some(first.name.clone());
                }
                edit.request_focus();
            }
            if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                submit = true;
            }
            if !s.suggestions.is_empty() {
                let below = edit.rect.left_bottom() + egui::vec2(0.0, 2.0);
                let area = egui::Area::new(egui::Id::new("suggestions"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(below)
                    .show(ui.ctx(), |ui| {
                        egui::Frame::popup(ui.style()).show(ui, |ui| {
                            ui.set_min_width(edit.rect.width().min(420.0));
                            for item in &s.suggestions {
                                let text = format!("{}   {}", item.name, item.post_count);
                                if ui.selectable_label(false, text).clicked() {
                                    accept = Some(item.name.clone());
                                }
                            }
                        });
                    });
                // Keep the popup open while the pointer is pressed inside it:
                // egui surrenders the text field's focus on that press, which
                // used to hide the popup before the click was released.
                let pressed = ui.input(|i| {
                    i.pointer
                        .any_pressed()
                        .then(|| i.pointer.interact_pos())
                        .flatten()
                });
                if let Some(pos) = pressed {
                    let inside_popup = area.response.rect.contains(pos);
                    let inside_edit = edit.rect.contains(pos);
                    if !inside_popup && !inside_edit && accept.is_none() {
                        clear_suggestions = true;
                    }
                }
            }

            ui.label("Page");
            ui.add(egui::DragValue::new(&mut s.page).range(1..=100_000));
            if ui.button("Search").clicked() {
                submit = true;
            }
            if s.pending.is_some() {
                ui.spinner();
            }
        });
        if clear_suggestions {
            self.search.suggestions.clear();
        }
        if let Some(name) = accept {
            self.search.accept_suggestion(&name);
            if let Some(id) = edit_id {
                ui.memory_mut(|m| m.request_focus(id));
            }
        }
        if submit {
            self.search.page = self.search.page.max(1);
            self.start_search();
        }
    }

    fn rating_chips(&mut self, ui: &mut egui::Ui) {
        let mut changed: Option<Config> = None;
        ui.horizontal(|ui| {
            ui.label("Ratings:");
            for rating in Rating::ALL {
                let locked = self.config.safe_mode && rating.is_nsfw();
                let on = self.config.rating_allowed(rating);
                let text = RichText::new(rating_label(rating)).color(if on {
                    rating_color(rating)
                } else {
                    ui.visuals().weak_text_color()
                });
                let chip = ui
                    .add_enabled(!locked, egui::Button::selectable(on, text))
                    .on_disabled_hover_text("Turn Safe Mode off to allow this rating");
                if chip.clicked() {
                    let mut config = self.config.clone();
                    config
                        .ratings
                        .set(rating, !config.ratings.is_enabled(rating));
                    changed = Some(config);
                }
            }
            ui.separator();
            let mut safe = self.config.safe_mode;
            if ui
                .checkbox(&mut safe, "Safe Mode")
                .on_hover_text("Lock: only General and Sensitive posts, whatever the chips say")
                .changed()
            {
                let mut config = changed.take().unwrap_or_else(|| self.config.clone());
                config.safe_mode = safe;
                changed = Some(config);
            }
            let mut blur = self.config.blur_nsfw_thumbnails;
            if ui.checkbox(&mut blur, "Blur NSFW thumbnails").changed() {
                let mut config = changed.take().unwrap_or_else(|| self.config.clone());
                config.blur_nsfw_thumbnails = blur;
                changed = Some(config);
            }
        });
        if let Some(config) = changed {
            // Keep the Settings draft in step with the chips.
            self.settings.draft.ratings = config.ratings;
            self.settings.draft.safe_mode = config.safe_mode;
            self.settings.draft.blur_nsfw_thumbnails = config.blur_nsfw_thumbnails;
            self.save_config(config);
        }
    }

    fn result_actions(&mut self, ui: &mut egui::Ui) {
        let mut queue_selected = false;
        let mut queue_all = false;
        let mut stop = false;
        let mut new_page: Option<u32> = None;
        ui.horizontal(|ui| {
            let s = &mut self.search;
            if let Some(results) = &s.results {
                let site_name = self.config.display_name(results.site);
                ui.label(format!(
                    "{site_name} · page {} · {} post(s)",
                    results.page,
                    results.posts.len()
                ));
                let rejected = results.rejected_by_rating + results.rejected_by_blacklist;
                if rejected > 0 {
                    ui.label(
                        RichText::new(format!(
                            "· hidden: {} by rating, {} by blacklist",
                            results.rejected_by_rating, results.rejected_by_blacklist
                        ))
                        .weak(),
                    );
                }
                if ui
                    .add_enabled(results.page > 1, egui::Button::new("◀ Prev"))
                    .clicked()
                {
                    new_page = Some(results.page - 1);
                }
                if ui.button("Next ▶").clicked() {
                    new_page = Some(results.page + 1);
                }
                ui.separator();
                if ui.button("Select all").clicked() {
                    s.selected = results.posts.iter().map(|p| p.id).collect();
                }
                if ui.button("Select none").clicked() {
                    s.selected.clear();
                }
            } else if let Some(error) = &s.error {
                ui.label(RichText::new(error).color(ui.visuals().error_fg_color));
            } else {
                ui.label(RichText::new("Search a site to see posts here.").weak());
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(text) = &s.collecting {
                    if ui.button("Stop").clicked() {
                        stop = true;
                    }
                    ui.spinner();
                    ui.label(text);
                } else {
                    let all = ui.button("Queue All Pages").on_hover_text(
                        "Search this many pages from the current one and queue every match",
                    );
                    if all.clicked() {
                        queue_all = true;
                    }
                    ui.add(
                        egui::DragValue::new(&mut s.pages_to_queue)
                            .range(1..=500)
                            .suffix(" pages"),
                    );
                }
                let count = s.selected.len();
                if ui
                    .add_enabled(
                        count > 0,
                        egui::Button::new(format!("Queue Selected ({count})")),
                    )
                    .clicked()
                {
                    queue_selected = true;
                }
            });
        });

        if let Some(page) = new_page {
            self.search.page = page;
            self.start_search();
        }
        if stop {
            self.send(Command::StopCollecting);
        }
        if queue_selected && let Some(results) = &self.search.results {
            let posts: Vec<Post> = results
                .posts
                .iter()
                .filter(|p| self.search.selected.contains(&p.id))
                .cloned()
                .collect();
            let command = Command::QueuePosts {
                site: results.site,
                posts,
                query: Some(self.search.results_tags.clone()).filter(|q| !q.is_empty()),
            };
            self.search.selected.clear();
            self.send(command);
        }
        if queue_all {
            let s = &self.search;
            let command = Command::QueueAllPages {
                site: s.site,
                tags: s.tags.trim().to_owned(),
                first_page: s.page,
                pages: s.pages_to_queue,
            };
            self.send(command);
        }
    }

    fn grid(&mut self, ui: &mut egui::Ui) {
        let Some(results) = self.search.results.take() else {
            return;
        };
        if results.posts.is_empty() {
            let hidden = results.rejected_by_rating + results.rejected_by_blacklist;
            let text = if hidden > 0 {
                "Every post on this page was hidden by your rating filter or blacklist."
            } else {
                "No posts found. Check the tag spelling: each site names tags its own way."
            };
            ui.add_space(24.0);
            ui.vertical_centered(|ui| ui.label(RichText::new(text).weak()));
            self.search.results = Some(results);
            return;
        }
        let blur_nsfw = self.config.blur_nsfw_thumbnails;
        let mut wanted: Vec<(ThumbKey, String)> = Vec::new();
        let mut open_preview: Option<(Post, ThumbKey, String, bool)> = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::splat(8.0);
                    for post in &results.posts {
                        let key = ThumbKey {
                            site: post.source_site,
                            id: post.id,
                            blurred: blur_nsfw && post.rating.is_nsfw(),
                        };
                        let (rect, response) = ui.allocate_exact_size(CARD, Sense::click());
                        if !ui.is_rect_visible(rect) {
                            continue;
                        }
                        if !self.thumbs.contains_key(&key)
                            && let Some(url) = &post.preview_url
                        {
                            self.thumbs.insert(key, Thumb::Loading);
                            wanted.push((key, url.clone()));
                        }
                        let selected = self.search.selected.contains(&post.id);
                        self.paint_card(ui, rect, post, &key, selected, &response);
                        if response.double_clicked() {
                            if let Some(url) = &post.preview_url {
                                open_preview =
                                    Some((post.clone(), key, url.clone(), key.blurred));
                            }
                        } else if response.clicked() && !self.search.selected.remove(&post.id) {
                            self.search.selected.insert(post.id);
                        }
                        response.on_hover_text("Double-click for a larger preview")
                            .on_hover_ui(|ui| post_tooltip(ui, post));
                    }
                });
            });
        self.search.results = Some(results);
        if let Some((post, key, url, blur)) = open_preview {
            self.open_preview(&post, key, url, blur);
        }
        for (key, url) in wanted {
            self.send(Command::Thumbnail {
                key,
                url,
                blur: key.blurred,
            });
        }
    }

    fn paint_card(
        &self,
        ui: &egui::Ui,
        rect: egui::Rect,
        post: &Post,
        key: &ThumbKey,
        selected: bool,
        response: &egui::Response,
    ) {
        let visuals = ui.visuals();
        let painter = ui.painter_at(rect);
        let fill = if response.hovered() {
            visuals.widgets.hovered.bg_fill
        } else {
            visuals.extreme_bg_color
        };
        painter.rect_filled(rect, 6.0, fill);

        let image_rect = egui::Rect::from_center_size(
            rect.center_top() + egui::vec2(0.0, 4.0 + IMAGE_SIDE / 2.0),
            Vec2::splat(IMAGE_SIDE),
        );
        match self.thumbs.get(key) {
            Some(Thumb::Ready(texture)) => {
                let size = texture.size_vec2();
                let scale = (IMAGE_SIDE / size.x).min(IMAGE_SIDE / size.y);
                let fitted = egui::Rect::from_center_size(image_rect.center(), size * scale);
                egui::Image::new(texture).paint_at(ui, fitted);
            }
            Some(Thumb::Loading) => {
                painter.text(
                    image_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "loading…",
                    egui::FontId::proportional(12.0),
                    visuals.weak_text_color(),
                );
            }
            Some(Thumb::Failed) | None => {
                painter.text(
                    image_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    format!(".{}", post.file_ext),
                    egui::FontId::proportional(14.0),
                    visuals.weak_text_color(),
                );
            }
        }

        let label_y = rect.bottom() - 20.0;
        painter.text(
            egui::pos2(rect.left() + 8.0, label_y),
            egui::Align2::LEFT_TOP,
            format!("#{}", post.id),
            egui::FontId::proportional(12.0),
            visuals.text_color(),
        );
        painter.text(
            egui::pos2(rect.right() - 8.0, label_y),
            egui::Align2::RIGHT_TOP,
            rating_label(post.rating),
            egui::FontId::proportional(12.0),
            rating_color(post.rating),
        );
        if selected {
            painter.rect_stroke(
                rect.shrink(1.0),
                6.0,
                egui::Stroke::new(3.0_f32, visuals.selection.stroke.color),
                egui::StrokeKind::Inside,
            );
            painter.circle_filled(
                rect.right_top() + egui::vec2(-16.0, 16.0),
                10.0,
                visuals.selection.bg_fill,
            );
            painter.text(
                rect.right_top() + egui::vec2(-16.0, 16.0),
                egui::Align2::CENTER_CENTER,
                "✔",
                egui::FontId::proportional(13.0),
                Color32::WHITE,
            );
        }
    }

    /// Debounced autocomplete.
    pub fn search_background(&mut self, ctx: &egui::Context) {
        let Some(edited) = self.search.edited_at else {
            return;
        };
        let waited = edited.elapsed();
        if waited < AUTOCOMPLETE_DELAY {
            ctx.request_repaint_after(AUTOCOMPLETE_DELAY - waited);
            return;
        }
        self.search.edited_at = None;
        let word = self
            .search
            .current_word()
            .trim_start_matches('-')
            .to_owned();
        if word.chars().count() < 2 || word == self.search.suggested_for {
            if word.chars().count() < 2 {
                self.search.suggestions.clear();
            }
            return;
        }
        self.search.suggested_for = word.clone();
        let request = self.next_request();
        self.search.suggest_request = request;
        self.send(Command::Autocomplete {
            request,
            site: self.search.site,
            prefix: word,
        });
    }
}

fn post_tooltip(ui: &mut egui::Ui, post: &Post) {
    ui.set_max_width(420.0);
    ui.label(RichText::new(format!("#{} · {}", post.id, rating_label(post.rating))).strong());
    if post.width > 0 {
        ui.label(format!(
            "{} × {} · .{}",
            post.width, post.height, post.file_ext
        ));
    }
    if let Some(size) = post.file_size {
        ui.label(crate::ui::queue::human_bytes(size));
    }
    if !post.artist_tags.is_empty() {
        ui.label(format!("artist: {}", post.artist_tags.join(", ")));
    }
    if !post.tags.is_empty() {
        let shown: Vec<&str> = post.tags.iter().take(40).map(String::as_str).collect();
        let more = post.tags.len().saturating_sub(shown.len());
        let mut text = shown.join(" ");
        if more > 0 {
            text.push_str(&format!(" … +{more}"));
        }
        ui.label(RichText::new(text).weak());
    }
    ui.label(RichText::new("Click to select").weak().italics());
}

#[cfg(test)]
mod click_tests {
    use super::*;
    use booru_dl::core::providers::TagCategory;
    use eframe::egui::{self, Event, Modifiers, PointerButton, RawInput};

    fn run_frame(ctx: &egui::Context, app: &mut BooruApp, events: Vec<Event>) {
        let input = RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1000.0, 700.0),
            )),
            events,
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| app.search_tab(ui));
        });
    }

    fn pointer(pos: egui::Pos2, pressed: bool) -> Vec<Event> {
        vec![Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }]
    }

    #[test]
    fn clicking_suggestion_replaces_word() {
        let (tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (_reply_tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = BooruApp::new(tx, rx, Config::default(), None);
        app.search.tags = "cat".into();
        app.search.suggestions = vec![TagSuggestion {
            name: "catgirl".into(),
            post_count: 5,
            category: TagCategory::General,
        }];
        app.search.suggested_for = "cat".into();

        let ctx = egui::Context::default();
        run_frame(&ctx, &mut app, vec![]);
        run_frame(&ctx, &mut app, vec![]);
        let rect = ctx
            .memory(|m| m.area_rect(egui::Id::new("suggestions")))
            .expect("popup rect");
        // Aim at the suggestion label, which does not span the whole popup.
        let pos = rect.left_top() + egui::vec2(12.0, 12.0);
        run_frame(&ctx, &mut app, vec![Event::PointerMoved(pos)]);
        run_frame(&ctx, &mut app, pointer(pos, true));
        run_frame(&ctx, &mut app, pointer(pos, false));

        assert_eq!(app.search.tags, "catgirl ");
        assert!(app.search.suggestions.is_empty());
    }

    #[test]
    fn clicking_outside_closes_popup() {
        let (tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (_reply_tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = BooruApp::new(tx, rx, Config::default(), None);
        app.search.tags = "cat".into();
        app.search.suggestions = vec![TagSuggestion {
            name: "catgirl".into(),
            post_count: 5,
            category: TagCategory::General,
        }];
        app.search.suggested_for = "cat".into();

        let ctx = egui::Context::default();
        run_frame(&ctx, &mut app, vec![]);
        run_frame(&ctx, &mut app, vec![]);
        let pos = egui::pos2(900.0, 650.0);
        run_frame(&ctx, &mut app, vec![Event::PointerMoved(pos)]);
        run_frame(&ctx, &mut app, pointer(pos, true));

        assert_eq!(app.search.tags, "cat");
        assert!(app.search.suggestions.is_empty());
    }
}
