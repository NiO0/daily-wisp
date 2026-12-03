//! Drives the YouTube feed page (ui/feed.slint). The UI thread reads the store; checking channels runs on
//! a background thread with its own connection to the same database file (WAL, so reads never block) and
//! reports back through the `YtFeed.polled` callback.
//!
//! Until the scheduler lands (build step 6), channels are checked on start, on Refresh, and by a
//! 5-minute timer that only does work when a channel is due.
//!
//! The search pill searches YouTube itself through yt-dlp (also on a background thread). Its results
//! replace the feed in the grid until the query is cleared; they are never stored.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use minimal_feed_core::http::HttpFetcher;
use minimal_feed_core::poll::poll_youtube_or;
use minimal_feed_core::youtube;
use minimal_feed_core::ytdlp::{self, SearchResult};
use minimal_feed_core::{Channel, FeedCursor, FeedFilter, Platform, PollConfig, Store, StoredItem};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::deck_view::unix_now;
use crate::player_view::{PlayRequest, PlayerView};
use crate::{ChannelRowData, FeedCardData, FeedRow, MainWindow, YtAdd, YtFeed};

const PAGE: u32 = 60;
/// Results per YouTube search: a multiple of 2, 3 and 4 so the last row is full at common widths.
const SEARCH_COUNT: u32 = 24;
/// The newest videos resolved ahead when the grid shows its top.
const PREFETCH_TOP: usize = 8;
/// YouTube caches each feed for 15 minutes, so Refresh skips channels checked more recently.
const YOUTUBE_CACHE_SECS: i64 = 900;
/// How often the page reports progress while checking (and reloads, so new videos show up early).
const PROGRESS_EVERY: usize = 10;
/// Parallel channel checks.
const CHECK_WORKERS: usize = 4;
/// Tries per channel and the pause between them (YouTube's random 404/500s, see PollConfig).
const ATTEMPTS: u32 = 2;
const RETRY_PAUSE: Duration = Duration::from_millis(800);
/// Uploads listed by yt-dlp when a feed still fails (the feed itself holds 15).
const FALLBACK_COUNT: u32 = 15;
/// Channel pages are about 1.5 MB, so the avatar fetch is slow and gentle: a long timeout, a pause between channels.
const AVATAR_TIMEOUT: Duration = Duration::from_secs(30);
const AVATAR_PAUSE: Duration = Duration::from_millis(700);
const DUE_CHECK: Duration = Duration::from_secs(300);
/// Entries in the home page's "Latest uploads" list.
const HOME_COUNT: u32 = 6;

type SearchOutcome = Result<Vec<SearchResult>, String>;
/// What was pasted, and the channel (id, name) behind it.
type AddOutcome = (String, Result<(String, String), String>);

/// A YouTube search shown in place of the feed.
struct Search {
    query: String,
    /// None while yt-dlp is running.
    outcome: Option<SearchOutcome>,
}

pub struct FeedView {
    store: Rc<Store>,
    /// None for the in-memory demo database, which another thread cannot open.
    db_path: Option<PathBuf>,
    ui: slint::Weak<MainWindow>,
    rows: Rc<VecModel<FeedRow>>,
    filter: FeedFilter,
    items: Vec<StoredItem>,
    next: Option<FeedCursor>,
    columns: usize,
    /// (done, total) while a check is running.
    progress: Option<(usize, usize)>,
    search: Option<Search>,
    /// Bumped per search, so a slow search that finishes after a newer one is dropped.
    search_gen: i32,
    /// Where the search thread leaves its result before signalling `search-finished`.
    search_inbox: Arc<Mutex<Option<(i32, SearchOutcome)>>>,
    /// Where the "Add channel" lookup leaves its result before signalling `YtAdd.done`.
    add_inbox: Arc<Mutex<Option<AddOutcome>>>,
    player: Rc<RefCell<PlayerView>>,
    _timer: slint::Timer,
}

pub fn install(
    ui: &MainWindow,
    store: Rc<Store>,
    db_path: Option<PathBuf>,
    player: Rc<RefCell<PlayerView>>,
) -> Rc<RefCell<FeedView>> {
    let rows = Rc::new(VecModel::<FeedRow>::default());
    let g = ui.global::<YtFeed>();
    g.set_rows(ModelRc::from(rows.clone()));
    let view = Rc::new(RefCell::new(FeedView {
        store,
        db_path,
        ui: ui.as_weak(),
        rows,
        filter: FeedFilter::default(),
        items: Vec::new(),
        next: None,
        columns: g.get_columns().max(1) as usize,
        progress: None,
        search: None,
        search_gen: 0,
        search_inbox: Arc::default(),
        add_inbox: Arc::default(),
        player,
        _timer: slint::Timer::default(),
    }));

    let weak = Rc::downgrade(&view);
    let with = move |f: fn(&mut FeedView)| {
        let weak = weak.clone();
        move || {
            if let Some(v) = weak.upgrade() {
                f(&mut v.borrow_mut());
            }
        }
    };
    // Changing a feed filter also leaves search results, since the filters belong to the feed.
    g.on_set_chip({
        let v = Rc::downgrade(&view);
        move |chip| {
            let Some(v) = v.upgrade() else { return };
            let mut v = v.borrow_mut();
            v.filter.unseen_only = chip == 1;
            v.end_search();
            v.reload();
        }
    });
    g.on_toggle_shorts(with(|v| {
        v.filter.hide_shorts = !v.filter.hide_shorts;
        v.end_search();
        v.reload();
    }));
    g.on_select_channel({
        let v = Rc::downgrade(&view);
        move |id| {
            let Some(v) = v.upgrade() else { return };
            let mut v = v.borrow_mut();
            v.filter.channel_id = (!id.is_empty()).then(|| id.to_string());
            v.end_search();
            v.reload();
        }
    });
    g.on_remove_channel({
        let v = Rc::downgrade(&view);
        move |id| {
            if let Some(v) = v.upgrade() {
                v.borrow_mut().remove_channel(&id);
            }
        }
    });
    g.on_search({
        let v = Rc::downgrade(&view);
        move |text| {
            if let Some(v) = v.upgrade() {
                v.borrow_mut().start_search(text.trim());
            }
        }
    });
    g.on_search_finished({
        let v = Rc::downgrade(&view);
        move |generation| {
            if let Some(v) = v.upgrade() {
                v.borrow_mut().finish_search(generation);
            }
        }
    });
    g.on_open({
        let v = Rc::downgrade(&view);
        move |id| {
            if let Some(v) = v.upgrade() {
                v.borrow_mut().open(id);
            }
        }
    });
    g.on_open_latest({
        let v = Rc::downgrade(&view);
        move |id| {
            if let Some(v) = v.upgrade() {
                v.borrow_mut().open_latest(id.into());
            }
        }
    });
    g.on_hover({
        let v = Rc::downgrade(&view);
        move |id, on| {
            let Some(v) = v.upgrade() else { return };
            let v = v.borrow();
            let url = if on { v.request(id).map(|r| r.url) } else { None };
            v.player.borrow_mut().hover(url);
        }
    });
    g.on_toggle_seen({
        let v = Rc::downgrade(&view);
        move |id| {
            if let Some(v) = v.upgrade() {
                v.borrow_mut().toggle_seen(id.into());
            }
        }
    });
    g.on_load_more(with(FeedView::load_more));
    g.on_rows_shown({
        let v = Rc::downgrade(&view);
        move |first, last| {
            if let Some(v) = v.upgrade() {
                v.borrow().prefetch(first.max(0) as usize, last.max(0) as usize);
            }
        }
    });
    let add = ui.global::<YtAdd>();
    add.on_submit({
        let v = Rc::downgrade(&view);
        move |text| {
            if let Some(v) = v.upgrade() {
                v.borrow_mut().start_add(text.trim());
            }
        }
    });
    add.on_done({
        let v = Rc::downgrade(&view);
        move || {
            let Some(view) = v.upgrade() else { return };
            let added = view.borrow_mut().finish_add();
            if added {
                // A new channel has no poll state, so it is due now.
                start_check(&view, false);
                start_avatars(&view);
            }
        }
    });
    g.on_columns_changed(with(|v| {
        let Some(ui) = v.ui.upgrade() else { return };
        v.columns = ui.global::<YtFeed>().get_columns().max(1) as usize;
        v.regroup();
    }));
    g.on_refresh({
        let v = Rc::downgrade(&view);
        move || {
            if let Some(view) = v.upgrade() {
                start_check(&view, true);
            }
        }
    });
    g.on_polled({
        let v = Rc::downgrade(&view);
        move |done, total| {
            let Some(v) = v.upgrade() else { return };
            let mut v = v.borrow_mut();
            // Workers report independently, so a smaller count can arrive after a larger one, or after the end.
            match v.progress {
                Some((current, _)) if (done as usize) >= current => {}
                _ => return,
            }
            v.progress = (done < total).then_some((done as usize, total as usize));
            v.reload();
        }
    });

    g.on_avatars_ready({
        let v = Rc::downgrade(&view);
        move || {
            if let Some(v) = v.upgrade() {
                v.borrow().publish_header();
            }
        }
    });

    view.borrow_mut().reload();
    start_check(&view, false);
    start_avatars(&view);
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, DUE_CHECK, {
        let v = Rc::downgrade(&view);
        move || {
            if let Some(view) = v.upgrade() {
                start_check(&view, false);
                // Keeps "Updated 4 min ago" honest between checks.
                view.borrow().publish_header();
            }
        }
    });
    view.borrow_mut()._timer = timer;
    view
}

/// After an import changed the followed channels: show the new list, then fetch the channels just added
/// (they have no poll state yet, so they are due). A check already running leaves them to the next pass.
pub fn after_import(view: &Rc<RefCell<FeedView>>) {
    view.borrow_mut().reload();
    start_check(view, false);
    start_avatars(view);
}

/// The player's Follow button: adds the channel by hand and fetches its videos. Returns false when it
/// could not be saved.
pub fn follow(view: &Rc<RefCell<FeedView>>, id: &str, name: &str) -> bool {
    let saved = {
        let mut v = view.borrow_mut();
        let channel = Channel { platform: Platform::YouTube, external_id: id.into(), name: name.into() };
        let saved = v.store.upsert_channel(&channel, unix_now()).is_ok();
        v.reload();
        saved
    };
    if saved {
        start_check(view, false);
        start_avatars(view);
    }
    saved
}

/// Set while the avatar thread runs, so a second call (an import during startup) does not start another.
static AVATARS_RUNNING: AtomicBool = AtomicBool::new(false);

/// Fetches the avatar of every followed channel that has none, on one background thread: one page load per
/// channel with a pause between, saved as it goes. A failure leaves the channel without one for a later start.
/// Does nothing for the demo database.
fn start_avatars(view: &Rc<RefCell<FeedView>>) {
    let v = view.borrow();
    let Some(path) = v.db_path.clone() else { return };
    if AVATARS_RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    let ui = v.ui.clone();
    drop(v);
    std::thread::spawn(move || {
        let fetcher = HttpFetcher::with_timeout(AVATAR_TIMEOUT);
        if let Ok(store) = Store::open(&path) {
            for id in store.channels_missing_avatar(Platform::YouTube).unwrap_or_default() {
                let Ok(url) = youtube::fetch_avatar(&fetcher, &id) else {
                    std::thread::sleep(AVATAR_PAUSE);
                    continue;
                };
                if store.set_channel_avatar(Platform::YouTube, &id, &url).is_ok() {
                    let ui = ui.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui.upgrade() {
                            ui.global::<YtFeed>().invoke_avatars_ready();
                        }
                    });
                }
                std::thread::sleep(AVATAR_PAUSE);
            }
        }
        AVATARS_RUNNING.store(false, Ordering::Release);
    });
}

/// Checks due channels on a background thread. `manual` (the Refresh button) also checks every channel
/// that has not been checked within YouTube's cache window, including channels whose last check failed.
fn start_check(view: &Rc<RefCell<FeedView>>, manual: bool) {
    let mut v = view.borrow_mut();
    let Some(path) = v.db_path.clone() else {
        // Demo database: nothing to fetch, but Refresh still re-reads.
        v.reload();
        return;
    };
    if v.progress.is_some() {
        return;
    }
    let now = unix_now();
    let due = match due_now(&v.store, now, manual) {
        Ok(due) if !due.is_empty() => due,
        _ => return,
    };
    v.progress = Some((0, due.len()));
    v.publish_header();
    let ui = v.ui.clone();
    drop(v);

    // A few workers, each with its own connection (WAL + busy timeout), take channels from a shared index.
    // One after another, with YouTube's retries, a 180-channel import took many minutes.
    let due = Arc::new(due);
    let (next, done) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    for _ in 0..CHECK_WORKERS.min(due.len()) {
        let (due, next, done, path, ui) = (due.clone(), next.clone(), done.clone(), path.clone(), ui.clone());
        std::thread::spawn(move || {
            let total = due.len();
            let report = |n: usize| {
                let ui = ui.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui.upgrade() {
                        ui.global::<YtFeed>().invoke_polled(n as i32, total as i32);
                    }
                });
            };
            let mut store = Store::open(&path).ok();
            let fetcher = HttpFetcher::new();
            let cfg = PollConfig { attempts: ATTEMPTS, retry_pause: RETRY_PAUSE, ..PollConfig::default() };
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(id) = due.get(i) else { break };
                // A database error stops this worker's checks; network failures are recorded per channel by
                // poll_youtube. Either way the channel counts as done, so the pass always finishes.
                if let Some(s) = &mut store {
                    let fallback = |id: &str| ytdlp::channel_uploads(id, FALLBACK_COUNT, unix_now());
                    if poll_youtube_or(s, &fetcher, &cfg, id, unix_now(), &fallback).is_err() {
                        store = None;
                    }
                }
                let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                if n == total || n % PROGRESS_EVERY == 0 {
                    report(n);
                }
            }
        });
    }
}

fn due_now(store: &Store, now: i64, manual: bool) -> minimal_feed_core::Result<Vec<String>> {
    let mut due = store.due_channels(Platform::YouTube, now, u32::MAX)?;
    if manual {
        for c in store.list_channels(Platform::YouTube)? {
            let id = c.channel.external_id;
            let st = store.poll_state(Platform::YouTube, &id)?.unwrap_or_default();
            let stale = st.last_checked.is_none_or(|t| now - t >= YOUTUBE_CACHE_SECS);
            // Failed channels too: the user asked, and YouTube's feed errors are mostly random (PollConfig).
            if stale && !due.contains(&id) {
                due.push(id);
            }
        }
    }
    Ok(due)
}

impl FeedView {
    fn reload(&mut self) {
        // A failed read keeps what is on screen; the next reload tries again.
        if let Ok(page) = self.store.get_feed(Platform::YouTube, &self.filter, None, PAGE) {
            self.items = page.items;
            self.next = page.next;
            if self.search.is_none() {
                self.regroup();
            }
        }
        self.publish_header();
    }

    /// Looks up the channel behind a pasted link on a thread (yt-dlp, about 2 s).
    fn start_add(&mut self, text: &str) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<YtAdd>();
        if text.is_empty() || g.get_busy() {
            return;
        }
        g.set_busy(true);
        g.set_error(false);
        g.set_status(SharedString::new());
        let (input, inbox, ui) = (text.to_string(), self.add_inbox.clone(), self.ui.clone());
        std::thread::spawn(move || {
            let outcome = ytdlp::resolve_channel(&input);
            *inbox.lock().unwrap_or_else(|e| e.into_inner()) = Some((input, outcome));
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    ui.global::<YtAdd>().invoke_done();
                }
            });
        });
    }

    /// Follows the looked-up channel and shows it. Returns true when a new channel was added.
    fn finish_add(&mut self) -> bool {
        let Some((input, outcome)) = self.add_inbox.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return false;
        };
        let Some(ui) = self.ui.upgrade() else { return false };
        let g = ui.global::<YtAdd>();
        g.set_busy(false);
        let (id, name) = match outcome {
            Ok(found) => found,
            Err(e) => {
                g.set_error(true);
                g.set_status(e.into());
                return false;
            }
        };
        let known = self.store.list_channels(Platform::YouTube).unwrap_or_default();
        let existing = known.iter().find(|c| c.channel.external_id == id).map(|c| c.channel.name.clone());
        // Channels added by id get their real name from the first feed check.
        let shown = existing.clone().unwrap_or_else(|| if name.is_empty() { id.clone() } else { name.clone() });
        let added = existing.is_none() && {
            let channel = Channel { platform: Platform::YouTube, external_id: id.clone(), name: shown.clone() };
            self.store.upsert_channel(&channel, unix_now()).is_ok()
        };
        if existing.is_none() && !added {
            g.set_error(true);
            g.set_status("Couldn’t save the channel. Try again.".into());
            return false;
        }
        g.set_error(false);
        g.set_status(if added { format!("Added {shown}.") } else { format!("{shown} is already in your list.") }.into());
        // Only clear what was submitted, not something typed meanwhile.
        if g.get_text().trim() == input {
            g.set_text(SharedString::new());
        }
        // Show that channel, so its videos appear as they load.
        self.filter.channel_id = Some(id);
        self.end_search();
        self.reload();
        added
    }

    /// Unfollows a channel (the row already asked). Its videos leave the feed but stay in local search.
    fn remove_channel(&mut self, id: &str) {
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<YtFeed>().set_removing(SharedString::new());
        }
        if !self.store.remove_channel(Platform::YouTube, id).unwrap_or(false) {
            return;
        }
        if self.filter.channel_id.as_deref() == Some(id) {
            self.filter.channel_id = None;
        }
        self.reload();
    }

    fn start_search(&mut self, query: &str) {
        if query.is_empty() {
            self.end_search();
            self.regroup();
            self.publish_header();
            return;
        }
        self.search_gen += 1;
        self.search = Some(Search { query: query.to_string(), outcome: None });
        self.regroup();
        self.publish_header();

        let (generation, query, inbox, ui) =
            (self.search_gen, query.to_string(), self.search_inbox.clone(), self.ui.clone());
        std::thread::spawn(move || {
            let outcome = ytdlp::search(&query, SEARCH_COUNT);
            *inbox.lock().unwrap_or_else(|e| e.into_inner()) = Some((generation, outcome));
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    ui.global::<YtFeed>().invoke_search_finished(generation);
                }
            });
        });
    }

    fn finish_search(&mut self, generation: i32) {
        let Some((g, outcome)) = self.search_inbox.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        // Stale (a newer search started) or the user went back to the feed meanwhile.
        if g != generation || g != self.search_gen {
            return;
        }
        let Some(search) = &mut self.search else { return };
        search.outcome = Some(outcome);
        self.regroup();
        self.publish_header();
    }

    /// Back to the feed; a search still running is ignored when it finishes.
    fn end_search(&mut self) {
        if self.search.take().is_some() {
            if let Some(ui) = self.ui.upgrade() {
                ui.global::<YtFeed>().set_query(SharedString::new());
            }
            self.regroup();
        }
    }

    fn results(&self) -> &[SearchResult] {
        match &self.search {
            Some(Search { outcome: Some(Ok(r)), .. }) => r,
            _ => &[],
        }
    }

    fn load_more(&mut self) {
        if self.search.is_some() {
            return;
        }
        let Some(cursor) = self.next else { return };
        let Ok(page) = self.store.get_feed(Platform::YouTube, &self.filter, Some(cursor), PAGE) else { return };
        let first_new_row = self.items.len() / self.columns;
        self.items.extend(page.items);
        self.next = page.next;
        // Only the last partial row and the new rows change, so the grid keeps its scroll position.
        let rows = self.build_rows(first_new_row);
        for (i, row) in rows.into_iter().enumerate() {
            let at = first_new_row + i;
            if at < self.rows.row_count() {
                self.rows.set_row_data(at, row);
            } else {
                self.rows.push(row);
            }
        }
    }

    fn regroup(&mut self) {
        self.rows.set_vec(self.build_rows(0));
        // The grid starts at the top: resolve the newest videos ahead.
        self.prefetch(0, PREFETCH_TOP.div_ceil(self.columns).saturating_sub(1));
    }

    /// Resolves the videos in grid rows `first..=last` in the background, so hovering or clicking one
    /// starts it without waiting for yt-dlp.
    fn prefetch(&self, first: usize, last: usize) {
        let range = first * self.columns..(last + 1) * self.columns;
        let urls: Vec<String> = if self.search.is_some() {
            self.results().iter().skip(range.start).take(range.len()).map(|r| r.url()).collect()
        } else {
            self.items.iter().skip(range.start).take(range.len()).map(|s| s.item.url.clone()).collect()
        };
        if !urls.is_empty() {
            self.player.borrow_mut().prefetch(urls);
        }
    }

    /// Grid rows from `from_row` on: search results while searching, otherwise the feed.
    fn build_rows(&self, from_row: usize) -> Vec<FeedRow> {
        let now = unix_now();
        let cards: Vec<FeedCardData> = if self.search.is_some() {
            self.results().iter().enumerate().skip(from_row * self.columns).map(|(i, r)| result_card(i, r)).collect()
        } else {
            self.items.iter().skip(from_row * self.columns).map(|s| card(s, now)).collect()
        };
        cards.chunks(self.columns).map(|c| FeedRow { cards: ModelRc::new(VecModel::from(c.to_vec())) }).collect()
    }

    fn toggle_seen(&mut self, id: i64) {
        if self.search.is_some() {
            return;
        }
        let Some(pos) = self.items.iter().position(|s| s.id == id) else { return };
        let seen = !self.items[pos].item.seen;
        if self.store.mark_seen(id, seen).is_err() {
            return;
        }
        if self.filter.unseen_only && seen {
            self.reload();
            return;
        }
        self.items[pos].item.seen = seen;
        let row = pos / self.columns;
        if let Some(r) = self.build_rows(row).into_iter().next() {
            self.rows.set_row_data(row, r);
        }
        self.publish_header();
    }

    /// Plays the video in the player above the grid. `id` is a store row id in the feed, and a result index
    /// while searching.
    fn open(&mut self, id: i32) {
        let Some(req) = self.request(id) else { return };
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<YtFeed>().set_playing(id);
        }
        self.player.borrow_mut().play(req);
        if self.search.is_some() {
            return;
        }
        let Some(s) = self.items.iter().find(|s| s.id == i64::from(id)) else { return };
        let seen = s.item.seen;
        if !seen {
            self.toggle_seen(id.into());
        }
    }

    /// Plays a video from the home page's list, which ignores the page's filters and search.
    fn open_latest(&mut self, id: i64) {
        let Ok(Some(s)) = self.store.get_item(id) else { return };
        if self.search.is_none() {
            if let Some(ui) = self.ui.upgrade() {
                ui.global::<YtFeed>().set_playing(id as i32);
            }
        }
        self.player.borrow_mut().play(PlayRequest {
            url: s.item.url.clone(),
            title: s.item.title.clone(),
            channel: s.item.channel_name.clone(),
            channel_id: s.item.channel_id.clone(),
            page: 1,
        });
        if s.item.seen {
            return;
        }
        if self.search.is_none() && self.items.iter().any(|x| x.id == id) {
            self.toggle_seen(id);
        } else if self.store.mark_seen(id, true).is_ok() {
            self.publish_header();
        }
    }

    /// The video behind a card: a store row id in the feed, a result index while searching.
    fn request(&self, id: i32) -> Option<PlayRequest> {
        if self.search.is_some() {
            let r = self.results().get(id as usize)?;
            return Some(PlayRequest {
                url: r.url(),
                title: r.title.clone(),
                channel: r.channel.clone(),
                channel_id: r.channel_id.clone(),
                page: 1,
            });
        }
        let s = self.items.iter().find(|s| s.id == i64::from(id))?;
        Some(PlayRequest {
            url: s.item.url.clone(),
            title: s.item.title.clone(),
            channel: s.item.channel_name.clone(),
            channel_id: s.item.channel_id.clone(),
            page: 1,
        })
    }

    /// Everything around the grid: chip counts, channel list, "Updated …", search status and the empty state.
    fn publish_header(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<YtFeed>();
        let now = unix_now();
        let channels = self.store.list_channels(Platform::YouTube).unwrap_or_default();
        let unseen: u32 = channels.iter().map(|c| c.unseen).sum();
        let selected_name = self
            .filter
            .channel_id
            .as_ref()
            .and_then(|id| channels.iter().find(|c| c.channel.external_id == *id))
            .map(|c| c.channel.name.clone());

        let mut rows = vec![ChannelRowData {
            id: SharedString::new(),
            name: "All channels".into(),
            initial: SharedString::new(),
            avatar: SharedString::new(),
            sub: SharedString::new(),
        }];
        rows.extend(channels.iter().map(|c| ChannelRowData {
            id: c.channel.external_id.as_str().into(),
            name: c.channel.name.as_str().into(),
            initial: c.channel.name.chars().next().map(|ch| ch.to_uppercase().to_string()).unwrap_or_default().into(),
            avatar: c.avatar_url.as_deref().unwrap_or_default().into(),
            sub: if c.unseen > 0 { format!("{} new", c.unseen).into() } else { SharedString::new() },
        }));
        g.set_channels(ModelRc::new(VecModel::from(rows)));
        g.set_channel_count(channels.len() as i32);
        g.set_unseen(unseen as i32);
        let latest = self.store.get_feed(Platform::YouTube, &FeedFilter::default(), None, HOME_COUNT);
        let latest: Vec<_> = latest.map(|p| p.items).unwrap_or_default().iter().map(|s| card(s, now)).collect();
        g.set_latest(ModelRc::new(VecModel::from(latest)));
        g.set_chip(if self.filter.unseen_only { 1 } else { 0 });
        g.set_hide_shorts(self.filter.hide_shorts);
        g.set_selected_channel(self.filter.channel_id.clone().unwrap_or_default().into());
        g.set_refreshing(self.progress.is_some());
        let (done, total) = self.progress.unwrap_or_default();
        g.set_sync_done(done as i32);
        g.set_sync_total(total as i32);
        let unloaded = self.store.unloaded_channels(Platform::YouTube).unwrap_or_default();
        g.set_updated(match self.progress {
            Some((done, total)) => format!("Checking {total} channels… {done} done").into(),
            None => match self.store.last_checked(Platform::YouTube).ok().flatten() {
                Some(t) if !unloaded.is_empty() => {
                    format!("Updated {} · {} channels not loaded yet", ago(now, t), unloaded.len()).into()
                }
                Some(t) => format!("Updated {}", ago(now, t)).into(),
                None => SharedString::new(),
            },
        });

        g.set_results(self.search.is_some());
        let (label, title, body) = match &self.search {
            Some(Search { query, outcome: None }) => (
                format!("Searching YouTube for “{query}”…"),
                "Searching YouTube…".to_string(),
                "This takes a few seconds.".to_string(),
            ),
            Some(Search { query, outcome: Some(Err(e)) }) => (
                format!("Search for “{query}” failed"),
                "Couldn’t search YouTube".to_string(),
                e.clone(),
            ),
            Some(Search { query, outcome: Some(Ok(r)) }) if r.is_empty() => (
                format!("No videos on YouTube for “{query}”"),
                format!("Nothing found for “{query}”"),
                "Try different words.".to_string(),
            ),
            Some(Search { query, outcome: Some(Ok(r)) }) => {
                (format!("{} videos on YouTube for “{query}”", r.len()), String::new(), String::new())
            }
            None if !self.items.is_empty() => (String::new(), String::new(), String::new()),
            None if channels.is_empty() => (
                String::new(),
                "Search YouTube above".into(),
                "Videos play right here, no account needed.".into(),
            ),
            None if self.progress.is_some() => (
                String::new(),
                "Checking your channels…".into(),
                "New videos show up here as each channel is checked.".into(),
            ),
            None => match selected_name {
                Some(name) if self.filter.channel_id.as_ref().is_some_and(|id| unloaded.contains(id)) => (
                    String::new(),
                    format!("Couldn’t load {name} yet"),
                    "YouTube’s feed for this channel returned an error. The app tries again by itself; Refresh tries now.".into(),
                ),
                None if unloaded.len() == channels.len() => (
                    String::new(),
                    "Couldn’t load your channels yet".into(),
                    "YouTube’s channel feeds returned errors. The app tries again by itself; Refresh tries now.".into(),
                ),
                Some(name) => (
                    String::new(),
                    format!("Nothing new from {name}"),
                    "The channel stays in your list until you remove it.".into(),
                ),
                None => (String::new(), "Nothing here".into(), "Try another filter.".into()),
            },
        };
        g.set_results_label(label.into());
        g.set_empty_title(title.into());
        g.set_empty_body(body.into());
    }
}

fn card(s: &StoredItem, now: i64) -> FeedCardData {
    let it = &s.item;
    FeedCardData {
        id: s.id as i32,
        title: it.title.as_str().into(),
        channel: it.channel_name.as_str().into(),
        when: ago(now, it.published_at).into(),
        duration: it.duration_secs.map(duration).unwrap_or_default().into(),
        seen: it.seen,
        thumb_id: it.external_id.as_str().into(),
        ..Default::default()
    }
}

fn result_card(index: usize, r: &SearchResult) -> FeedCardData {
    FeedCardData {
        id: index as i32,
        title: r.title.as_str().into(),
        channel: r.channel.as_str().into(),
        when: if r.live { "Live".into() } else { r.views.map(views).unwrap_or_default().into() },
        duration: r.duration_secs.map(duration).unwrap_or_default().into(),
        seen: false,
        thumb_id: r.video_id.as_str().into(),
        ..Default::default()
    }
}

/// "just now", "4 min ago", "2 hours ago", "Yesterday", "3 days ago", "2 weeks ago", "5 months ago".
pub fn ago(now: i64, then: i64) -> String {
    let s = (now - then).max(0);
    let plural = |n: i64, unit: &str| if n == 1 { format!("1 {unit} ago") } else { format!("{n} {unit}s ago") };
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86_400 => plural(s / 3600, "hour"),
        86_400..172_800 => "Yesterday".into(),
        172_800..1_209_600 => plural(s / 86_400, "day"),
        1_209_600..5_184_000 => plural(s / 604_800, "week"),
        5_184_000..31_536_000 => plural(s / 2_592_000, "month"),
        _ => plural(s / 31_536_000, "year"),
    }
}

/// "0:58", "12:32", "1:04:18".
pub fn duration(secs: u32) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// "1 view", "950 views", "1.2K views", "347K views", "2.6M views", "1.1B views".
pub fn views(n: u64) -> String {
    let short = |v: f64, unit: &str| {
        if v < 10.0 { format!("{:.1}", v).trim_end_matches(".0").to_string() + unit } else { format!("{}{unit}", v as u64) }
    };
    let count = match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => short(n as f64 / 1e3, "K"),
        1_000_000..1_000_000_000 => short(n as f64 / 1e6, "M"),
        _ => short(n as f64 / 1e9, "B"),
    };
    if n == 1 { "1 view".into() } else { format!("{count} views") }
}

pub(crate) fn open_url(url: &str) {
    // Only ever web links from the feed; anything else is not handed to the shell.
    if !url.starts_with("https://") {
        return;
    }
    #[cfg(windows)]
    let cmd = std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).spawn();
    #[cfg(not(windows))]
    let cmd = std::process::Command::new("xdg-open").arg(url).spawn();
    let _ = cmd;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_times() {
        let now = 1_000_000_000;
        assert_eq!(ago(now, now + 30), "just now");
        assert_eq!(ago(now, now - 4 * 60), "4 min ago");
        assert_eq!(ago(now, now - 3600), "1 hour ago");
        assert_eq!(ago(now, now - 5 * 3600), "5 hours ago");
        assert_eq!(ago(now, now - 30 * 3600), "Yesterday");
        assert_eq!(ago(now, now - 2 * 86_400), "2 days ago");
        assert_eq!(ago(now, now - 15 * 86_400), "2 weeks ago");
        assert_eq!(ago(now, now - 90 * 86_400), "3 months ago");
        assert_eq!(ago(now, now - 800 * 86_400), "2 years ago");
    }

    #[test]
    fn durations() {
        assert_eq!(duration(58), "0:58");
        assert_eq!(duration(12 * 60 + 32), "12:32");
        assert_eq!(duration(3600 + 4 * 60 + 18), "1:04:18");
    }

    #[test]
    fn view_counts() {
        assert_eq!(views(1), "1 view");
        assert_eq!(views(950), "950 views");
        assert_eq!(views(1_000), "1K views");
        assert_eq!(views(1_249), "1.2K views");
        assert_eq!(views(347_118), "347K views");
        assert_eq!(views(2_615_866), "2.6M views");
        assert_eq!(views(1_100_000_000), "1.1B views");
    }
}
