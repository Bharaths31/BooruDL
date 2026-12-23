//! Settings tab: downloads, content filters, network, and per-site setup
//! with API keys and help on how to get them.

use std::collections::{HashMap, HashSet};

use booru_dl::core::config::{Config, CustomSite, SiteConfig, SiteStatus};
use booru_dl::core::models::{DuplicatePolicy, Post, Rating, SidecarFormat, Site};
use booru_dl::core::sites::{self, Access, CredentialField, Engine};
use booru_dl::core::storage::PathTemplate;
use booru_dl::core::storage::template::TemplateContext;
use eframe::egui::{self, Color32, RichText};

use crate::ui::app::BooruApp;
use crate::ui::backend::Command;
use crate::ui::search::rating_color;

const DUPLICATE_POLICIES: [(DuplicatePolicy, &str, &str); 3] = [
    (
        DuplicatePolicy::Skip,
        "Skip",
        "Do not download posts or files you already have",
    ),
    (
        DuplicatePolicy::Overwrite,
        "Overwrite",
        "Download again and replace the file at the target path",
    ),
    (
        DuplicatePolicy::Rename,
        "Rename",
        "Download again; if the target exists, save as \"name (2).ext\"",
    ),
];

const SIDECARS: [(SidecarFormat, &str); 3] = [
    (SidecarFormat::None, "None"),
    (SidecarFormat::Txt, ".txt tag list"),
    (SidecarFormat::Json, ".json metadata"),
];

/// The form for adding a custom site.
struct NewSite {
    id: String,
    name: String,
    engine: Engine,
    base_url: String,
}

impl Default for NewSite {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            engine: Engine::Danbooru,
            base_url: "https://".into(),
        }
    }
}

pub struct SettingsState {
    /// The edited config; saved with the Save button.
    pub draft: Config,
    /// Blacklist text, one entry per line. `None` is the global list.
    blacklists: HashMap<Option<Site>, String>,
    pub error: Option<String>,
    /// Sites whose API key is shown in clear.
    revealed: HashSet<Site>,
    new_site: NewSite,
}

fn blacklist_texts(config: &Config) -> HashMap<Option<Site>, String> {
    let mut texts = HashMap::new();
    texts.insert(None, config.blacklist.join("\n"));
    for (site, sc) in &config.sites {
        texts.insert(Some(*site), sc.blacklist.join("\n"));
    }
    texts
}

fn lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

fn blank_to_none(value: &mut Option<String>) {
    if value.as_deref().is_some_and(|v| v.trim().is_empty()) {
        *value = None;
    } else if let Some(v) = value {
        let trimmed = v.trim();
        if trimmed.len() != v.len() {
            *v = trimmed.to_owned();
        }
    }
}

impl SettingsState {
    pub fn new(config: &Config) -> Self {
        Self {
            draft: config.clone(),
            blacklists: blacklist_texts(config),
            error: None,
            revealed: HashSet::new(),
            new_site: NewSite::default(),
        }
    }

    pub fn on_saved(&mut self, config: &Config) {
        self.draft = config.clone();
        self.blacklists = blacklist_texts(config);
        self.error = None;
    }

    /// The draft as it would be saved: blacklists applied, blank values
    /// dropped, untouched site sections removed.
    fn prepared(&self) -> Config {
        let mut config = self.draft.clone();
        config.blacklist = lines(self.blacklists.get(&None).map_or("", String::as_str));
        for (site, text) in &self.blacklists {
            if let Some(site) = site {
                let list = lines(text);
                if !list.is_empty() || config.sites.contains_key(site) {
                    config.site_mut(*site).blacklist = list;
                }
            }
        }
        for sc in config.sites.values_mut() {
            blank_to_none(&mut sc.base_url);
            blank_to_none(&mut sc.username);
            blank_to_none(&mut sc.api_key);
            blank_to_none(&mut sc.user_id);
        }
        blank_to_none(&mut config.proxy);
        let default = SiteConfig::default();
        config.sites.retain(|_, sc| *sc != default);
        config
    }
}

/// A text field for an optional value. Empty means unset.
fn optional_text(
    ui: &mut egui::Ui,
    value: &mut Option<String>,
    hint: &str,
    password: bool,
    id: impl std::hash::Hash,
) {
    let mut text = value.clone().unwrap_or_default();
    let response = ui.add(
        egui::TextEdit::singleline(&mut text)
            .id_salt(id)
            .hint_text(hint)
            .password(password)
            .desired_width(320.0),
    );
    if response.changed() {
        *value = Some(text);
    }
}

fn status_text(status: SiteStatus) -> (String, Color32) {
    match status {
        SiteStatus::Ready => ("ready".into(), Color32::from_rgb(90, 180, 110)),
        SiteStatus::Disabled => ("off".into(), Color32::from_rgb(140, 140, 140)),
        SiteStatus::NeedsCredentials => ("needs API key".into(), Color32::from_rgb(225, 160, 60)),
        SiteStatus::Unknown => ("not defined".into(), Color32::from_rgb(220, 80, 80)),
    }
}

/// Credential fields a site's engine uses.
fn fields_for(engine: Engine) -> &'static [CredentialField] {
    match engine {
        Engine::Danbooru | Engine::E621 => &[CredentialField::Username, CredentialField::ApiKey],
        Engine::Gelbooru | Engine::Gelbooru02 => {
            &[CredentialField::ApiKey, CredentialField::UserId]
        }
        Engine::Moebooru | Engine::Rule34Video => &[],
    }
}

fn sample_post() -> Post {
    Post {
        id: 1_234_567,
        md5: "0123456789abcdef0123456789abcdef".into(),
        file_url: String::new(),
        preview_url: None,
        file_ext: "png".into(),
        rating: Rating::General,
        tags: vec!["blue_sky".into(), "1girl".into()],
        artist_tags: vec!["some_artist".into()],
        character_tags: vec!["hatsune_miku".into()],
        copyright_tags: vec!["vocaloid".into()],
        width: 1920,
        height: 1080,
        file_size: None,
        source_site: Site::Danbooru,
        source: None,
    }
}

impl BooruApp {
    pub fn settings_tab(&mut self, ui: &mut egui::Ui) {
        let prepared = self.settings.prepared();
        let dirty = prepared != self.config;

        egui::TopBottomPanel::bottom("settings-actions").show_inside(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.add_enabled(dirty, egui::Button::new("Save")).clicked() {
                    self.save_config(prepared.clone());
                }
                if ui.add_enabled(dirty, egui::Button::new("Revert")).clicked() {
                    let saved = self.config.clone();
                    self.settings.on_saved(&saved);
                }
                if dirty {
                    ui.label(RichText::new("Unsaved changes").weak());
                }
                if let Some(error) = &self.settings.error {
                    ui.label(RichText::new(error).color(ui.visuals().error_fg_color));
                }
            });
        });

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_max_width(900.0);
                egui::CollapsingHeader::new(RichText::new("Downloads").heading())
                    .default_open(true)
                    .show(ui, |ui| self.downloads_section(ui));
                egui::CollapsingHeader::new(RichText::new("Content").heading())
                    .default_open(true)
                    .show(ui, |ui| self.content_section(ui));
                egui::CollapsingHeader::new(RichText::new("Sites and API keys").heading())
                    .default_open(true)
                    .show(ui, |ui| self.sites_section(ui));
                egui::CollapsingHeader::new(RichText::new("Custom sites").heading())
                    .default_open(false)
                    .show(ui, |ui| self.custom_sites_section(ui));
                egui::CollapsingHeader::new(RichText::new("Network").heading())
                    .default_open(false)
                    .show(ui, |ui| self.network_section(ui));
            });
    }

    fn downloads_section(&mut self, ui: &mut egui::Ui) {
        let draft = &mut self.settings.draft;
        let mut pick = false;
        egui::Grid::new("downloads")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .show(ui, |ui| {
                ui.label("Download folder");
                ui.horizontal(|ui| {
                    let mut text = draft.base_dir.display().to_string();
                    if ui
                        .add(egui::TextEdit::singleline(&mut text).desired_width(420.0))
                        .changed()
                    {
                        draft.base_dir = text.into();
                    }
                    if ui.button("Browse…").clicked() {
                        pick = true;
                    }
                });
                ui.end_row();

                ui.label("File name template");
                ui.vertical(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut draft.path_template).desired_width(520.0));
                    match PathTemplate::parse(&draft.path_template) {
                        Ok(template) => {
                            let post = sample_post();
                            let path = template.render(&TemplateContext {
                                base_dir: &draft.base_dir,
                                post: &post,
                                query: Some("blue_sky"),
                            });
                            ui.label(RichText::new(format!("e.g. {}", path.display())).weak());
                        }
                        Err(e) => {
                            ui.label(RichText::new(e.to_string()).color(ui.visuals().error_fg_color));
                        }
                    }
                    ui.label(
                        RichText::new(
                            "Tokens: {base_dir} {site} {rating} {artist} {character} {copyright} {id} {md5} {ext} {query}",
                        )
                        .weak()
                        .small(),
                    );
                });
                ui.end_row();

                ui.label("Parallel downloads");
                ui.add(egui::Slider::new(&mut draft.concurrency, 1..=16));
                ui.end_row();

                ui.label("Duplicates");
                ui.horizontal(|ui| {
                    for (policy, label, help) in DUPLICATE_POLICIES {
                        ui.radio_value(&mut draft.duplicate_policy, policy, label)
                            .on_hover_text(help);
                    }
                });
                ui.end_row();

                ui.label("Sidecar file");
                ui.horizontal(|ui| {
                    for (format, label) in SIDECARS {
                        ui.radio_value(&mut draft.sidecar_format, format, label);
                    }
                });
                ui.end_row();
            });
        if pick {
            self.send(Command::PickFolder);
        }
    }

    fn content_section(&mut self, ui: &mut egui::Ui) {
        let draft = &mut self.settings.draft;
        ui.horizontal(|ui| {
            ui.checkbox(&mut draft.safe_mode, "Safe Mode")
                .on_hover_text("Only General and Sensitive posts are shown or queued");
            ui.checkbox(&mut draft.blur_nsfw_thumbnails, "Blur NSFW thumbnails");
        });
        ui.horizontal(|ui| {
            ui.label("Allowed ratings:");
            for rating in Rating::ALL {
                let mut on = draft.ratings.is_enabled(rating);
                let locked = draft.safe_mode && rating.is_nsfw();
                let label = RichText::new(rating.as_str()).color(rating_color(rating));
                if ui
                    .add_enabled(!locked, egui::Checkbox::new(&mut on, label))
                    .changed()
                {
                    draft.ratings.set(rating, on);
                }
            }
        });
        ui.add_space(6.0);
        ui.label("Blacklist for every site, one entry per line. Tags on one line must all match; * is a wildcard.");
        let text = self.settings.blacklists.entry(None).or_default();
        ui.add(
            egui::TextEdit::multiline(text)
                .hint_text("ai_generated\nanimated\nsome_tag other_tag")
                .desired_rows(4)
                .desired_width(520.0),
        );
    }

    fn network_section(&mut self, ui: &mut egui::Ui) {
        let draft = &mut self.settings.draft;
        egui::Grid::new("network")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .show(ui, |ui| {
                ui.label("User-Agent");
                ui.add(egui::TextEdit::singleline(&mut draft.user_agent).desired_width(420.0));
                ui.end_row();
                ui.label("Proxy");
                ui.vertical(|ui| {
                    optional_text(ui, &mut draft.proxy, "socks5h://127.0.0.1:9050", false, "proxy");
                    ui.label(
                        RichText::new("http://, https://, socks5:// or socks5h://. Downloads already running keep the old setting until restart.")
                            .weak()
                            .small(),
                    );
                });
                ui.end_row();
            });
    }

    fn sites_section(&mut self, ui: &mut egui::Ui) {
        ui.label(
            "Turn sites on or off, and add API keys where a site needs one or works better with one. \
             Keys are stored in the config file, readable only by you (mode 0600).",
        );
        ui.add_space(4.0);
        for site in self.settings.draft.all_sites() {
            self.site_panel(ui, site);
        }
    }

    fn site_panel(&mut self, ui: &mut egui::Ui, site: Site) {
        let info = sites::built_in(site);
        let state = &mut self.settings;
        let name = state.draft.display_name(site);
        let site_status = state.draft.site_status(site);
        let (status, color) = status_text(site_status);
        // Name and status in the header, so the status shows while collapsed.
        let mut header = egui::text::LayoutJob::default();
        let font = egui::TextStyle::Body.resolve(ui.style());
        header.append(
            &name,
            0.0,
            egui::TextFormat::simple(font.clone(), ui.visuals().strong_text_color()),
        );
        header.append(
            &format!("   {status}"),
            0.0,
            egui::TextFormat::simple(font, color),
        );
        egui::CollapsingHeader::new(header)
            .id_salt(("site", site.as_str()))
            // Open where a key is missing, so the help is right there.
            .default_open(site_status == SiteStatus::NeedsCredentials)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Status:");
                    ui.label(RichText::new(&status).color(color));
                });
                let engine = state.draft.engine(site);
                let sc = state.draft.site_mut(site);
                ui.checkbox(&mut sc.enabled, "Use this site");

                egui::Grid::new(("site-grid", site.as_str()))
                    .num_columns(2)
                    .spacing([16.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("Address");
                        let default_url = info.map_or("", |i| i.base_url);
                        optional_text(
                            ui,
                            &mut sc.base_url,
                            default_url,
                            false,
                            ("url", site.as_str()),
                        );
                        ui.end_row();

                        let fields = info
                            .and_then(|i| i.credentials)
                            .map(|h| h.fields)
                            .or_else(|| engine.map(fields_for))
                            .unwrap_or(&[]);
                        for field in fields {
                            ui.label(field.label());
                            match field {
                                CredentialField::Username => {
                                    optional_text(
                                        ui,
                                        &mut sc.username,
                                        "",
                                        false,
                                        ("user", site.as_str()),
                                    );
                                }
                                CredentialField::UserId => {
                                    optional_text(
                                        ui,
                                        &mut sc.user_id,
                                        "",
                                        false,
                                        ("uid", site.as_str()),
                                    );
                                }
                                CredentialField::ApiKey => {
                                    ui.horizontal(|ui| {
                                        let shown = state.revealed.contains(&site);
                                        optional_text(
                                            ui,
                                            &mut sc.api_key,
                                            "",
                                            !shown,
                                            ("key", site.as_str()),
                                        );
                                        let label = if shown { "Hide" } else { "Show" };
                                        if ui.small_button(label).clicked()
                                            && !state.revealed.remove(&site)
                                        {
                                            state.revealed.insert(site);
                                        }
                                    });
                                }
                            }
                            ui.end_row();
                        }

                        ui.label("Requests per second");
                        let default_rate = default_rate(info);
                        let mut rate = sc.requests_per_second.unwrap_or(default_rate);
                        ui.horizontal(|ui| {
                            if ui
                                .add(egui::Slider::new(&mut rate, 0.2..=10.0).step_by(0.1))
                                .changed()
                            {
                                sc.requests_per_second = Some(rate);
                            }
                            if sc.requests_per_second.is_some()
                                && ui.small_button("Default").clicked()
                            {
                                sc.requests_per_second = None;
                            }
                        });
                        ui.end_row();
                    });

                ui.label("Blacklist for this site only, one entry per line:");
                let text = state.blacklists.entry(Some(site)).or_default();
                ui.add(
                    egui::TextEdit::multiline(text)
                        .desired_rows(2)
                        .desired_width(520.0),
                );

                if let Some(info) = info {
                    site_help(ui, info);
                }
            });
    }

    fn custom_sites_section(&mut self, ui: &mut egui::Ui) {
        ui.label(
            "Add another site that runs one of the supported engines, for example aibooru.online (Danbooru). \
             It then appears under Sites and API keys.",
        );
        let state = &mut self.settings;
        let mut remove: Option<usize> = None;
        for (index, custom) in state.draft.custom_sites.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(&custom.name).strong());
                ui.label(format!(
                    "({}) · {} · {}",
                    custom.id,
                    custom.engine.display_name(),
                    custom.base_url
                ));
                if ui.small_button("Remove").clicked() {
                    remove = Some(index);
                }
            });
        }
        if let Some(index) = remove {
            let custom = state.draft.custom_sites.remove(index);
            if let Ok(site) = Site::custom(&custom.id) {
                state.draft.sites.remove(&site);
                state.blacklists.remove(&Some(site));
            }
        }

        ui.add_space(6.0);
        let form = &mut state.new_site;
        egui::Grid::new("new-site")
            .num_columns(2)
            .spacing([16.0, 6.0])
            .show(ui, |ui| {
                ui.label("ID");
                ui.add(
                    egui::TextEdit::singleline(&mut form.id)
                        .hint_text("aibooru")
                        .desired_width(200.0),
                );
                ui.end_row();
                ui.label("Name");
                ui.add(
                    egui::TextEdit::singleline(&mut form.name)
                        .hint_text("AIBooru")
                        .desired_width(200.0),
                );
                ui.end_row();
                ui.label("Engine");
                egui::ComboBox::from_id_salt("new-site-engine")
                    .selected_text(form.engine.display_name())
                    .show_ui(ui, |ui| {
                        for engine in Engine::CUSTOMIZABLE {
                            ui.selectable_value(&mut form.engine, engine, engine.display_name());
                        }
                    });
                ui.end_row();
                ui.label("Address");
                ui.add(egui::TextEdit::singleline(&mut form.base_url).desired_width(320.0));
                ui.end_row();
            });
        let id = form.id.trim().to_owned();
        let valid_id =
            Site::custom(&id).is_ok() && !state.draft.custom_sites.iter().any(|c| c.id == id);
        let valid_url =
            form.base_url.starts_with("https://") || form.base_url.starts_with("http://");
        let ready = valid_id && valid_url && form.base_url.len() > 8;
        ui.horizontal(|ui| {
            if ui.add_enabled(ready, egui::Button::new("Add site")).clicked() {
                let name = if form.name.trim().is_empty() { id.clone() } else { form.name.trim().to_owned() };
                state.draft.custom_sites.push(CustomSite {
                    id: id.clone(),
                    name,
                    engine: form.engine,
                    base_url: form.base_url.trim().trim_end_matches('/').to_owned(),
                });
                *form = NewSite::default();
            }
            if !id.is_empty() && !valid_id {
                ui.label(
                    RichText::new("ID: lowercase letters, digits, - or _, starting with a letter, not already used")
                        .color(ui.visuals().warn_fg_color),
                );
            }
        });
    }
}

fn default_rate(info: Option<&sites::SiteInfo>) -> f64 {
    info.map_or(1.0, |i| i.requests_per_second)
}

/// How to get the site's credentials, and its limitations.
fn site_help(ui: &mut egui::Ui, info: &sites::SiteInfo) {
    if info.notes.is_empty() && info.credentials.is_none() {
        return;
    }
    ui.add_space(4.0);
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width().min(760.0));
        if let Some(help) = info.credentials {
            let title = match info.access {
                Access::CredentialsRequired => "API key required",
                Access::OptionalLogin | Access::Open => "API key optional",
            };
            ui.label(RichText::new(title).strong());
            ui.label(help.benefit);
            ui.horizontal(|ui| {
                ui.label("Get it here:");
                ui.hyperlink_to(help.page_url, help.page_url);
            });
            for (n, step) in help.steps.iter().enumerate() {
                ui.label(format!("{}. {step}", n + 1));
            }
        }
        if !info.notes.is_empty() {
            ui.add_space(4.0);
            ui.label(RichText::new(info.notes).weak());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepared_config_is_tidy() {
        let config = Config::default();
        let mut state = SettingsState::new(&config);
        // Touching a site's settings without changing them leaves no trace.
        let _ = state.draft.site_mut(Site::Danbooru);
        assert_eq!(state.prepared(), config);

        state.draft.site_mut(Site::Gelbooru).api_key = Some("  KEY ".into());
        state.draft.site_mut(Site::Gelbooru).user_id = Some("   ".into());
        state.blacklists.insert(None, "a\n\n b c \n".into());
        state.blacklists.insert(Some(Site::Safebooru), "x\n".into());
        let prepared = state.prepared();
        assert_eq!(prepared.blacklist, vec!["a", "b c"]);
        assert_eq!(
            prepared.site(Site::Gelbooru).api_key.as_deref(),
            Some("KEY")
        );
        assert_eq!(prepared.site(Site::Gelbooru).user_id, None);
        assert_eq!(prepared.site(Site::Safebooru).blacklist, vec!["x"]);
        assert!(prepared.validate().is_ok());
    }

    #[test]
    fn engines_list_their_credential_fields() {
        assert_eq!(fields_for(Engine::Moebooru), &[]);
        assert_eq!(fields_for(Engine::Gelbooru02).len(), 2);
    }
}
