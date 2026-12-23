# Graph Report - R-Nsfw  (2026-12-23)

## Corpus Check
- 42 files · ~41,546 words
- Verdict: corpus is large enough that graph structure adds value.
- Unclassified: 5 file(s) not represented in the graph (top: .toml 2, (none) 2, .desktop 1)

## Summary
- 1260 nodes · 3405 edges · 43 communities (40 shown, 3 thin omitted)
- Extraction: 98% EXTRACTED · 2% INFERRED · 0% AMBIGUOUS · INFERRED: 63 edges (avg confidence: 0.85)
- Token cost: 0 input · 0 output

## Graph Freshness
- Built from commit: `f1d6b4d5`
- Run `git rev-parse HEAD` and compare to check if the graph is stale.
- Run `graphify update .` after code changes (no API cost).

## Community Hubs (Navigation)
- backend.rs
- Inner
- tests.rs
- Post
- job.rs
- gelbooru.rs
- settings.rs
- db.rs
- template.rs
- super
- e621.rs
- danbooru.rs
- main.rs
- filter.rs
- moebooru.rs
- raw.rs
- http.rs
- Site
- config.rs
- thumbs.rs
- scan.rs
- .paint_card
- batch.rs
- ratelimit.rs
- .load
- .as_str
- search.rs
- Snapshot
- models.rs
- providers/mod.rs
- DownloadStatus
- BooruProvider
- SearchQuery
- FakeProvider
- TokenBucket
- egui
- app.rs
- BooruDL
- parse_batch_text
- AppRun
- build_appimage.sh
- booru-dl

## God Nodes (most connected - your core abstractions)
1. `Site` - 87 edges
2. `Config` - 67 edges
3. `Post` - 51 edges
4. `Inner` - 36 edges
5. `GelbooruFamilyProvider` - 34 edges
6. `BooruProvider` - 32 edges
7. `Rule34VideoProvider` - 30 edges
8. `BooruApp` - 30 edges
9. `DownloadManager` - 29 edges
10. `Database` - 29 edges

## Surprising Connections (you probably didn't know these)
- `provider()` --calls--> `build_client()`  [INFERRED]
  tests/live_sites.rs → src/core/http.rs
- `safebooru_search_categories_and_autocomplete()` --calls--> `build_provider()`  [INFERRED]
  tests/live_safebooru.rs → src/core/providers/mod.rs
- `provider()` --calls--> `build_provider()`  [INFERRED]
  tests/live_sites.rs → src/core/providers/mod.rs
- `safebooru_search_categories_and_autocomplete()` --calls--> `build_client()`  [INFERRED]
  tests/live_safebooru.rs → src/core/http.rs
- `provider()` --references--> `Site`  [EXTRACTED]
  tests/live_sites.rs → src/core/models.rs

## Import Cycles
- 2-file cycle: `src/ui/app.rs -> src/ui/snapshot.rs -> src/ui/app.rs`
- 2-file cycle: `src/core/error.rs -> src/core/models.rs -> src/core/error.rs`

## Communities (43 total, 3 thin omitted)

### Community 0 - "backend.rs"
Cohesion: 0.08
Nodes (46): Frame, Runtime, AppPaths, BooruApp, Context, Instant, Into, Option (+38 more)

### Community 1 - "Inner"
Cohesion: 0.08
Nodes (40): AtomicBool, AtomicU8, F, MutexGuard, Notify, part_path, R, Sender (+32 more)

### Community 2 - "tests.rs"
Cohesion: 0.11
Nodes (52): default_template, downloadedrecord, FnOnce, hex, net, part_path(), a_gone_video_page_fails_without_retrying(), body() (+44 more)

### Community 3 - "Post"
Cohesion: 0.09
Nodes (40): ElementRef, path, scraper, Post, Option, String, Vec, Card (+32 more)

### Community 4 - "job.rs"
Cohesion: 0.07
Nodes (52): File, io, Md5, osstring, OwnedSemaphorePermit, read, exists(), free_path() (+44 more)

### Community 5 - "gelbooru.rs"
Cohesion: 0.09
Nodes (43): gelbooru_autocomplete_uses_autocomplete2(), gelbooru_json_without_posts_is_empty(), GELBOORU_MAX_LIMIT, gelbooru_wrapped_json_with_entities(), GelbooruFamilyProvider, http_errors_keep_status(), legacy_autocomplete_uses_autocomplete_php(), LEGACY_MAX_LIMIT (+35 more)

### Community 6 - "settings.rs"
Cohesion: 0.07
Nodes (44): booruapp, collections, command, pathtemplate, rating_color, Access, built_in(), BUILT_IN_SITES (+36 more)

### Community 7 - "db.rs"
Cohesion: 0.09
Nodes (36): Connection, Row, rusqlite, bad_stored_status_is_an_error_not_a_panic(), Database, dedup_by_id_or_md5(), dedup_prefers_exact_post_match(), downloaded_from_row() (+28 more)

### Community 8 - "template.rs"
Cohesion: 0.07
Nodes (41): max_name_bytes, clean(), long_filenames_keep_their_extension(), long_names_are_cut_on_char_boundary(), MAX_NAME_BYTES, String, sanitize_component(), sanitize_filename() (+33 more)

### Community 9 - "super"
Cohesion: 0.06
Nodes (36): downloader, Receiver, BatchStats, eta(), ItemStat, Rate, HashMap, Instant (+28 more)

### Community 10 - "e621.rs"
Cohesion: 0.10
Nodes (33): extension_from_url, autocomplete_needs_three_characters(), category_from_code(), category_from_name(), credentials_go_in_basic_auth_and_user_agent(), E621Provider, list(), MAX_LIMIT (+25 more)

### Community 11 - "danbooru.rs"
Cohesion: 0.10
Nodes (33): Deserialize, matchers, send_for_text, api_errors_carry_the_message(), autocomplete_uses_name_matches(), before_id_paging_and_basic_auth(), DanbooruProvider, debug_hides_api_key() (+25 more)

### Community 12 - "main.rs"
Cohesion: 0.10
Nodes (35): build_client, cancellationtoken, core, database, ExitCode, postfilter, providers, ratelimiters (+27 more)

### Community 13 - "filter.rs"
Cohesion: 0.13
Nodes (18): I, apply_counts_rejections(), Blacklist, categorized_tags_are_checked_too(), FilterOutcome, from_config_merges_blacklists_and_honors_safe_mode(), glob_match(), Pattern (+10 more)

### Community 14 - "moebooru.rs"
Cohesion: 0.14
Nodes (19): RawPost, autocomplete_filters_substring_matches(), category(), errors_are_reported(), MAX_LIMIT, MoebooruProvider, provider(), rating_from_code() (+11 more)

### Community 15 - "raw.rs"
Cohesion: 0.14
Nodes (24): BytesRef, BytesStart, events, hashmap, quick_xml, attributes(), check_response(), html_unescape() (+16 more)

### Community 16 - "http.rs"
Cohesion: 0.13
Nodes (24): header, HeaderMap, reqwest, api_message(), build_client(), client_builds_with_and_without_proxy(), CONNECT_TIMEOUT, is_transient() (+16 more)

### Community 17 - "Site"
Cohesion: 0.18
Nodes (12): Serialize, Config, Credentials, CustomSite, Debug, Default, Option, String (+4 more)

### Community 18 - "config.rs"
Cohesion: 0.11
Nodes (22): BTreeMap, directories, RangeInclusive, APP_NAME, CONCURRENCY_RANGE, CONFIG_FILE, CONFIG_MODE, CUSTOM_BURST (+14 more)

### Community 19 - "thumbs.rs"
Cohesion: 0.17
Nodes (21): filtertype, projectdirs, blur_removes_detail(), cache_dir(), cache_is_read_before_the_network(), cache_path(), decode(), decodes_and_shrinks() (+13 more)

### Community 20 - "scan.rs"
Cohesion: 0.14
Nodes (19): FnMut, fs, hashset, lock, md5_file, is_skipped(), PROGRESS_EVERY, CancellationToken (+11 more)

### Community 21 - ".paint_card"
Cohesion: 0.21
Nodes (10): Rect, BooruApp, post_tooltip(), rating_color(), rating_label(), Color32, Context, Response (+2 more)

### Community 22 - "batch.rs"
Cohesion: 0.19
Nodes (15): blacklist, rating, cancelled_collection_stops(), collect_query(), CollectOptions, collects_pages_by_id_and_filters(), fake(), fetch_post() (+7 more)

### Community 23 - "ratelimit.rs"
Cohesion: 0.16
Nodes (14): atomic, Hash, randomstate, backoff_grows_with_jitter_and_caps(), BucketState, MAX_RETRY_AFTER, random_unit(), random_unit_is_in_range_and_varies() (+6 more)

### Community 24 - ".load"
Cohesion: 0.18
Nodes (10): check_url(), custom_sites_round_trip_and_validate(), default_config_is_valid(), missing_file_gives_defaults_and_partial_file_fills_defaults(), old_style_site_sections_still_load(), Formatter, Path, Result (+2 more)

### Community 25 - ".as_str"
Cohesion: 0.26
Nodes (7): D, Err, Ok, S, Formatter, Result, Self

### Community 26 - "search.rs"
Cohesion: 0.15
Nodes (12): AUTOCOMPLETE_DELAY, CARD, IMAGE_SIDE, Duration, HashSet, Instant, Option, Result (+4 more)

### Community 27 - "Snapshot"
Cohesion: 0.17
Nodes (12): Tab, Context, Duration, Instant, Option, PathBuf, Self, String (+4 more)

### Community 28 - "models.rs"
Cohesion: 0.13
Nodes (10): fmt, serde, custom_sites_are_interned_and_validated(), CustomSiteId, DuplicatePolicy, intern(), MAX_SITE_ID_LEN, SidecarFormat (+2 more)

### Community 29 - "providers/mod.rs"
Cohesion: 0.16
Nodes (11): async_trait, danbooruprovider, e621provider, engine, gelboorufamilyprovider, moebooruprovider, rule34videoprovider, build_provider() (+3 more)

### Community 30 - "DownloadStatus"
Cohesion: 0.18
Nodes (7): FromStr, RatingFilter, DownloadStatus, .ALL, Rating, .ALL, Display

### Community 31 - "BooruProvider"
Cohesion: 0.23
Nodes (6): Send, BooruProvider, Debug, Option, Result, Vec

### Community 32 - "SearchQuery"
Cohesion: 0.20
Nodes (8): normalize_prefix(), Page, query_normalizes_whitespace(), Into, Self, String, SearchQuery, .DEFAULT_LIMIT

### Community 33 - "FakeProvider"
Cohesion: 0.24
Nodes (6): CollectReport, FakeProvider, post(), Mutex, Result, Vec

### Community 34 - "TokenBucket"
Cohesion: 0.32
Nodes (7): bucket_allows_burst_then_rate(), bucket_refills_while_idle(), RateLimiters, Arc, Mutex, Self, TokenBucket

### Community 35 - "egui"
Cohesion: 0.22
Nodes (9): arc, duration, egui, CJK_FONTS, Box, Context, Result, run() (+1 more)

### Community 36 - "app.rs"
Cohesion: 0.22
Nodes (9): downloadevent, mpsc, ERROR_TTL, MAX_TEXTURES, NOTICE_TTL, Duration, HashMap, Thumb (+1 more)

### Community 37 - "BooruDL"
Cohesion: 0.20
Nodes (9): API keys, AppImage, Being a good client, BooruDL, Build, Command line, Files, Install (+1 more)

### Community 38 - "parse_batch_text"
Cohesion: 0.33
Nodes (7): batch_text(), BatchEntry, BatchLineError, parse_batch_text(), parse_post_url(), Option, String

### Community 39 - "AppRun"
Cohesion: 0.40
Nodes (4): AppRun script, APPDIR, PATH, XDG_DATA_DIRS

## Knowledge Gaps
- **65 isolated node(s):** `booru-dl`, `build_appimage.sh script`, `SOURCE_DATE_EPOCH`, `MAX_REQUESTS_PER_SECOND`, `APP_NAME` (+60 more)
  These have ≤1 connection - possible missing edges or undocumented components. (Counts symbols only; 292 node(s) total have ≤1 connection when file, concept and rationale nodes are included.)
- **3 thin communities (<3 nodes) omitted from report** — run `graphify query` to explore isolated nodes.

## Suggested Questions
_Questions this graph is uniquely positioned to answer:_

- **Why does `Site` connect `Site` to `backend.rs`, `Inner`, `Post`, `job.rs`, `gelbooru.rs`, `settings.rs`, `db.rs`, `e621.rs`, `danbooru.rs`, `main.rs`, `filter.rs`, `moebooru.rs`, `http.rs`, `config.rs`, `thumbs.rs`, `ratelimit.rs`, `.as_str`, `search.rs`, `models.rs`, `providers/mod.rs`, `DownloadStatus`, `BooruProvider`, `FakeProvider`, `TokenBucket`, `parse_batch_text`?**
  _High betweenness centrality (0.199) - this node is a cross-community bridge._
- **Why does `Post` connect `Post` to `backend.rs`, `Inner`, `job.rs`, `gelbooru.rs`, `settings.rs`, `db.rs`, `template.rs`, `e621.rs`, `danbooru.rs`, `main.rs`, `filter.rs`, `moebooru.rs`, `Site`, `.paint_card`, `batch.rs`, `models.rs`, `DownloadStatus`, `BooruProvider`, `FakeProvider`?**
  _High betweenness centrality (0.116) - this node is a cross-community bridge._
- **Why does `Config` connect `Site` to `backend.rs`, `Inner`, `TokenBucket`, `app.rs`, `settings.rs`, `template.rs`, `super`, `main.rs`, `filter.rs`, `http.rs`, `config.rs`, `.paint_card`, `ratelimit.rs`, `.load`, `search.rs`, `models.rs`, `providers/mod.rs`, `DownloadStatus`?**
  _High betweenness centrality (0.109) - this node is a cross-community bridge._
- **What connects `booru-dl`, `build_appimage.sh script`, `SOURCE_DATE_EPOCH` to the rest of the system?**
  _65 weakly-connected nodes found - possible documentation gaps or missing edges._
- **Should `backend.rs` be split into smaller, more focused modules?**
  _Cohesion score 0.07766599597585513 - nodes in this community are weakly interconnected._
- **Should `Inner` be split into smaller, more focused modules?**
  _Cohesion score 0.08198757763975155 - nodes in this community are weakly interconnected._
- **Should `tests.rs` be split into smaller, more focused modules?**
  _Cohesion score 0.11381074168797954 - nodes in this community are weakly interconnected._