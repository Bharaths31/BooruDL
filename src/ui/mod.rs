//! The desktop GUI (eframe/egui). Network, parsing, downloads and the
//! database run on a tokio runtime in [`backend`]; the UI thread only draws
//! and exchanges messages with it.

mod app;
mod backend;
mod queue;
mod search;
mod settings;
mod snapshot;
mod thumbs;

use std::sync::Arc;
use std::time::Duration;

use booru_dl::core::config::{AppPaths, Config};
use eframe::egui;

/// Fonts tried, in order, for Japanese, Chinese and Korean tags and titles.
const CJK_FONTS: [&str; 6] = [
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJKjp-Regular.otf",
    "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
    "/usr/share/fonts/wenquanyi/wqy-microhei/wqy-microhei.ttc",
];

/// Opens the main window and blocks until it closes.
pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let paths = AppPaths::discover()?;
    let (config, load_error) = match Config::load_or_default(&paths.config_file) {
        Ok(config) => (config, None),
        Err(e) => (Config::default(), Some(e.to_string())),
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("booru-dl-worker")
        .build()?;

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("BooruDL")
            .with_app_id("booru-dl")
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([900.0, 560.0]),
        ..Default::default()
    };
    let result = eframe::run_native(
        "BooruDL",
        options,
        Box::new(|cc| {
            setup_look(&cc.egui_ctx);
            let (tx, rx) = backend::start(&runtime, config.clone(), paths, cc.egui_ctx.clone())?;
            Ok(Box::new(app::BooruApp::new(tx, rx, config, load_error)))
        }),
    );
    // Running downloads stop here; their `.part` files and queue rows stay,
    // and the next start resumes them.
    runtime.shutdown_timeout(Duration::from_secs(3));
    result.map_err(|e| e.to_string().into())
}

fn setup_look(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.style_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(8.0, 4.0);
    });

    let Some(bytes) = CJK_FONTS.iter().find_map(|path| std::fs::read(path).ok()) else {
        return;
    };
    let mut fonts = egui::FontDefinitions::default();
    fonts
        .font_data
        .insert("cjk".into(), Arc::new(egui::FontData::from_owned(bytes)));
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts.families.entry(family).or_default().push("cjk".into());
    }
    ctx.set_fonts(fonts);
}
