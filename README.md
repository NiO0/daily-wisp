# Daily Wisp

A lightweight native desktop app that combines a creator feed (YouTube and Twitch) with a small daily planner. It is built in Rust with a [Slint](https://slint.dev) UI and plays video in an embedded [mpv](https://mpv.io) player. The main goal is low CPU and RAM use while staying fast.

> Work in progress. Windows only for now (Linux is planned). The app was called Minimal Feed until December 2026; on first start it moves the old data folder, database and saved Twitch login to the new name.

## Features

**Feeds**
- YouTube: a chronological feed of the channels you follow, from RSS. You can import them from Takeout, a browser extension export, or a pasted list, or add a channel by link or @handle. Search runs through RustyPipe, with yt-dlp as the backup.
- Twitch: log in to sync your follows, see live status, and find channels.
- A built-in player (mpv with the [ModernZ](https://github.com/Samillion/ModernZ) controls) that has a quality selector, YouTube chapters, a mini player and a disk cache that adapts to free space.
- Music: YouTube Music and internet radio ([radio-browser](https://www.radio-browser.info)), played inside the app.

**Planner modules** (each one can be switched on or off in Settings)
- Tasks and a home page that changes by day
- Workouts: sets, reps, tempo and one difficulty variable per exercise, with progression suggestions
- Groceries: list by aisle, staples, shopping mode, past trips
- Focus timer
- Calendar: month view, agenda, reminders, national holidays
- Diary: shelves of games, books, movies and TV shows with covers fetched automatically and dated journal entries

**General**
- Themes, interface scaling, and a Western or Middle Eastern week layout
- Onboarding wizard, data export (zip), and per-module data deletion
- Momentum scrolling and Windows media session integration

## Requirements

- Windows 10/11 (x64)
- [Rust](https://rustup.rs) stable (MSVC toolchain)
- **mpv** and **yt-dlp** at runtime. The app checks for both and offers to install them.

## Build and run

```sh
cargo run -p daily-wisp              # dev build
cargo build --release -p daily-wisp
```

### Media edition

A second version with only the media modules (YouTube, Twitch, Music), for testing speed and performance. It shares the database with the full app.

```sh
cargo run -p daily-wisp -- --media
```

Or copy the exe as `daily-wisp-media.exe`: any exe whose name ends in `-media` starts as the media edition.

### YouTube search

Both editions search YouTube with [RustyPipe](https://crates.io/crates/rustypipe) (YouTube's own API on one shared client and a small Tokio runtime), with yt-dlp as the backup:

- Results arrive page by page: the first page fills the grid, more pages load on scroll.
- Filters: upload date, length and sort (chips next to the results).
- The first page of each search is cached in SQLite (`ytsearch_cache`) with stale-while-revalidate: fresh for 1 hour, then shown at once while YouTube is asked again, dropped after 7 days. Change these with the settings `ytsearch_fresh_secs` / `ytsearch_max_age_secs`, or for one run with `--search-fresh <secs>` / `--search-max-age <secs>`.
- If RustyPipe's first page fails (YouTube changed something RustyPipe doesn't handle yet), yt-dlp runs the same search with the same filters: one page of 24 videos, a few seconds, not cached. The results line then ends in "via yt-dlp". A later page that fails is not handed to yt-dlp, which can't continue RustyPipe's pages; scrolling asks RustyPipe again.
- The results line and stderr show the timings (`yt search …: network N ms, since Enter N ms`). `--search-backend ytdlp` searches with yt-dlp only.

In both editions, typing in the search pill shows **local matches** at once: videos from earlier searches and your followed channels' YouTube videos (table `ytsearch_videos`, an FTS5 index with prefix indexes). Each keystroke takes a few milliseconds and sends nothing to YouTube; Enter searches YouTube, and the local matches stay until its results replace them. Every result card the app receives is added, nothing is fetched just to fill it, and it keeps the 100,000 most recently seen videos (about 36 MB).

The release build is a single exe with the C runtime linked in, and opens no console window (a debug build keeps it for the log; a release build still writes the log to a redirected stderr, e.g. `Start-Process daily-wisp.exe -RedirectStandardError log.txt`). `.cargo/config.toml` sets `rust-lld` as the linker and raises `RUST_MIN_STACK`, which rustc needs to compile the Slint-generated code.

Useful flags for testing: `--demo`, `--onboarding`, `--page <name>`, `--week-middle-east`, `--export <zip>`. Set `MF_THEME=<id>` to force a theme.

### Twitch

The app ships its own Twitch Client ID (a **Public** app, so there is no secret), set as `BUNDLED_CLIENT_ID` in `crates/app/src/twitch_view.rs`. Users only press Connect and enter the code Twitch shows. A Client ID saved in the setting `twitch_client_id` overrides the built-in one. If `BUNDLED_CLIENT_ID` is empty, the app asks each user to register their own app at [dev.twitch.tv](https://dev.twitch.tv/console) and paste its Client ID.

## Project layout

```
crates/
  app/        Slint UI (ui/*.slint), views, mpv embedding, build script
  core/       storage (SQLite), feeds, YouTube/Twitch, yt-dlp, player, audio, data export
  tasks/ workouts/ groceries/ focus/ calendar/ diary/ music/   optional modules
ui/           design tokens (tokens.json is read by the build) and HTML mockups
handover-rust-feed-app.md   design brief and progress log
```

Modules share one SQLite database but never touch each other's tables. See section 18 of the handover document.

## Third-party

- ModernZ (LGPL-2.1): `crates/app/mpv/scripts/modernz.lua`, license in `crates/app/mpv/licenses/`
