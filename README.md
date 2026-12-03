# Daily Wisp

A lightweight native desktop app that combines a creator feed (YouTube and Twitch) with a small daily planner. It is built in Rust with a [Slint](https://slint.dev) UI and plays video in an embedded [mpv](https://mpv.io) player. The main goal is low CPU and RAM use while staying fast.

> Work in progress. Windows only for now (Linux is planned). Some code still uses the old name, Minimal Feed (`minimal-feed-*` crates).

## Features

**Feeds**
- YouTube: a chronological feed of the channels you follow, from RSS. You can import them from Takeout, a browser extension export, or a pasted list, or add a channel by link or @handle. Search runs through yt-dlp.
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
cargo run -p minimal-feed            # dev build
cargo build --release -p minimal-feed
```

The release build is a single exe with the C runtime linked in. `.cargo/config.toml` sets `rust-lld` as the linker and raises `RUST_MIN_STACK`, which rustc needs to compile the Slint-generated code.

Useful flags for testing: `--demo`, `--onboarding`, `--page <name>`, `--week-middle-east`, `--export <zip>`. Set `MF_THEME=<id>` to force a theme.

### Twitch

The Twitch login needs a Twitch app Client ID. Register a **Public** app at [dev.twitch.tv](https://dev.twitch.tv/console) and paste its Client ID in Settings, or set `BUNDLED_CLIENT_ID` in `crates/app/src/twitch_view.rs`.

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
