//! Daily Wisp desktop app (Slint UI over the UI-agnostic core).
//!
//! `daily-wisp --demo` runs on an in-memory database seeded with sample tasks and videos.
//! `--page youtube` (or twitch, workouts, groceries, calendar, diary, music, downloads, settings) opens on that page. `--grocery-day` (with `--demo`)
//! makes today grocery day. `--shopping` opens shopping mode; `--type <text>` types into the groceries add field
//! (suggestions show); `--focus-start` starts the focus timer (testing).
//! `--import <file>` opens the YouTube import review for a Takeout ZIP or subscriptions export.
//! `--play <url>` opens a video in the player on the YouTube page (testing, since clicks cannot be scripted);
//! with `--page home` it plays in the mini player instead. `--channel <id>` gives it that YouTube channel (the
//! Follow button shows when the channel is not in the list), `--follow` presses Follow, `--download` presses Download,
//! and `--mini` presses Back once it plays (the video goes on in the mini player).
//! `--find <words>` opens Twitch's "Find channels" and searches for the words (testing).
//! `--search <words>` runs the Twitch page's search pill (live streams) for the words (testing).
//! `--add <link>` adds the YouTube channel behind a link or @handle, like the "Add channel" field (testing).
//! `--remove <channel id>` selects that YouTube channel and asks to remove it; with `--yes` it removes it (testing).
//! `--exercise new` (or an exercise id) opens the Workouts page with the add / edit form open (testing).
//! `--day YYYY-MM-DD` makes the planner pages treat that date as today; `--next-day-in N` moves "today" on by one day
//! after N seconds, as midnight does (testing); `--week-day N` (0 Monday) opens
//! that day of the week's plan; `--apply <exercise id>` presses Apply on its progression proposal; `--history <exercise id>` opens its row in the Progress
//! card (testing).
//! `--select YYYY-MM-DD` opens the Calendar page on that day; `--cal-add` opens its add dialog; `--agenda` opens the
//! Agenda view; `--clock HH:MM` sets the calendar's time of day, for its reminders (testing).
//! `--week-middle-east` picks the Saturday-first week (Friday off) in Settings, Week card (testing).
//! `--data-delete workouts` opens Settings, Data with that module chosen and the confirmation shown; with `--yes` it
//! deletes. `--export <file.zip>` exports everything to that file (testing).
//! `--off youtube,focus` turns those modules off before start-up; `--edit-schedule N` opens Settings with row N's
//! schedule editor open (3 groceries, 4 focus timer) (testing).
//! `--diary-open game` (or book, movie, show) opens the Diary page with the current one of that kind open (testing).
//! `--diary-add game "Hollow Knight"` (or book, movie, show) opens the add dialog with that title and its found covers
//! (testing). `--diary-shelves game,movie,show` sets which Diary shelves show, as Settings does (testing).
//! `--music-tab radio`, `--music-search "<words>"`, `--music-mood N` (radio mood chip) and `--music-play <video id>` drive the
//! Music page (testing; `--page music` opens it).
//! `--download-dir <folder>` saves downloads in that folder, as "Change…" on the Downloads page does (testing).
//! `--mpv-missing` shows the mpv check as if mpv were not installed (screenshots of Settings and the wizard).
//! `--onboarding` opens the first-run setup wizard (a new database opens it by itself).
//! `--steps` opens the setup steps that the YouTube and Twitch prompts open while nothing is followed (testing).

// Release builds open no console window next to the app (user's request, 9 Dec 2026); debug builds keep it for
// the log. The log still reaches a redirected stderr (`Start-Process -RedirectStandardError`). Every program
// the app starts (yt-dlp, mpv, winget) already runs with CREATE_NO_WINDOW, so none opens a console of its own.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod calendar;
mod chime;
mod day;
mod deck;
mod deck_view;
mod diary_view;
mod downloads_view;
mod feed_view;
mod focus_view;
mod groceries_view;
mod import_view;
mod job;
mod media_session;
mod mpv_skin;
mod music_view;
mod onboarding_view;
mod player_setup;
mod player_view;
mod secret;
mod settings_view;
mod spine_text;
mod spring;
mod thumb_view;
mod twitch_view;
mod video_surface;
mod workouts_view;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use daily_wisp_core::marks::MarkSource;
use daily_wisp_core::{downloads, schedule, search_cache, yt_search, Channel, Item, ItemKind, Platform, Store};
use daily_wisp_tasks::{self as tasks, Category, NewTask};
use daily_wisp_calendar as calendar_module;
use daily_wisp_diary as diary;
use daily_wisp_focus as focus;
use daily_wisp_groceries as groceries;
use daily_wisp_music as music;
use daily_wisp_workouts as workouts;

slint::include_modules!();

fn data_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("XDG_DATA_HOME"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("DailyWisp");
    // The app was called Minimal Feed until 4 Dec 2026: move its folder once so the data carries over.
    let old = base.join("MinimalFeed");
    if !dir.exists() && old.is_dir() {
        let _ = std::fs::rename(&old, &dir);
    }
    dir
}

/// Renames the database from its Minimal Feed name (and its WAL/SHM files) once.
fn migrate_db_name(dir: &std::path::Path) {
    if dir.join("daily-wisp.db").exists() {
        return;
    }
    for ext in ["db", "db-wal", "db-shm"] {
        let old = dir.join(format!("minimal-feed.{ext}"));
        if old.exists() {
            let _ = std::fs::rename(&old, dir.join(format!("daily-wisp.{ext}")));
        }
    }
}

fn local_today() -> time::Date {
    time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc()).date()
}

/// `YYYY-MM-DD`
fn parse_date(s: &str) -> Option<time::Date> {
    let mut parts = s.splitn(3, '-').map(str::parse::<i32>);
    let (y, m, d) = (parts.next()?.ok()?, parts.next()?.ok()?, parts.next()?.ok()?);
    time::Date::from_calendar_date(y, time::Month::try_from(u8::try_from(m).ok()?).ok()?, u8::try_from(d).ok()?).ok()
}

fn seed_demo(store: &Store, today: time::Date) -> Result<(), daily_wisp_core::Error> {
    let day = |offset: i64| (today + time::Duration::days(offset)).to_string();
    let samples = [
        ("Finish Q4 slide deck", Category::Work, 1, "Merge the metrics from Lina, add the hiring plan slide, send to Omar before Monday standup.", day(2)),
        ("Book dentist appointment", Category::Lifestyle, 2, "Call the clinic on Al Olaya St. Ask for a Saturday morning slot if possible.", day(0)),
        ("Finish Elden Ring DLC boss", Category::Entertainment, 3, "Messmer, phase 2. Try the bleed build with the frost pot.", day(5)),
        ("Reply to landlord", Category::Lifestyle, 2, "About the AC service visit.", day(0)),
        ("Review PR #482", Category::Work, 1, "Feed cache eviction.", day(0)),
    ];
    for (title, category, priority, body, due) in samples {
        let t = NewTask { title: title.into(), body: body.into(), category, priority, due_date: Some(due) };
        tasks::add(store, &t, deck_view::unix_now())?;
    }
    Ok(())
}

/// A few followed channels with recent videos, so the YouTube and Twitch pages have something to show offline.
fn seed_demo_feed(store: &mut Store, now: i64) -> Result<(), daily_wisp_core::Error> {
    let videos = [
        ("UCsXVk37bltHxD1rDPwtNM8Q", "Kurzgesagt – In a Nutshell", "What Happens If You Fall Into a Black Hole?", 2, Some(752)),
        ("UCdemoMisa0000000000000a", "Japanese Ammo with Misa", "Every Japanese Particle Explained in One Video (は, が, を, に, で, へ, と, も, の, や…)", 3, Some(3858)),
        ("UCdemoEasyFrench00000000", "Easy French", "Que pensent les Parisiens du métro ? | Easy French 214", 5, Some(1085)),
        ("UC68TLK0mAEzUyHx5x5k-S1Q", "Jeff Nippard", "The Smartest Way To Do Push-Ups (Progression Plan)", 26, Some(887)),
        ("UCdemoRagnarok000000000a", "Ragnarok Throwback", "Prontera Night Market Ambience (3 hours)", 30, Some(10_800)),
        ("UCBa659QWEk1AI4Tg--mrJ2A", "Tom Scott", "Lateral: Why do buses come in threes?", 50, Some(2472)),
        ("UCdemoEasyFrench00000000", "Easy French", "Le subjonctif en 60 secondes", 60, Some(58)),
        ("UCsXVk37bltHxD1rDPwtNM8Q", "Kurzgesagt – In a Nutshell", "The Most Dangerous Weapon Is Not Nuclear", 200, Some(731)),
        ("UC68TLK0mAEzUyHx5x5k-S1Q", "Jeff Nippard", "Science-Based Full Body Workout (Free Program)", 400, Some(1203)),
        ("UCdemoMisa0000000000000a", "Japanese Ammo with Misa", "JLPT N4 Grammar Review", 700, None),
    ];
    let mut items = Vec::new();
    for (i, (channel, name, title, hours_ago, duration)) in videos.into_iter().enumerate() {
        store.upsert_channel(&Channel { platform: Platform::YouTube, external_id: channel.into(), name: name.into() }, now)?;
        let id = format!("demo{i:07}");
        items.push(Item {
            platform: Platform::YouTube,
            external_id: id.clone(),
            channel_id: channel.into(),
            channel_name: name.into(),
            title: title.into(),
            description: String::new(),
            published_at: now - hours_ago * 3600,
            kind: if duration == Some(58) { ItemKind::Short } else { ItemKind::Upload },
            url: format!("https://www.youtube.com/watch?v={id}"),
            thumbnail_url: None,
            duration_secs: duration,
            seen: false,
            fetched_at: now,
        });
    }
    store.upsert_items(&items)?;
    // Real avatar URLs for two channels, so the demo shows logos next to the letter fallbacks.
    store.set_channel_avatar(
        Platform::YouTube,
        "UCsXVk37bltHxD1rDPwtNM8Q",
        "https://yt3.googleusercontent.com/ytc/AIdro_n1Ribd7LwdP_qKtqWL3ZDfIgv9M1d6g78VwpHGXVR2Ir4=s88-c-k-c0x00ffffff-no-rj",
    )?;
    store.set_channel_avatar(
        Platform::YouTube,
        "UCBa659QWEk1AI4Tg--mrJ2A",
        "https://yt3.googleusercontent.com/WxHs0Jf1Jp_4ZU84wxnRL0owNHkzaLUEiD-GIfgCrVjZ0JhgriPTdPfGrkf-U7zwIs5zQl9ccg=s88-c-k-c0x00ffffff-no-rj",
    )?;

    // Twitch: followed channels with past broadcasts (twitch_view adds sample live streams).
    let vods = [
        ("demo-shroud", "Shroud", "Ranked grind + viewer games", 2, 6 * 3600 + 41 * 60 + 10),
        ("demo-kaz", "MinecraftBuilds_Kaz", "Day 40: The cathedral roof (finally)", 26, 4 * 3600 + 12 * 60 + 55),
        ("demo-gdq", "gamesdonequick", "Awesome Games Done Quick — Highlights", 74, 2 * 3600 + 3 * 60 + 44),
        ("demo-kiwo", "kiwo", "Drawing your OCs (submissions open)", 98, 3 * 3600 + 20 * 60 + 1),
    ];
    let mut items = Vec::new();
    for (i, (channel, name, title, hours_ago, duration)) in vods.into_iter().enumerate() {
        store.upsert_channel(&Channel { platform: Platform::Twitch, external_id: channel.into(), name: name.into() }, now)?;
        items.push(Item {
            platform: Platform::Twitch,
            external_id: format!("demo-vod-{i}"),
            channel_id: channel.into(),
            channel_name: name.into(),
            title: title.into(),
            description: String::new(),
            published_at: now - hours_ago * 3600,
            kind: ItemKind::Vod,
            url: format!("https://www.twitch.tv/videos/{}", 2_000_000_000 + i),
            thumbnail_url: None,
            duration_secs: Some(duration),
            seen: false,
            fetched_at: now,
        });
    }
    store.upsert_items(&items)?;
    Ok(())
}

/// The player's Follow button adds the playing video's channel on the page it was opened from.
fn install_follow(
    ui: &MainWindow,
    player: Rc<RefCell<player_view::PlayerView>>,
    feed: Option<Rc<RefCell<feed_view::FeedView>>>,
    twitch: Option<Rc<RefCell<twitch_view::TwitchView>>>,
) {
    let weak = ui.as_weak();
    ui.global::<Player>().on_follow(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some((page, id, name)) = player.borrow().follow_target() else { return };
        let saved = match (page, &feed, &twitch) {
            (2, _, Some(twitch)) => twitch_view::follow(twitch, &id, &name),
            (2, _, None) => false,
            (_, Some(feed), _) => feed_view::follow(feed, &id, &name),
            (_, None, _) => false,
        };
        if saved {
            ui.global::<Player>().set_follow_state(2);
        }
    });
}

/// When yt-dlp was last updated (unix seconds).
const YTDLP_CHECKED_KEY: &str = "ytdlp_checked_at";

/// Where the app keeps its own yt-dlp (core `ytdlp::install_own`, the fast-starting folder build): local
/// app data, since programs don't belong in the roaming profile.
fn ytdlp_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(|d| PathBuf::from(d).join("DailyWisp"))
        .unwrap_or_else(data_dir)
        .join("yt-dlp")
}

/// Updates yt-dlp on a thread, at most once a day: it breaks when YouTube changes (handover 9). The time is
/// saved first, so a failing update is not retried on every start. The app's own copy is fetched at once
/// while it has none (the first start with it, or after a failed download).
fn update_ytdlp(store: &Store) {
    let now = deck_view::unix_now();
    let checked = store.setting(YTDLP_CHECKED_KEY).ok().flatten().and_then(|t| t.parse::<i64>().ok()).unwrap_or(0);
    let due = now - checked >= 24 * 3600 || daily_wisp_core::ytdlp::own_missing();
    if !due || store.set_setting(YTDLP_CHECKED_KEY, &now.to_string()).is_err() {
        return;
    }
    std::thread::spawn(|| match daily_wisp_core::ytdlp::update() {
        Ok(done) => eprintln!("yt-dlp update: {done}"),
        Err(e) => eprintln!("yt-dlp update failed: {e}"),
    });
}

/// The media edition: YouTube, Twitch and Music only, with RustyPipe search. `--media`, or an exe whose
/// name ends in `-media` (a copy named daily-wisp-media.exe) or `-media-lite` (the release without libmpv).
fn media_edition() -> bool {
    std::env::args().any(|a| a == "--media")
        || std::env::current_exe()
            .ok()
            .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_lowercase()))
            .is_some_and(|s| s.ends_with("-media") || s.ends_with("-media-lite"))
}

/// `--search-backend ytdlp|rustypipe` picks the YouTube search path; otherwise the media edition uses RustyPipe.
fn search_backend(media: bool) -> feed_view::SearchBackend {
    match std::env::args().skip_while(|a| a != "--search-backend").nth(1).as_deref() {
        Some("ytdlp") => feed_view::SearchBackend::YtDlp,
        Some("rustypipe") => feed_view::SearchBackend::RustyPipe,
        _ if media => feed_view::SearchBackend::RustyPipe,
        _ => feed_view::SearchBackend::YtDlp,
    }
}

/// Search cache expiry from Settings, with `--search-fresh <secs>` / `--search-max-age <secs>` for this run.
fn search_expiry(store: &Store) -> search_cache::Expiry {
    let mut e = search_cache::Expiry::from_settings(store);
    let flag = |name: &str| std::env::args().skip_while(|a| a != name).nth(1).and_then(|v| v.parse::<i64>().ok());
    if let Some(v) = flag("--search-fresh") {
        e.fresh_secs = v.max(0);
    }
    if let Some(v) = flag("--search-max-age") {
        e.max_age_secs = v.max(0);
    }
    e.max_age_secs = e.max_age_secs.max(e.fresh_secs);
    e
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let demo = std::env::args().any(|a| a == "--demo");
    let media = media_edition();
    let today = local_today();
    // Before anything looks for yt-dlp (the setup check, lookups, mpv's PATH).
    daily_wisp_core::ytdlp::set_own_dir(ytdlp_dir());

    let db_path = (!demo).then(|| {
        let dir = data_dir();
        migrate_db_name(&dir);
        dir.join("daily-wisp.db")
    });
    let mut store = match &db_path {
        None => Store::open_in_memory()?,
        Some(path) => {
            std::fs::create_dir_all(data_dir())?;
            Store::open(path)?
        }
    };
    tasks::enable(&mut store)?;
    workouts::enable(&mut store)?;
    groceries::enable(&mut store)?;
    focus::enable(&mut store)?;
    calendar_module::enable(&mut store)?;
    diary::enable(&mut store)?;
    music::enable(&mut store)?;
    search_cache::enable(&mut store)?;
    downloads::enable(&mut store)?;
    // Before anything is stored: a new database opens the setup wizard (`--onboarding` forces it). The
    // media edition skips it: its wizard would offer planner modules it does not load.
    let first_run =
        std::env::args().any(|a| a == "--onboarding") || (!demo && !media && onboarding_view::first_run(&store));
    if demo {
        seed_demo(&store, today)?;
        workouts_view::seed_demo(&store, today)?;
        // `--demo --grocery-day` makes today grocery day, so the home page shows both widgets.
        groceries_view::seed_demo(&store, today, std::env::args().any(|a| a == "--grocery-day"))?;
        focus_view::seed_demo(&store, today)?;
        calendar::seed_demo(&store, today)?;
        // `--demo --diary-empty`: no diary items, so the open area shows the inline add form.
        if !std::env::args().any(|a| a == "--diary-empty") {
            diary_view::seed_demo(&store, today)?;
        }
        music::seed_demo(&store, deck_view::unix_now())?;
        seed_demo_feed(&mut store, deck_view::unix_now())?;
    }
    if let Some(keys) = std::env::args().skip_while(|a| a != "--diary-shelves").nth(1) {
        let wanted: Vec<diary::Kind> = keys.split(',').filter_map(diary::Kind::from_key).collect();
        // On first, so the last one switched off is never one still wanted.
        for kind in diary::Kind::ALL.into_iter().filter(|k| wanted.contains(k)).chain(diary::Kind::ALL.into_iter().filter(|k| !wanted.contains(k))) {
            diary::set_shelf(&store, kind, wanted.contains(&kind))?;
        }
    }

    let low_memory = settings_view::low_memory(&store);
    settings_view::select_renderer(low_memory)?;
    let ui = MainWindow::new()?;
    if media {
        ui.global::<Modules>().set_media_only(true);
        ui.set_page(1);
    }
    if let Some(page) = std::env::args().skip_while(|a| a != "--page").nth(1) {
        ui.set_page(match page.as_str() { "youtube" => 1, "twitch" => 2, "workouts" => 3, "groceries" => 4, "calendar" => 5, "diary" => 6, "music" => 7, "downloads" => 8, "settings" => 9, _ => 0 });
    }
    let store = Rc::new(store);
    // The one midnight timer (handover 17); `--day` shifts it for testing.
    let day = day::Today::new(std::env::args().skip_while(|a| a != "--day").nth(1).and_then(|d| parse_date(&d)).unwrap_or(today));
    if let Some(secs) = std::env::args().skip_while(|a| a != "--next-day-in").nth(1).and_then(|s| s.parse().ok()) {
        let day = day.clone();
        slint::Timer::single_shot(std::time::Duration::from_secs(secs), move || day.set(day.get() + time::Duration::days(1)));
    }
    // The home page's task deck; the media edition has no home page.
    let _deck = if media { None } else { Some(deck_view::install(&ui, store.clone(), &day)?) };
    settings_view::install(&ui, store.clone(), low_memory);
    let _mpv_check = (!std::env::args().any(|a| a == "--mpv-missing")).then(|| player_setup::install(&ui, store.clone()));
    let clock = std::env::args().skip_while(|a| a != "--clock").nth(1).and_then(|t| {
        let (h, m) = t.split_once(':')?;
        time::Time::from_hms(h.parse().ok()?, m.parse().ok()?, 0).ok()
    });
    if let Some(ids) = std::env::args().skip_while(|a| a != "--off").nth(1) {
        for id in ids.split(',') {
            schedule::set_enabled(&store, id, false)?;
        }
    }
    // Modules that are off are not loaded (handover 18.3). The planner modules can be loaded later, when
    // turned on in Settings; each installer keeps what it loads alive for the rest of the run.
    let on = |i: usize| schedule::enabled(&store, settings_view::MODULES[i].0);
    // The media edition never loads the planner modules (workouts, groceries, focus, calendar, diary).
    let planner = |i: usize| !media && on(i);
    let loaded = [on(0), on(1), planner(2), planner(3), planner(4), planner(5), planner(6), on(7)];
    let keep: Rc<RefCell<Vec<Box<dyn std::any::Any>>>> = Rc::default();
    let installers: Vec<Option<settings_view::Installer>> = vec![
        None,
        None,
        Some(Box::new({
            let (ui, store, day) = (ui.as_weak(), store.clone(), day.clone());
            move || {
                if let Some(ui) = ui.upgrade() {
                    workouts_view::install(&ui, store.clone(), &day);
                }
            }
        })),
        Some(Box::new({
            let (ui, store, day) = (ui.as_weak(), store.clone(), day.clone());
            move || {
                if let Some(ui) = ui.upgrade() {
                    groceries_view::install(&ui, store.clone(), &day);
                }
            }
        })),
        Some(Box::new({
            let (ui, store, day) = (ui.as_weak(), store.clone(), day.clone());
            move || {
                if let Some(ui) = ui.upgrade() {
                    let home = ui.get_page() == 0;
                    focus_view::install(&ui, store.clone(), &day, home);
                }
            }
        })),
        Some(Box::new({
            let (ui, store, keep, day) = (ui.as_weak(), store.clone(), keep.clone(), day.clone());
            move || {
                let Some(ui) = ui.upgrade() else { return };
                // Workout dots and due tasks reach the calendar through the core's mark sources (handover 18.3).
                let sources: Vec<(&'static str, Box<dyn MarkSource>)> =
                    vec![(workouts::MODULE, Box::new(workouts::marks::Marks)), (tasks::MODULE, Box::new(tasks::marks::Marks))];
                keep.borrow_mut().push(Box::new(calendar::install(&ui, store.clone(), sources, &day, clock)));
            }
        })),
        Some(Box::new({
            let (ui, store, keep, day) = (ui.as_weak(), store.clone(), keep.clone(), day.clone());
            move || {
                if let Some(ui) = ui.upgrade() {
                    keep.borrow_mut().push(Box::new(diary_view::install(&ui, store.clone(), &day)));
                }
            }
        })),
        Some(Box::new({
            let (ui, store, keep, day) = (ui.as_weak(), store.clone(), keep.clone(), day.clone());
            move || {
                if let Some(ui) = ui.upgrade() {
                    let view = music_view::install(&ui, store.clone(), &day);
                    music_view::apply_flags(&view);
                    keep.borrow_mut().push(Box::new(view));
                }
            }
        })),
    ];
    for (i, install) in installers.iter().enumerate() {
        if let (true, Some(install)) = (loaded[i], install) {
            install();
        }
    }
    let modules = settings_view::install_modules(&ui, store.clone(), &day, loaded, installers);
    onboarding_view::install(&ui, store.clone(), modules.clone(), first_run);
    settings_view::install_data(&ui, store.clone(), &day);
    settings_view::install_week(&ui, store.clone(), &day);
    if let Some(id) = std::env::args().skip_while(|a| a != "--data-delete").nth(1) {
        ui.set_page(9);
        let g = ui.global::<DataSettings>();
        g.invoke_choose(settings_view::data_row(&id, media));
        g.set_confirming(true);
        if std::env::args().any(|a| a == "--yes") {
            g.invoke_delete();
        }
    }
    if let Some(path) = std::env::args().skip_while(|a| a != "--export").nth(1) {
        ui.set_page(9);
        settings_view::export_to(&ui, &store, std::path::Path::new(&path));
    }
    if let Some(row) = std::env::args().skip_while(|a| a != "--edit-schedule").nth(1) {
        ui.set_page(9);
        ui.global::<Modules>().invoke_edit(row.parse().unwrap_or(-1));
    }
    if std::env::args().any(|a| a == "--week-middle-east") {
        ui.global::<WeekLayout>().invoke_set_style(1);
    }
    if std::env::args().any(|a| a == "--agenda") {
        ui.set_page(5);
        ui.global::<Cal>().set_mode(1);
    }
    if let Some(day) = std::env::args().skip_while(|a| a != "--select").nth(1) {
        ui.set_page(5);
        ui.global::<Cal>().invoke_select(day.into());
    }
    if std::env::args().any(|a| a == "--cal-add") {
        ui.set_page(5);
        ui.global::<Cal>().invoke_add(slint::SharedString::new());
    }
    if let Some(which) = std::env::args().skip_while(|a| a != "--diary-open").nth(1) {
        ui.set_page(6);
        let g = ui.global::<Diary>();
        let kind = diary::Kind::from_key(&which).unwrap_or(diary::Kind::Game) as i32;
        let id = slint::Model::iter(&g.get_shelves()).find(|s| s.kind == kind).map_or(0, |s| s.current.id);
        g.invoke_open(kind, id);
    }
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--diary-add") {
        ui.set_page(6);
        let g = ui.global::<Diary>();
        g.invoke_add(args.get(i + 1).and_then(|k| diary::Kind::from_key(k)).unwrap_or(diary::Kind::Game) as i32);
        g.set_title(args.get(i + 2).cloned().unwrap_or_default().into());
        g.invoke_find_cover();
    }
    if std::env::args().any(|a| a == "--focus-start") {
        ui.global::<FocusTimer>().invoke_start_pause();
    }
    if !demo && (loaded[0] || loaded[1]) {
        update_ytdlp(&store);
    }
    let player = player_view::install(&ui, store.clone());
    let twitch = loaded[1].then(|| twitch_view::install(&ui, store.clone(), db_path.clone(), player.clone()));
    let backend = search_backend(media);
    if backend == feed_view::SearchBackend::RustyPipe {
        yt_search::set_storage_dir(data_dir());
    }
    let expiry = search_expiry(&store);
    let feed = loaded[0].then(|| feed_view::install(&ui, store.clone(), db_path, player.clone(), backend, expiry));
    install_follow(&ui, player.clone(), feed.clone(), twitch);
    if let Some(dir) = std::env::args().skip_while(|a| a != "--download-dir").nth(1) {
        store.set_setting(downloads_view::DIR_KEY, &dir)?;
    }
    // Downloads are YouTube videos: the page and the button go with the YouTube module.
    let _downloads = loaded[0].then(|| downloads_view::install(&ui, store.clone(), player.clone()));
    let _import = feed.map(|feed| import_view::install(&ui, store, feed));
    if std::env::args().any(|a| a == "--steps") {
        ui.global::<YtFeed>().set_steps(true);
        ui.global::<TwFeed>().set_steps(true);
    }
    if let Some(day) = std::env::args().skip_while(|a| a != "--week-day").nth(1) {
        ui.set_page(3);
        ui.global::<Workouts>().invoke_view_day(day.parse().unwrap_or(-1));
    }
    if std::env::args().any(|a| a == "--shopping") {
        ui.set_page(4);
        ui.global::<Groceries>().set_shopping(true);
    }
    if let Some(text) = std::env::args().skip_while(|a| a != "--type").nth(1) {
        ui.set_page(4);
        let g = ui.global::<Groceries>();
        g.set_text(text.clone().into());
        g.invoke_typed(text.into());
    }
    if let Some(id) = std::env::args().skip_while(|a| a != "--history").nth(1) {
        ui.set_page(3);
        ui.global::<Workouts>().set_expanded(id.parse().unwrap_or(0));
    }
    if let Some(id) = std::env::args().skip_while(|a| a != "--apply").nth(1) {
        ui.set_page(3);
        ui.global::<Workouts>().invoke_apply(id.parse().unwrap_or(0));
    }
    if let Some(which) = std::env::args().skip_while(|a| a != "--exercise").nth(1) {
        ui.set_page(3);
        let g = ui.global::<Workouts>();
        match which.parse() {
            Ok(id) => g.invoke_edit(id),
            Err(_) => g.invoke_new_exercise(),
        }
    }
    if let Some(file) = std::env::args().skip_while(|a| a != "--import").nth(1) {
        ui.global::<YtImport>().invoke_import_path(file.into());
    }
    if let Some(words) = std::env::args().skip_while(|a| a != "--find").nth(1) {
        ui.set_page(2);
        let g = ui.global::<TwFeed>();
        g.invoke_find_open();
        g.set_find_query(words.clone().into());
        g.invoke_find_search(words.into());
    }
    if let Some(link) = std::env::args().skip_while(|a| a != "--add").nth(1) {
        ui.set_page(1);
        let g = ui.global::<YtAdd>();
        g.set_open(true);
        g.set_text(link.clone().into());
        g.invoke_submit(link.into());
    }
    if let Some(id) = std::env::args().skip_while(|a| a != "--remove").nth(1) {
        ui.set_page(1);
        let g = ui.global::<YtFeed>();
        g.invoke_select_channel(id.clone().into());
        if std::env::args().any(|a| a == "--yes") {
            g.invoke_remove_channel(id.into());
        } else {
            g.set_removing(id.into());
        }
    }
    if let Some(words) = std::env::args().skip_while(|a| a != "--yt-search").nth(1) {
        ui.set_page(1);
        let g = ui.global::<YtFeed>();
        g.set_query(words.clone().into());
        g.invoke_search(words.into());
    }
    if let Some(words) = std::env::args().skip_while(|a| a != "--search").nth(1) {
        ui.set_page(2);
        let g = ui.global::<TwFeed>();
        g.set_query(words.clone().into());
        g.invoke_search(words.into());
    }
    if let Some(url) = std::env::args().skip_while(|a| a != "--play").nth(1) {
        // With `--page`, another page opens and the video plays in the mini player.
        if !std::env::args().any(|a| a == "--page") {
            ui.set_page(1);
        }
        let follow_ui = ui.as_weak();
        // mpv's window needs the app window, which exists once the event loop runs.
        slint::Timer::single_shot(std::time::Duration::from_millis(300), move || {
            let channel_id = std::env::args().skip_while(|a| a != "--channel").nth(1).unwrap_or_default();
            let req = player_view::PlayRequest {
                title: url.clone(),
                url,
                channel: channel_id.clone(),
                channel_id,
                page: 1,
                local: None,
            };
            player.borrow_mut().play(req);
            let Some(ui) = follow_ui.upgrade() else { return };
            if std::env::args().any(|a| a == "--follow") {
                ui.global::<Player>().invoke_follow();
            }
            if std::env::args().any(|a| a == "--download") {
                ui.global::<Player>().invoke_download();
            }
            if std::env::args().any(|a| a == "--mini") {
                ui.global::<Player>().set_mini(true);
            }
        });
    }
    thumb_view::install(&ui, data_dir().join("thumbs"));
    // The Windows media session needs the app window, which exists once the event loop runs.
    let session_ui = ui.as_weak();
    slint::Timer::single_shot(std::time::Duration::from_millis(200), move || {
        if let Some(ui) = session_ui.upgrade() {
            media_session::install(&ui);
        }
    });

    ui.run()?;
    Ok(())
}
