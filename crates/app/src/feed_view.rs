//! Drives the YouTube feed page (ui/feed.slint). The UI thread reads the store; checking channels runs on
//! a background thread with its own connection to the same database file (WAL, so reads never block) and
//! reports back through the `YtFeed.polled` callback.
//!
//! Until the scheduler lands (build step 6), channels are checked on start, on Refresh, and by a
//! 5-minute timer that only does work when a channel is due.
//!
//! Odysee, PeerTube and Vimeo channels (core `rss`, [`Platform::Rss`]) share the page: same timeline, same
//! channel list, same "Add channel" field. Their ids are feed URLs, so an id says its platform ([`platform_of`]).
//!
//! The search pill searches YouTube itself through RustyPipe (core `yt_search`, on its Tokio runtime). When
//! RustyPipe's first page fails, yt-dlp searches instead (on a background thread); `--search-backend ytdlp`
//! uses only yt-dlp. The results replace the feed in the grid until the query is cleared. RustyPipe searches
//! come in pages (the first fills the grid, more load on scroll) and the first page is cached in SQLite (core
//! `search_cache`, stale-while-revalidate). yt-dlp's are one page, with the same filters, not cached.
//!
//! While you type, the grid shows local matches: videos from earlier searches and the followed channels'
//! YouTube videos (core `search_cache::search_saved`, a few ms). Typing sends nothing to YouTube; Enter does,
//! and the local matches hold the grid until YouTube's results replace them.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use daily_wisp_core::http::HttpFetcher;
use daily_wisp_core::poll::{poll_rss, poll_youtube_or};
use daily_wisp_core::search_cache::{self, Cursor, Expiry, Freshness};
use daily_wisp_core::{rss, youtube};
use daily_wisp_core::yt_search::{self, Filters, Page, Sort};
use daily_wisp_core::ytdlp::{self, SearchResult};
use daily_wisp_core::{Channel, FeedCursor, FeedFilter, Platform, PollConfig, Store, StoredItem};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::deck_view::unix_now;
use crate::player_view::{PlayRequest, PlayerView};
use crate::{ChannelRowData, FeedCardData, FeedRow, MainWindow, YtAdd, YtFeed};

const PAGE: u32 = 60;
/// Results per YouTube search: a multiple of 2, 3 and 4 so the last row is full at common widths.
const SEARCH_COUNT: u32 = 24;
/// Local matches shown while typing (also a multiple of 2, 3 and 4).
const LOCAL_COUNT: usize = 48;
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

/// The platforms on this page, in one timeline.
const PLATFORMS: [Platform; 2] = [Platform::YouTube, Platform::Rss];

/// A page of results for search `generation`.
struct SearchMsg {
    generation: i32,
    /// Page 1, the one cached.
    first: bool,
    /// Who answered: yt-dlp also when it stood in for RustyPipe.
    by: SearchBackend,
    result: Result<Page, String>,
}
/// What was pasted, and the channel (platform, id, name) behind it.
type AddOutcome = (String, Result<(Platform, String, String), String>);

/// The platform of a channel on this page: RSS channels are known by their feed URL, YouTube ones by `UC…`.
pub fn platform_of(channel_id: &str) -> Platform {
    if channel_id.starts_with("https://") { Platform::Rss } else { Platform::YouTube }
}

/// Every channel on the page, by name.
fn all_channels(store: &Store) -> Vec<daily_wisp_core::ChannelSummary> {
    let mut all: Vec<_> = PLATFORMS.iter().flat_map(|p| store.list_channels(*p).unwrap_or_default()).collect();
    all.sort_by_cached_key(|c| c.channel.name.to_lowercase());
    all
}

/// Where YouTube searches go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchBackend {
    /// A yt-dlp process per search, 24 results, no paging: `--search-backend ytdlp`, and RustyPipe's backup.
    YtDlp,
    /// RustyPipe on a shared client: pages and the SQLite cache. The default; yt-dlp answers when its first
    /// page fails.
    RustyPipe,
}

/// A YouTube search shown in place of the feed.
struct Search {
    query: String,
    results: Vec<SearchResult>,
    /// The results are local matches (typing, or Enter until YouTube answers), not YouTube's.
    local: bool,
    /// Set when the first page failed: shown alone when the grid is empty, next to local matches otherwise.
    error: Option<String>,
    /// A page is on its way.
    loading: bool,
    /// Shown from the cache while YouTube is asked again.
    revalidating: bool,
    /// Served from the cache.
    cached: bool,
    /// yt-dlp answered because RustyPipe's first page failed.
    fallback: bool,
    /// Where the next page starts (RustyPipe only).
    next: Option<Cursor>,
    key: String,
    started: Instant,
    /// Time to the first results on screen.
    first_ms: Option<u128>,
    /// Time until YouTube's answer replaced cached results.
    updated_ms: Option<u128>,
}

impl Search {
    /// Nothing shown yet, nothing on its way.
    fn new(query: &str, key: String) -> Self {
        Search {
            query: query.to_string(),
            results: Vec::new(),
            local: false,
            error: None,
            loading: false,
            revalidating: false,
            cached: false,
            fallback: false,
            next: None,
            key,
            started: Instant::now(),
            first_ms: None,
            updated_ms: None,
        }
    }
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
    backend: SearchBackend,
    filters: Filters,
    expiry: Expiry,
    /// Bumped per search, so a slow search that finishes after a newer one is dropped.
    search_gen: i32,
    /// Where search pages wait before `search-finished` hands them to the UI thread.
    search_inbox: Arc<Mutex<Vec<SearchMsg>>>,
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
    backend: SearchBackend,
    expiry: Expiry,
) -> Rc<RefCell<FeedView>> {
    if backend == SearchBackend::RustyPipe {
        let _ = search_cache::prune(&store, unix_now(), expiry.max_age_secs);
        yt_search::warm();
    }
    let _ = search_cache::trim_saved(&store, search_cache::MAX_VIDEOS);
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
        backend,
        filters: Filters::default(),
        expiry,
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
    g.on_typed({
        let v = Rc::downgrade(&view);
        move |text| {
            if let Some(v) = v.upgrade() {
                v.borrow_mut().show_local(text.trim());
            }
        }
    });
    g.set_search_filters(backend == SearchBackend::RustyPipe);
    view.borrow().publish_filters();
    g.on_cycle_filter({
        let v = Rc::downgrade(&view);
        move |which| {
            if let Some(v) = v.upgrade() {
                v.borrow_mut().cycle_filter(which);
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
        let channel = Channel { platform: platform_of(id), external_id: id.into(), name: name.into() };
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
                let Some((platform, id)) = due.get(i) else { break };
                // A database error stops this worker's checks; network failures are recorded per channel by
                // the poll. Either way the channel counts as done, so the pass always finishes.
                if let Some(s) = &mut store {
                    let checked = if *platform == Platform::Rss {
                        poll_rss(s, &fetcher, &cfg, id, unix_now())
                    } else {
                        let fallback = |id: &str| ytdlp::channel_uploads(id, FALLBACK_COUNT, unix_now());
                        poll_youtube_or(s, &fetcher, &cfg, id, unix_now(), &fallback)
                    };
                    if checked.is_err() {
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

fn due_now(store: &Store, now: i64, manual: bool) -> daily_wisp_core::Result<Vec<(Platform, String)>> {
    let mut due = Vec::new();
    for platform in PLATFORMS {
        let mut ids = store.due_channels(platform, now, u32::MAX)?;
        if manual {
            for c in store.list_channels(platform)? {
                let id = c.channel.external_id;
                let st = store.poll_state(platform, &id)?.unwrap_or_default();
                let stale = st.last_checked.is_none_or(|t| now - t >= YOUTUBE_CACHE_SECS);
                // Failed channels too: the user asked, and YouTube's feed errors are mostly random (PollConfig).
                if stale && !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        due.extend(ids.into_iter().map(|id| (platform, id)));
    }
    Ok(due)
}

impl FeedView {
    fn reload(&mut self) {
        // A failed read keeps what is on screen; the next reload tries again.
        if let Ok(page) = self.store.get_feed_of(&PLATFORMS, &self.filter, None, PAGE) {
            self.items = page.items;
            self.next = page.next;
            if self.search.is_none() {
                self.regroup();
            }
        }
        self.publish_header();
    }

    /// Looks up the channel behind a pasted link on a thread: yt-dlp for YouTube (about 2 s); for Odysee,
    /// PeerTube and Vimeo the channel's feed (about 1 s, plus 5-10 s of yt-dlp for a video link).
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
            let outcome = match rss::feed_link(&input) {
                Some(_) => rss::resolve(&HttpFetcher::new(), &input, &ytdlp::channel_page)
                    .map(|(id, name)| (Platform::Rss, id, name)),
                None => ytdlp::resolve_channel(&input).map(|(id, name)| (Platform::YouTube, id, name)),
            };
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
        let (platform, id, name) = match outcome {
            Ok(found) => found,
            Err(e) => {
                g.set_error(true);
                g.set_status(e.into());
                return false;
            }
        };
        let known = self.store.list_channels(platform).unwrap_or_default();
        let existing = known.iter().find(|c| c.channel.external_id == id).map(|c| c.channel.name.clone());
        // Channels added by id get their real name from the first feed check.
        let shown = existing.clone().unwrap_or_else(|| if name.is_empty() { id.clone() } else { name.clone() });
        let added = existing.is_none() && {
            let channel = Channel { platform, external_id: id.clone(), name: shown.clone() };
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
        if !self.store.remove_channel(platform_of(id), id).unwrap_or(false) {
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
        let key = search_cache::key(query, &self.filters.key());
        // The same YouTube search is already on screen or on its way: no new request. (Local matches shown
        // while typing are not one: Enter asks YouTube.)
        if self.search.as_ref().is_some_and(|s| s.key == key && s.error.is_none() && (!s.local || s.loading)) {
            return;
        }
        self.search_gen += 1;
        let mut search = Search { loading: true, ..Search::new(query, key) };
        if self.backend == SearchBackend::RustyPipe {
            if let Ok(Some(hit)) = search_cache::get(&self.store, &search.key) {
                if let Some(fresh) = self.expiry.freshness(hit.fetched_at, unix_now()) {
                    search.results = hit.results;
                    search.next = hit.next;
                    search.cached = true;
                    search.first_ms = Some(search.started.elapsed().as_millis());
                    // Stale: show it now, ask YouTube again in the background.
                    search.loading = fresh == Freshness::Stale;
                    search.revalidating = fresh == Freshness::Stale;
                    eprintln!(
                        "yt search “{query}”: {} cached results in {} ms ({})",
                        search.results.len(),
                        search.first_ms.unwrap_or(0),
                        if search.revalidating { "stale, asking YouTube again" } else { "fresh" }
                    );
                }
            }
        }
        if !search.cached {
            // Until YouTube answers, local matches hold the grid: the ones typing showed, or new ones.
            search.results = match &self.search {
                Some(s) if s.local && s.query == query => s.results.clone(),
                _ => self.local_matches(query),
            };
            search.local = true;
        }
        let fetch = search.loading;
        // The grid already shows these cards (typing found them): leave it, so nothing flashes.
        let same = self.search.as_ref().is_some_and(|s| s.results == search.results);
        self.search = Some(search);
        if !same {
            self.regroup();
        }
        self.publish_header();
        if fetch {
            self.fetch_page(true, None);
        }
    }

    /// As the pill is typed in: local matches take the grid at once. Nothing goes to YouTube until Enter, and
    /// a YouTube search still on its way is dropped, since the words changed.
    fn show_local(&mut self, text: &str) {
        // Emptied: `search("")` goes back to the feed. The same words as the search shown (a space typed
        // after them): leave it.
        if text.is_empty() || self.search.as_ref().is_some_and(|s| s.query == text) {
            return;
        }
        self.search_gen += 1;
        let results = self.local_matches(text);
        let same = self.search.as_ref().is_some_and(|s| s.results == results);
        self.search = Some(Search { results, local: true, ..Search::new(text, search_cache::key(text, &self.filters.key())) });
        // Not `regroup`: it resolves the top videos ahead, which every keystroke would start again.
        if !same {
            self.rows.set_vec(self.build_rows(0));
        }
        self.publish_header();
    }

    /// Local matches for `query`, timed on stderr like the YouTube searches.
    fn local_matches(&self, query: &str) -> Vec<SearchResult> {
        let start = Instant::now();
        let found = search_cache::search_saved(&self.store, query, LOCAL_COUNT).unwrap_or_default();
        eprintln!("yt search “{query}”: {} local matches in {:.1} ms", found.len(), start.elapsed().as_secs_f64() * 1000.0);
        found
    }

    /// Asks for a page of the current search off the UI thread; `search-finished` picks it up.
    fn fetch_page(&mut self, first: bool, cursor: Option<Cursor>) {
        let backend = self.backend;
        let filters = self.filters;
        let Some(search) = &mut self.search else { return };
        search.loading = true;
        let (generation, query, inbox, ui) =
            (self.search_gen, search.query.clone(), self.search_inbox.clone(), self.ui.clone());
        let deliver = move |by: SearchBackend, result: Result<Page, String>| {
            inbox.lock().unwrap_or_else(|e| e.into_inner()).push(SearchMsg { generation, first, by, result });
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    ui.global::<YtFeed>().invoke_search_finished(generation);
                }
            });
        };
        match backend {
            // A failed first page goes to yt-dlp, which keeps up with YouTube's changes by updating itself. A
            // later page can't: yt-dlp can't continue RustyPipe's cursor, so scrolling asks RustyPipe again.
            SearchBackend::RustyPipe => yt_search::spawn_page(query.clone(), filters, cursor, move |result| match result {
                Err(e) if first => {
                    eprintln!("yt search “{query}” (RustyPipe): {e}; asking yt-dlp");
                    // Off the runtime's one worker: yt-dlp takes seconds.
                    std::thread::spawn(move || {
                        let result = ytdlp_page(&query, filters).map_err(|e2| format!("{e}; yt-dlp: {e2}"));
                        deliver(SearchBackend::YtDlp, result);
                    });
                }
                result => deliver(SearchBackend::RustyPipe, result),
            }),
            SearchBackend::YtDlp => {
                std::thread::spawn(move || deliver(SearchBackend::YtDlp, ytdlp_page(&query, filters)));
            }
        }
    }

    fn finish_search(&mut self, generation: i32) {
        let msgs: Vec<SearchMsg> = std::mem::take(&mut *self.search_inbox.lock().unwrap_or_else(|e| e.into_inner()));
        for SearchMsg { generation: g, first, by, result } in msgs {
            // Stale (a newer search started) or the user went back to the feed meanwhile. Its cards are still
            // kept for searching as you type.
            if g != generation || g != self.search_gen {
                if let Ok(page) = &result {
                    let _ = search_cache::remember(&self.store, &page.results, unix_now());
                }
                continue;
            }
            self.take_page(first, by, result);
        }
    }

    fn take_page(&mut self, first: bool, by: SearchBackend, result: Result<Page, String>) {
        let backend = self.backend;
        let columns = self.columns;
        let Some(search) = &mut self.search else { return };
        search.loading = false;
        let was_revalidating = std::mem::take(&mut search.revalidating);
        let page = match result {
            Ok(page) => page,
            Err(e) => {
                eprintln!("yt search “{}” ({by:?}): failed after {} ms: {e}", search.query, search.started.elapsed().as_millis());
                // Cached or earlier pages stay on screen; the error only shows when there is nothing, or as a
                // note next to local matches.
                if search.results.is_empty() || search.local {
                    search.error = Some(e);
                }
                self.publish_header();
                return;
            }
        };
        let total_ms = search.started.elapsed().as_millis();
        eprintln!(
            "yt search “{}” ({by:?}): {} page, {} results, network {} ms, since Enter {} ms",
            search.query,
            if first { "first" } else { "next" },
            page.results.len(),
            page.took.as_millis(),
            total_ms
        );
        // Every card YouTube sent becomes searchable while typing.
        let _ = search_cache::remember(&self.store, &page.results, unix_now());
        let mut regroup = false;
        let mut append_from = None;
        if first {
            // yt-dlp's page has no cursor to cache, and the next search should ask RustyPipe again.
            if by == SearchBackend::RustyPipe {
                let _ = search_cache::put(&self.store, &search.key, unix_now(), &page.results, page.next.as_ref());
            }
            // Revalidated with the same results: leave the grid alone (no flash, no new preloads).
            let same = was_revalidating && search.results == page.results;
            search.next = page.next;
            search.cached = false;
            search.fallback = by != backend;
            search.local = false;
            search.error = None;
            if was_revalidating {
                search.updated_ms = Some(total_ms);
            } else {
                search.first_ms.get_or_insert(total_ms);
            }
            if !same {
                search.results = page.results;
                regroup = true;
            }
        } else {
            search.next = page.next;
            // This page came from YouTube, so "from cache" no longer describes the grid; the note goes.
            if search.cached || search.updated_ms.is_some() {
                search.cached = false;
                search.updated_ms = None;
                search.first_ms = None;
            }
            // Pages overlap now and then; a video shows once.
            let seen: std::collections::HashSet<String> = search.results.iter().map(|r| r.video_id.clone()).collect();
            let filling = search.results.len() < SEARCH_COUNT as usize;
            append_from = Some(search.results.len() / columns);
            search.results.extend(page.results.into_iter().filter(|r| !seen.contains(&r.video_id)));
            // Pages that fill the first screen are cached with page 1, so a repeat search fills it too.
            if filling && by == SearchBackend::RustyPipe {
                let _ = search_cache::put(&self.store, &search.key, unix_now(), &search.results, search.next.as_ref());
            }
        }
        // Progressive fill: keep going until the first screen is full; the rest loads on scroll.
        let fill = (search.results.len() < SEARCH_COUNT as usize).then(|| search.next.clone()).flatten();
        if regroup {
            self.regroup();
        }
        if let Some(row) = append_from {
            self.append_rows(row);
        }
        if let Some(next) = fill {
            self.fetch_page(false, Some(next));
        }
        self.publish_header();
    }

    /// Cycles one search filter (0 upload date, 1 length, 2 sort) and searches again.
    fn cycle_filter(&mut self, which: i32) {
        let (u, l) = (self.filters.uploaded as i32, self.filters.length as i32);
        // The sort chip's index (0 Relevance, 1 Popular), not `Sort`'s value, which is fixed for the cache key.
        let s = (self.filters.sort == Sort::Popular) as i32;
        self.filters = match which {
            0 => Filters::from_indices((u + 1) % 5, l, s),
            1 => Filters::from_indices(u, (l + 1) % 4, s),
            _ => Filters::from_indices(u, l, (s + 1) % 2),
        };
        self.publish_filters();
        if let Some(query) = self.search.as_ref().map(|s| s.query.clone()) {
            self.start_search(&query);
        }
    }

    fn publish_filters(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<YtFeed>();
        let f = self.filters;
        g.set_filter_date(["Any date", "Today", "This week", "This month", "This year"][f.uploaded as usize].into());
        g.set_filter_length(["Any length", "Under 4 min", "4–20 min", "Over 20 min"][f.length as usize].into());
        // No "Newest": YouTube dropped sorting by date (January 2026); the date chip finds recent videos.
        g.set_filter_sort(if f.sort == Sort::Popular { "Popular" } else { "Relevance" }.into());
        g.set_filter_date_on(f.uploaded as u8 != 0);
        g.set_filter_length_on(f.length as u8 != 0);
        g.set_filter_sort_on(f.sort != Sort::Relevance);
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
        self.search.as_ref().map_or(&[], |s| &s.results)
    }

    /// Rows from `first_new_row` on changed (items added): update them in place so the grid keeps its scroll.
    fn append_rows(&mut self, first_new_row: usize) {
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

    fn load_more(&mut self) {
        if let Some(search) = &self.search {
            // Search pages: the next one, once the previous arrived.
            if !search.loading {
                if let Some(next) = search.next.clone() {
                    self.fetch_page(false, Some(next));
                }
            }
            return;
        }
        let Some(cursor) = self.next else { return };
        let Ok(page) = self.store.get_feed_of(&PLATFORMS, &self.filter, Some(cursor), PAGE) else { return };
        let first_new_row = self.items.len() / self.columns;
        self.items.extend(page.items);
        self.next = page.next;
        // Only the last partial row and the new rows change, so the grid keeps its scroll position.
        self.append_rows(first_new_row);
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
        let channels = all_channels(&self.store);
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
            sub: channel_sub(c).into(),
        }));
        g.set_channels(ModelRc::new(VecModel::from(rows)));
        g.set_channel_count(channels.len() as i32);
        g.set_unseen(unseen as i32);
        let latest = self.store.get_feed_of(&PLATFORMS, &FeedFilter::default(), None, HOME_COUNT);
        let latest: Vec<_> = latest.map(|p| p.items).unwrap_or_default().iter().map(|s| card(s, now)).collect();
        g.set_latest(ModelRc::new(VecModel::from(latest)));
        g.set_chip(if self.filter.unseen_only { 1 } else { 0 });
        g.set_hide_shorts(self.filter.hide_shorts);
        g.set_selected_channel(self.filter.channel_id.clone().unwrap_or_default().into());
        g.set_refreshing(self.progress.is_some());
        let (done, total) = self.progress.unwrap_or_default();
        g.set_sync_done(done as i32);
        g.set_sync_total(total as i32);
        let unloaded: Vec<String> =
            PLATFORMS.iter().flat_map(|p| self.store.unloaded_channels(*p).unwrap_or_default()).collect();
        let last_checked = PLATFORMS.iter().filter_map(|p| self.store.last_checked(*p).ok().flatten()).max();
        g.set_updated(match self.progress {
            Some((done, total)) => format!("Checking {total} channels… {done} done").into(),
            None => match last_checked {
                Some(t) if !unloaded.is_empty() => {
                    format!("Updated {} · {} channels not loaded yet", ago(now, t), unloaded.len()).into()
                }
                Some(t) => format!("Updated {}", ago(now, t)).into(),
                None => SharedString::new(),
            },
        });

        g.set_results(self.search.is_some());
        let (label, title, body) = match &self.search {
            Some(Search { query, results, local: true, loading, error, .. }) if !results.is_empty() => {
                let found = if results.len() == 1 { "1 local match".to_string() } else { format!("{} local matches", results.len()) };
                let then = match (loading, error) {
                    (true, _) => "searching YouTube…",
                    (false, Some(_)) => "couldn’t reach YouTube, Enter tries again",
                    (false, None) => "Enter searches YouTube",
                };
                (format!("{found} for “{query}” · {then}"), String::new(), String::new())
            }
            Some(Search { query, error: Some(e), .. }) => (
                format!("Search for “{query}” failed"),
                "Couldn’t search YouTube".to_string(),
                format!("Check your connection, then press Enter to try again. ({e})"),
            ),
            Some(Search { query, results, loading: true, .. }) if results.is_empty() => (
                format!("Searching YouTube for “{query}”…"),
                "Searching YouTube…".to_string(),
                if self.backend == SearchBackend::YtDlp { "This takes a few seconds." } else { "" }.to_string(),
            ),
            // Typed, nothing local matches, YouTube not asked yet.
            Some(Search { query, local: true, .. }) => (
                format!("No local matches for “{query}”"),
                "Press Enter to search YouTube".to_string(),
                "Videos from your feed and earlier searches show up here as you type.".to_string(),
            ),
            Some(Search { query, results, .. }) if results.is_empty() => (
                format!("No videos on YouTube for “{query}”"),
                format!("Nothing found for “{query}”"),
                if self.filters == Filters::default() { "Try different words." } else { "Try different words or fewer filters." }
                    .to_string(),
            ),
            Some(s) => {
                // The timing note shows how long the search took (and compares RustyPipe with yt-dlp).
                let secs = |ms: u128| ms as f64 / 1000.0;
                let how = match (s.cached, s.revalidating, s.updated_ms, s.first_ms) {
                    (true, true, _, _) => " · from cache, updating…".to_string(),
                    (true, false, _, _) => " · from cache".to_string(),
                    (false, _, Some(ms), _) => format!(" · from cache, updated in {:.1} s", secs(ms)),
                    (false, _, None, Some(ms)) => format!(" · {:.1} s", secs(ms)),
                    _ => String::new(),
                };
                let via = if s.fallback { " · via yt-dlp" } else { "" };
                let more = if s.loading { " · loading more…" } else { "" };
                (format!("{} videos on YouTube for “{}”{how}{via}{more}", s.results.len(), s.query), String::new(), String::new())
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
                    format!(
                        "{}’s feed for this channel returned an error. The app tries again by itself; Refresh tries now.",
                        self.filter.channel_id.as_deref().map_or("YouTube", site_name)
                    ),
                ),
                None if unloaded.len() == channels.len() => (
                    String::new(),
                    "Couldn’t load your channels yet".into(),
                    "Their feeds returned errors. The app tries again by itself; Refresh tries now.".into(),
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

/// One page of yt-dlp results with the search filters; there is no next page.
fn ytdlp_page(query: &str, filters: Filters) -> Result<Page, String> {
    let start = Instant::now();
    let results = ytdlp::search(query, SEARCH_COUNT, filters.sp().as_deref())?;
    Ok(Page { results, next: None, took: start.elapsed() })
}

/// "YouTube", or the site of an RSS channel.
fn site_name(channel_id: &str) -> &'static str {
    match platform_of(channel_id) {
        Platform::Rss => rss::site(channel_id).name(),
        _ => "YouTube",
    }
}

/// The channel row's second line: the site for Odysee, PeerTube and Vimeo channels, then the new videos.
fn channel_sub(c: &daily_wisp_core::ChannelSummary) -> String {
    let site = (c.channel.platform == Platform::Rss).then(|| rss::site(&c.channel.external_id).name());
    match (site, c.unseen) {
        (Some(site), 0) => site.to_string(),
        (Some(site), n) => format!("{site} · {n} new"),
        (None, 0) => String::new(),
        (None, n) => format!("{n} new"),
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
        // YouTube thumbnails are fetched by video id; other sites' by the URL their feed gave.
        thumb_id: match it.platform {
            Platform::YouTube => it.external_id.as_str().into(),
            _ => it.thumbnail_url.as_deref().unwrap_or_default().into(),
        },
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
