//! BooruDL entry point.
//!
//! Without arguments it opens the GUI. The same engine is also reachable
//! from the command line:
//!
//! ```text
//! booru-dl                               open the GUI
//! booru-dl status                        show paths and queue state
//! booru-dl get <site> [--pages N] [--limit N] <tags…>
//!                                        search, queue and download
//! booru-dl import <file>                 queue every query and post URL in a file
//! booru-dl resume                        finish the saved queue
//! booru-dl scan                          hash files already in the download folder
//! booru-dl sites [site]                  list sites, or show how to set one up
//! ```
//!
//! Stopping with Ctrl-C is safe: partial files and the queue are kept, and
//! `booru-dl resume` continues where it stopped.

mod ui;

/// `println!` that exits quietly when stdout is closed (as in
/// `booru-dl sites | head`) instead of panicking.
macro_rules! out {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        if let Err(e) = writeln!(std::io::stdout(), $($arg)*)
            && e.kind() == std::io::ErrorKind::BrokenPipe
        {
            std::process::exit(0);
        }
    }};
}

use std::process::ExitCode;
use std::sync::Arc;

use booru_dl::core::batch::{
    BatchEntry, CollectOptions, collect_query, fetch_post, parse_batch_text,
};
use booru_dl::core::config::{AppPaths, Config, SiteStatus};
use booru_dl::core::downloader::{DownloadEvent, DownloadManager, DownloadSettings};
use booru_dl::core::filter::PostFilter;
use booru_dl::core::http::build_client;
use booru_dl::core::models::{DownloadStatus, Post, Site};
use booru_dl::core::providers::{BooruProvider, build_provider};
use booru_dl::core::ratelimit::RateLimiters;
use booru_dl::core::sites::{self, Access, ContentScope};
use booru_dl::core::storage::Database;
use booru_dl::core::{Error, Result};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_util::sync::CancellationToken;

const USAGE: &str = "usage:
  booru-dl                 open the window
  booru-dl status
  booru-dl get <site> [--pages N] [--limit N] <tags...>
      --pages  pages to fetch (default 1)
      --limit  posts per page (default: the site's maximum)
  booru-dl import <file>
  booru-dl resume
  booru-dl scan
  booru-dl sites [site]
      list the sites, or show one site's settings and how to get its API key";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return match ui::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("booru-dl: {e}");
                ExitCode::FAILURE
            }
        };
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("booru-dl: {e}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(&args)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("booru-dl: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Config, client, rate limiters and the engine, loaded once per run.
struct App {
    config: Config,
    client: reqwest::Client,
    limiters: RateLimiters,
    manager: DownloadManager,
    events: UnboundedReceiver<DownloadEvent>,
}

impl App {
    fn load() -> Result<(Self, AppPaths)> {
        let paths = AppPaths::discover()?;
        let config = Config::load_or_default(&paths.config_file)?;
        let client = build_client(&config)?;
        let limiters = RateLimiters::from_config(&config);
        let db = Database::open(&paths.database_file)?;
        let settings = DownloadSettings::from_config(&config)?;
        let (manager, events) =
            DownloadManager::new(settings, client.clone(), db, limiters.clone());
        // Lets the engine refresh expiring file links (rule34video).
        for site in config.all_sites() {
            if let Ok(provider) = build_provider(site, &config, client.clone(), &limiters) {
                manager.register_provider(provider);
            }
        }
        Ok((
            Self {
                config,
                client,
                limiters,
                manager,
                events,
            },
            paths,
        ))
    }

    /// The provider for `site`, or an error that says how to make it usable.
    fn provider(&self, site: Site) -> Result<Arc<dyn BooruProvider>> {
        let name = self.config.display_name(site);
        match self.config.site_status(site) {
            SiteStatus::Ready => {}
            SiteStatus::Disabled => {
                return Err(Error::InvalidConfig(format!(
                    "{name} is turned off: set `enabled = true` under [sites.{site}]"
                )));
            }
            SiteStatus::NeedsCredentials => {
                return Err(Error::InvalidConfig(format!(
                    "{name} needs an API key. Run `booru-dl sites {site}` to see how to get one."
                )));
            }
            SiteStatus::Unknown => {
                return Err(Error::InvalidConfig(format!(
                    "unknown site `{site}`. Run `booru-dl sites` for the list."
                )));
            }
        }
        build_provider(site, &self.config, self.client.clone(), &self.limiters)
    }

    /// Prints finished items until the queue is idle, then a summary.
    async fn run_to_idle(mut self) -> Result<()> {
        let printer = tokio::spawn(async move {
            while let Some(event) = self.events.recv().await {
                match event {
                    DownloadEvent::Completed { path, bytes, .. } => {
                        out!("done   {} ({})", path.display(), human_bytes(bytes));
                    }
                    DownloadEvent::Status {
                        status: DownloadStatus::Failed,
                        error,
                        id,
                    } => {
                        out!("failed #{id}: {}", error.unwrap_or_default());
                    }
                    _ => {}
                }
            }
        });
        self.manager.wait_until_idle().await;
        let stats = self.manager.stats().borrow().clone();
        drop(self.manager);
        printer.abort();
        out!(
            "{} completed, {} failed, {} paused, {} total",
            stats.completed,
            stats.failed,
            stats.paused,
            stats.total
        );
        Ok(())
    }

    async fn enqueue(&self, posts: Vec<Post>, query: Option<String>) -> Result<()> {
        let report = self.manager.enqueue_posts(posts, query).await?;
        out!(
            "queued {}, already downloaded {}, already queued {}",
            report.queued.len(),
            report.already_downloaded,
            report.already_queued
        );
        Ok(())
    }
}

async fn run(args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        None | Some("status") => status().await,
        Some("get") => get(&args[1..]).await,
        Some("import") => import(&args[1..]).await,
        Some("resume") => resume().await,
        Some("scan") => scan().await,
        Some("sites") => show_sites(args.get(1).map(String::as_str)),
        Some("-h" | "--help" | "help") => {
            out!("{USAGE}");
            Ok(())
        }
        Some(other) => Err(Error::InvalidConfig(format!(
            "unknown command `{other}`\n{USAGE}"
        ))),
    }
}

async fn status() -> Result<()> {
    let (app, paths) = App::load()?;
    out!("config:    {}", paths.config_file.display());
    out!("database:  {}", paths.database_file.display());
    out!("downloads: {}", app.config.base_dir.display());
    out!("template:  {}", app.config.path_template);
    let db = Database::open(&paths.database_file)?;
    let queue = db.load_queue()?;
    let count = |s: DownloadStatus| queue.iter().filter(|i| i.status == s).count();
    out!(
        "queue:     {} item(s): {} queued, {} paused, {} failed, {} completed",
        queue.len(),
        count(DownloadStatus::Queued) + count(DownloadStatus::Downloading),
        count(DownloadStatus::Paused),
        count(DownloadStatus::Failed),
        count(DownloadStatus::Completed)
    );
    Ok(())
}

async fn get(args: &[String]) -> Result<()> {
    let site: Site = args
        .first()
        .ok_or_else(|| Error::InvalidConfig(USAGE.into()))?
        .parse()?;
    let mut pages = 1;
    let mut limit = None;
    let mut tags = Vec::new();
    let mut rest = args[1..].iter();
    while let Some(arg) = rest.next() {
        let mut number = |flag: &str| -> Result<u32> {
            rest.next()
                .and_then(|n| n.parse().ok())
                .filter(|&n| n > 0)
                .ok_or_else(|| Error::InvalidConfig(format!("{flag} needs a positive number")))
        };
        match arg.as_str() {
            "--pages" => pages = number("--pages")?,
            "--limit" => limit = Some(number("--limit")?),
            _ => tags.push(arg.as_str()),
        }
    }
    let tags = tags.join(" ");

    let (app, _) = App::load()?;
    app.manager.restore().await?;
    let provider = app.provider(site)?;
    let filter = PostFilter::from_config(&app.config, site);
    let options = CollectOptions {
        max_pages: pages,
        per_page: limit.unwrap_or(provider.max_limit()),
    };
    let report = collect_query(
        provider.as_ref(),
        &filter,
        &tags,
        options,
        &CancellationToken::new(),
    )
    .await?;
    out!(
        "{}: {} post(s) from {} page(s); filtered out {} by rating, {} by blacklist",
        app.config.display_name(site),
        report.posts.len(),
        report.pages_fetched,
        report.rejected_by_rating,
        report.rejected_by_blacklist
    );
    if app.config.safe_mode && report.rejected_by_rating > 0 {
        out!("(Safe Mode is on: questionable and explicit posts are skipped)");
    }
    app.enqueue(report.posts, Some(tags)).await?;
    app.run_to_idle().await
}

async fn import(args: &[String]) -> Result<()> {
    let file = args
        .first()
        .ok_or_else(|| Error::InvalidConfig(USAGE.into()))?;
    let text = std::fs::read_to_string(file).map_err(|e| Error::io_path(file, e))?;
    let (entries, errors) = parse_batch_text(&text);
    for e in &errors {
        eprintln!("line {}: not a supported post URL: {}", e.line, e.text);
    }

    let (app, _) = App::load()?;
    app.manager.restore().await?;
    // A query line may start with a site name, as in `safebooru: blue_sky`;
    // otherwise it goes to Danbooru.
    for entry in entries {
        match entry {
            BatchEntry::Post { site, id, url } => {
                let provider = app.provider(site)?;
                match fetch_post(provider.as_ref(), id, Some(&url)).await? {
                    Some(post) if PostFilter::from_config(&app.config, site).allows(&post) => {
                        app.enqueue(vec![post], None).await?;
                    }
                    Some(_) => out!("{site} post {id}: filtered out by rating or blacklist"),
                    None => out!("{site} post {id}: not found"),
                }
            }
            BatchEntry::Query(line) => {
                let (site, tags) = split_site_prefix(&app.config, &line);
                let provider = app.provider(site)?;
                let filter = PostFilter::from_config(&app.config, site);
                let report = collect_query(
                    provider.as_ref(),
                    &filter,
                    tags,
                    CollectOptions::default(),
                    &CancellationToken::new(),
                )
                .await?;
                out!("{site} `{tags}`: {} post(s)", report.posts.len());
                app.enqueue(report.posts, Some(tags.to_owned())).await?;
            }
        }
    }
    app.run_to_idle().await
}

/// `safebooru: blue_sky` -> (Safebooru, "blue_sky"); no prefix -> Danbooru.
/// Only sites the config knows count, so `rating:safe` stays a tag.
fn split_site_prefix<'a>(config: &Config, line: &'a str) -> (Site, &'a str) {
    if let Some((head, tags)) = line.split_once(':')
        && let Ok(site) = head.trim().parse::<Site>()
        && config.all_sites().contains(&site)
    {
        return (site, tags.trim());
    }
    (Site::Danbooru, line)
}

/// `booru-dl sites`: every site with its status. `booru-dl sites <site>`:
/// its settings and how to get its credentials.
fn show_sites(which: Option<&str>) -> Result<()> {
    let paths = AppPaths::discover()?;
    let config = Config::load_or_default(&paths.config_file)?;
    let Some(which) = which else {
        out!("{:<14} {:<22} {:<8} STATUS", "ID", "NAME", "CONTENT");
        for site in config.all_sites() {
            let content = match sites::built_in(site).map(|i| i.content) {
                Some(ContentScope::Sfw) => "SFW",
                Some(ContentScope::Mixed) => "mixed",
                Some(ContentScope::Nsfw) => "NSFW",
                None => "custom",
            };
            out!(
                "{:<14} {:<22} {:<8} {}",
                site.as_str(),
                config.display_name(site),
                content,
                status_text(config.site_status(site))
            );
        }
        out!("\nSettings live in {}", paths.config_file.display());
        return Ok(());
    };

    let site: Site = which.parse()?;
    if config.engine(site).is_none() {
        return Err(Error::InvalidConfig(format!(
            "unknown site `{which}`. Run `booru-dl sites` for the list."
        )));
    }
    out!("{} ({site})", config.display_name(site));
    if let Some(url) = config.base_url(site) {
        out!("address:  {url}");
    }
    out!("status:   {}", status_text(config.site_status(site)));
    out!(
        "limits:   {} request(s)/s, burst {}, {} download(s) at once",
        config.requests_per_second(site),
        config.burst(site),
        config.max_connections(site)
    );
    let Some(info) = sites::built_in(site) else {
        return Ok(());
    };
    if !info.notes.is_empty() {
        out!("\n{}", info.notes);
    }
    match (info.access, info.credentials) {
        (Access::Open, _) | (_, None) => out!("\nNo account or API key is needed."),
        (_, Some(help)) => {
            out!("\nAPI key: {}", help.benefit);
            out!("Get it at {}", help.page_url);
            for (n, step) in help.steps.iter().enumerate() {
                out!("  {}. {step}", n + 1);
            }
            out!(
                "\nThen add to {}  (the file is kept private, mode 0600):\n\n[sites.{site}]",
                paths.config_file.display()
            );
            for field in help.fields {
                let key = match field {
                    sites::CredentialField::Username => "username",
                    sites::CredentialField::ApiKey => "api_key",
                    sites::CredentialField::UserId => "user_id",
                };
                out!("{key} = \"<{}>\"", field.label());
            }
        }
    }
    Ok(())
}

fn status_text(status: SiteStatus) -> &'static str {
    match status {
        SiteStatus::Ready => "ready",
        SiteStatus::Disabled => "turned off",
        SiteStatus::NeedsCredentials => "needs an API key",
        SiteStatus::Unknown => "not defined",
    }
}

async fn resume() -> Result<()> {
    let (app, _) = App::load()?;
    let started = app.manager.restore().await?;
    out!("resuming {started} item(s)");
    app.run_to_idle().await
}

async fn scan() -> Result<()> {
    let (app, _) = App::load()?;
    out!("scanning {}", app.config.base_dir.display());
    let report = app.manager.scan_library(CancellationToken::new()).await?;
    out!(
        "{} file(s): {} hashed, {} unchanged, {} removed, {} error(s)",
        report.files_seen,
        report.hashed,
        report.unchanged,
        report.removed,
        report.errors.len()
    );
    for (path, error) in report.errors.iter().take(10) {
        eprintln!("  {}: {error}", path.display());
    }
    Ok(())
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}
