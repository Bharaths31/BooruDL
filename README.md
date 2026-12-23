# BooruDL

A Linux desktop app to search, preview and batch-download images and videos
from booru sites. Pure Rust (no OpenSSL; SQLite bundled), shipped as one
AppImage.

- **Search & Preview**: tag search with autocomplete, rating filters, a
  thumbnail grid (cached on disk; NSFW thumbnails can be blurred), queue the
  selected posts or every match across many pages.
- **Download Queue**: parallel downloads with pause, resume, retry and
  cancel. Interrupted files resume where they stopped, even after a restart.
  Every file is checked against the site's MD5 before it is moved into place.
- **No duplicates**: posts and files already downloaded, already queued, or
  already in your download folder (see *Scan library*) are skipped.
- **Settings**: download folder, file name template with live preview,
  duplicate policy, `.txt`/`.json` sidecars, blacklists, proxy, and per-site
  API keys, with help on how to get each key.
- **Safe Mode** is on by default: only General and Sensitive posts are shown
  or downloaded until you turn it off.

## Sites

| Site | API key | Notes |
|---|---|---|
| Danbooru | optional | Without a key, searches combine at most 2 tags |
| Gelbooru | **required** | |
| Rule34.xxx | **required** | |
| Safebooru, Xbooru, TBIB, HypnoHub | no | |
| yande.re, Konachan.net, Sakugabooru | no | No artist/character data: those template tokens use their fallback |
| e621, e926 | optional | 1 request/s; your user name is added to the User-Agent, as e621 asks |
| rule34video.com | no | No API: pages are read like a browser. One tag, `category:<name>` or `artist:<name>` per search; no autocomplete |

Other sites running Danbooru, Gelbooru, Moebooru or e621 software can be
added under *Settings → Custom sites*.

## API keys

Open *Settings → Sites and API keys*, expand the site, and fill in the
fields. Each site's panel shows the same steps as below. Keys are stored in
`~/.config/booru-dl/config.toml`, which is always written readable only by
you (mode `0600`).

- **Danbooru**: log in, open your profile
  (<https://danbooru.donmai.us/profile>), click *Generate API key*, then
  enter the key and your exact user name.
- **Gelbooru**: log in, open *My Account → Options*
  (<https://gelbooru.com/index.php?page=account&s=options>), and copy the
  `api_key` and `user_id` values under *API Access Credentials*.
- **Rule34.xxx**: same as Gelbooru, at
  <https://rule34.xxx/index.php?page=account&s=options>.
- **e621 / e926**: log in, open *Account → My profile*, click *Manage API
  Access* and generate a key, then enter it with your user name.

## Install

Download `BooruDL-x86_64.AppImage`, then:

```sh
chmod +x BooruDL-x86_64.AppImage
./BooruDL-x86_64.AppImage
```

The AppImage needs a desktop with OpenGL (X11 or Wayland). The folder
picker uses the XDG desktop portal, present on KDE, GNOME and most others.

## Command line

The same binary also works without a window:

```sh
booru-dl get safebooru --pages 3 blue_sky   # search, queue and download
booru-dl import list.txt                     # one query or post URL per line
booru-dl resume                              # finish the saved queue
booru-dl scan                                # hash files already downloaded
booru-dl sites [site]                        # site status and key help
booru-dl status                              # paths and queue counts
```

In an import file, a query line may start with a site, as in
`yandere: rating:s scenery`; otherwise it goes to Danbooru. Post URLs of the
built-in sites are recognized as they are.

## Files

| What | Where |
|---|---|
| Settings and API keys | `~/.config/booru-dl/config.toml` |
| Queue and download history | `~/.local/share/booru-dl/booru-dl.sqlite3` |
| Thumbnail cache | `~/.cache/booru-dl/thumbs/` |
| Downloads | `~/Downloads/booru-dl/` by default |

The default file name template is
`{base_dir}/{site}/{rating}/{artist}/{id}_{md5}.{ext}`. Tokens:
`{base_dir} {site} {rating} {artist} {character} {copyright} {id} {md5}
{ext} {query}`.

## Build

Needs Rust 1.85 or newer.

```sh
cargo build --release          # target/release/booru-dl
cargo test                     # offline tests
cargo test -- --ignored        # also the tests that talk to real sites
```

### AppImage

```sh
scripts/build_appimage.sh      # writes dist/BooruDL-x86_64.AppImage
```

The script builds the release binary, assembles `dist/BooruDL.AppDir`
(binary, `AppRun`, `.desktop` file, icon) and packs it with `appimagetool`.
It uses `$APPIMAGETOOL` or `appimagetool` from `PATH`, and otherwise
downloads the official build once into `~/.cache/booru-dl-build/` (set
`APPIMAGETOOL_SHA256` to verify it). `APPDIR_ONLY=1` stops after the AppDir,
which you can run directly with `dist/BooruDL.AppDir/AppRun`. File times are
pinned to `SOURCE_DATE_EPOCH`, so rebuilding the same source gives the same
image.

## Being a good client

Every site has its own request budget (2 requests/s by default, 1 for e621,
Moebooru sites and rule34video), and the app backs off on HTTP 429 and 503.
rule34video is read only through paths its `robots.txt` allows. Please keep
the limits low and respect each site's terms.
