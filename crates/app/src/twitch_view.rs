//! Drives the Twitch page (ui/twitch.slint) over the core's Helix client (handover 4.2).
//!
//! Login: the app's own Client ID ships in the binary (`BUNDLED_CLIENT_ID`), so users only connect their
//! account; a Client ID saved in the setting `twitch_client_id` overrides it. The Device Code Grant runs on
//! a thread: it shows the code, polls until the user presses Authorize on twitch.tv/activate,
//! and the tokens go to the OS credential store (src/secret.rs), never the database.
//!
//! Sync: one background pass at a time, on start, every 2 minutes and on Refresh. A pass refreshes the
//! token when it is close to expiring (Twitch's refresh tokens are single use, so only this one place
//! refreshes, and it saves the new pair right away), re-reads the follow list every 6 hours, asks which
//! followed channels are live (one request per 100 live channels), and checks the channels whose past
//! broadcasts are due, with the same adaptive intervals as YouTube. Live streams are kept in memory only.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use daily_wisp_core::twitch::{
    self, Account, ApiError, ChannelResult, DeviceCode, Helix, LiveStream, TokenPoll, Tokens,
};
use daily_wisp_core::ytdlp::{self, TwitchVod};
use daily_wisp_core::{Channel, FeedCursor, FeedFilter, Platform, PollConfig, Store, StoredItem};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::deck_view::unix_now;
use crate::feed_view::{ago, duration, open_url, views};
use crate::player_view::{PlayRequest, PlayerView};
use crate::{secret, ChannelResultData, FeedCardData, MainWindow, TwFeed, TwRow};

const CLIENT_ID_KEY: &str = "twitch_client_id";
/// The app's own Client ID (dev.twitch.tv, Client Type Public: no secret, so it may ship in the binary).
/// While set, users only log in and Settings hides the Client ID field; empty asks each user to register
/// the app and paste theirs. A saved Client ID takes precedence. Registered by the developer, 4 Dec 2026.
const BUNDLED_CLIENT_ID: &str = "8xv45fbnsbsv70ei5nv54k74r2ezch";
const FOLLOWS_SYNCED_KEY: &str = "twitch_follows_synced";
/// Credential name for the tokens.
const SECRET: &str = "twitch";
const CONSOLE_URL: &str = "https://dev.twitch.tv/console/apps/create";
const ACTIVATE_URL: &str = "https://www.twitch.tv/activate";
const PAGE: u32 = 60;
const SYNC_EVERY: Duration = Duration::from_secs(120);
/// Follows change rarely; Refresh re-reads them at once.
const FOLLOWS_EVERY: i64 = 6 * 3600;
/// Refresh the access token (about 4 hours) when less than this is left.
const REFRESH_MARGIN: i64 = 300;
/// Refresh re-checks channels whose broadcasts were last checked longer ago than this.
const MANUAL_STALE: i64 = 300;
/// Past broadcasts fetched per channel.
const VOD_COUNT: u32 = 10;
const PROGRESS_EVERY: usize = 10;
/// Card ids of live streams: `LIVE_ID - index`, and of live search results: `SEARCH_ID - index`. Store ids are
/// positive and -1 means "nothing playing".
const LIVE_ID: i32 = -1000;
const SEARCH_ID: i32 = -1_000_000;
/// Entries in the home page's "Live now" list.
const HOME_COUNT: usize = 6;
/// Past broadcasts of a channel watched without a login: `CHANNEL_VOD_ID - index`.
const CHANNEL_VOD_ID: i32 = -2_000_000;
/// Past broadcasts shown for a channel watched without a login.
const CHANNEL_VODS: u32 = 24;
/// Live streams per search pill search: a multiple of 2, 3 and 4 so the last row is full at common widths.
const SEARCH_COUNT: u32 = 24;

// TwFeed.account
const NO_CLIENT_ID: i32 = 0;
const LOGGED_OUT: i32 = 1;
const CONNECTED: i32 = 2;

#[derive(Debug, Clone)]
struct Session {
    tokens: Tokens,
    account: Account,
}

impl Session {
    /// One value per line; the credential store holds one string.
    fn encode(&self) -> String {
        let t = &self.tokens;
        format!("{}\n{}\n{}\n{}\n{}", t.access, t.refresh, t.expires_at, self.account.user_id, self.account.login)
    }

    fn decode(s: &str) -> Option<Session> {
        let mut l = s.lines();
        let tokens = Tokens { access: l.next()?.into(), refresh: l.next()?.into(), expires_at: l.next()?.parse().ok()? };
        let account = Account { user_id: l.next()?.into(), login: l.next()?.into() };
        (!tokens.access.is_empty() && !account.user_id.is_empty()).then_some(Session { tokens, account })
    }
}

/// What a sync pass hands back. `session` carries refreshed tokens.
enum SyncDone {
    Ok { session: Session, live: Option<Vec<LiveStream>>, error: Option<String> },
    LoggedOut(String),
}

/// Where the sync thread leaves its results before signalling `TwFeed.synced`.
#[derive(Default)]
struct SyncInbox {
    /// Live streams, as soon as they are known, so they show before the broadcast checks finish.
    live: Option<Vec<LiveStream>>,
    /// The finished pass, with the session generation it started with.
    done: Option<(i32, SyncDone)>,
}

type FindOutcome = Result<Vec<ChannelResult>, String>;
/// What a search pill search found: live streams, or for a channel watched without a login, its live stream
/// (if any) and past broadcasts.
#[derive(Default)]
struct Found {
    live: Vec<LiveStream>,
    vods: Vec<TwitchVod>,
}

type SearchOutcome = Result<Found, String>;

/// A search pill search shown in place of the feed until "Back to feed". Logged in, it searches live streams
/// (Helix). Without a login it opens one channel by name or link (yt-dlp), which needs no account.
struct LiveSearch {
    query: String,
    /// Without a login: the channel's login.
    channel: Option<String>,
    /// None while the request runs.
    outcome: Option<SearchOutcome>,
    /// When the results arrived, for their preview thumbnails.
    at: i64,
}

/// Results per channel search: about two screens of rows.
const FIND_COUNT: u32 = 20;

/// The "Find channels" view.
#[derive(Default)]
struct Find {
    query: String,
    /// None before the first search and while one runs.
    outcome: Option<FindOutcome>,
    searching: bool,
}

enum LoginMsg {
    Code(DeviceCode),
    Done(Session),
    Failed(String),
    Expired,
    /// Twitch does not know the saved Client ID: back to the step that asks for it.
    BadClientId,
}

pub struct TwitchView {
    store: Rc<Store>,
    /// None for the in-memory demo database, which another thread cannot open.
    db_path: Option<PathBuf>,
    ui: slint::Weak<MainWindow>,
    rows: Rc<VecModel<TwRow>>,
    columns: usize,
    client_id: Option<String>,
    session: Option<Session>,
    /// Bumped on login and logout, so a pass started with an older session cannot bring it back.
    session_gen: i32,
    live: Vec<LiveStream>,
    live_checked: Option<i64>,
    items: Vec<StoredItem>,
    next: Option<FeedCursor>,
    /// Rows above the broadcasts (headers and live rows), so paging only touches rows after them.
    lead_rows: usize,
    chip: i32,
    syncing: bool,
    /// (done, total) channels checked by the running pass.
    progress: Arc<(AtomicUsize, AtomicUsize)>,
    sync_inbox: Arc<Mutex<SyncInbox>>,
    /// The login in progress; a newer login or a logout bumps it and the old thread stops.
    login_gen: Arc<AtomicI32>,
    login_inbox: Arc<Mutex<Vec<(i32, LoginMsg)>>>,
    code: Option<DeviceCode>,
    code_expired: bool,
    error: String,
    player: Rc<RefCell<PlayerView>>,
    /// "Find channels" while it is open.
    find: Option<Find>,
    /// Bumped per search, so a slow one that finishes after a newer one is dropped.
    find_gen: i32,
    find_inbox: Arc<Mutex<Option<(i32, FindOutcome)>>>,
    search: Option<LiveSearch>,
    search_gen: i32,
    search_inbox: Arc<Mutex<Option<(i32, SearchOutcome)>>>,
    _timer: slint::Timer,
    /// Ticks once a second while a code is shown, for "Waiting · 24:13".
    countdown: slint::Timer,
}

pub fn install(
    ui: &MainWindow,
    store: Rc<Store>,
    db_path: Option<PathBuf>,
    player: Rc<RefCell<PlayerView>>,
) -> Rc<RefCell<TwitchView>> {
    let rows = Rc::new(VecModel::<TwRow>::default());
    let g = ui.global::<TwFeed>();
    g.set_rows(ModelRc::from(rows.clone()));
    // The connect text names where secret.rs keeps the login (Windows Credential Manager by default).
    #[cfg(target_os = "linux")]
    g.set_login_store("your desktop’s keyring".into());
    #[cfg(not(any(windows, target_os = "linux")))]
    g.set_login_store("the app’s data".into());
    let saved = store.setting(CLIENT_ID_KEY).ok().flatten().filter(|c| !c.is_empty());
    let client_id = saved.clone().or_else(|| (!BUNDLED_CLIENT_ID.is_empty()).then(|| BUNDLED_CLIENT_ID.to_string()));
    g.set_client_id(saved.unwrap_or_default().into());
    g.set_bundled_client_id(!BUNDLED_CLIENT_ID.is_empty());
    let session = secret::load(&store, SECRET).as_deref().and_then(Session::decode);
    let demo = db_path.is_none();
    let view = Rc::new(RefCell::new(TwitchView {
        live: if demo { demo_live(unix_now()) } else { Vec::new() },
        live_checked: demo.then(unix_now),
        store,
        db_path,
        ui: ui.as_weak(),
        rows,
        columns: g.get_columns().max(1) as usize,
        client_id,
        session,
        session_gen: 0,
        items: Vec::new(),
        next: None,
        lead_rows: 0,
        chip: 0,
        syncing: false,
        progress: Arc::default(),
        sync_inbox: Arc::default(),
        login_gen: Arc::default(),
        login_inbox: Arc::default(),
        code: None,
        code_expired: false,
        error: String::new(),
        player,
        find: None,
        find_gen: 0,
        find_inbox: Arc::default(),
        search: None,
        search_gen: 0,
        search_inbox: Arc::default(),
        _timer: slint::Timer::default(),
        countdown: slint::Timer::default(),
    }));

    let with = |f: fn(&mut TwitchView)| {
        let weak = Rc::downgrade(&view);
        move || {
            if let Some(v) = weak.upgrade() {
                f(&mut v.borrow_mut());
            }
        }
    };
    g.on_set_chip({
        let v = Rc::downgrade(&view);
        move |chip| {
            if let Some(v) = v.upgrade() {
                let mut v = v.borrow_mut();
                v.chip = chip;
                v.reload();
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
    g.on_hover({
        let v = Rc::downgrade(&view);
        move |id, on| {
            let Some(v) = v.upgrade() else { return };
            let v = v.borrow();
            // A paused live stream falls behind the live edge, so only broadcasts preload.
            let url = if on && id > 0 { v.request(id).map(|r| r.url) } else { None };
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
    g.on_load_more(with(TwitchView::load_more));
    g.on_columns_changed(with(|v| {
        let Some(ui) = v.ui.upgrade() else { return };
        v.columns = ui.global::<TwFeed>().get_columns().max(1) as usize;
        v.regroup();
    }));
    g.on_refresh({
        let v = Rc::downgrade(&view);
        move || {
            if let Some(v) = v.upgrade() {
                start_sync(&v, true);
            }
        }
    });
    g.on_synced({
        let v = Rc::downgrade(&view);
        move || {
            if let Some(v) = v.upgrade() {
                v.borrow_mut().synced();
            }
        }
    });
    g.on_shown({
        let v = Rc::downgrade(&view);
        move || {
            let Some(v) = v.upgrade() else { return };
            let mut view = v.borrow_mut();
            // First visit without channels: show a code right away, like the mockup. With channels already
            // followed, the banner's Connect starts it instead.
            let wanted = view.account() == LOGGED_OUT && view.code.is_none() && !view.code_expired;
            if wanted && view.store.list_channels(Platform::Twitch).is_ok_and(|c| c.is_empty()) {
                view.start_login();
            }
        }
    });
    g.on_connect(with(TwitchView::start_login));
    g.on_login_event(with(TwitchView::login_event));
    g.on_save_client_id({
        let v = Rc::downgrade(&view);
        move |id| {
            if let Some(v) = v.upgrade() {
                v.borrow_mut().save_client_id(id.trim());
            }
        }
    });
    g.on_log_out(with(TwitchView::log_out));
    g.on_search({
        let v = Rc::downgrade(&view);
        move |q| {
            if let Some(v) = v.upgrade() {
                v.borrow_mut().start_search(q.trim());
            }
        }
    });
    g.on_search_done(with(TwitchView::search_done));
    g.on_find_open(with(|v| {
        v.find = Some(Find::default());
        v.publish_find();
    }));
    g.on_find_close(with(|v| {
        v.find = None;
        if let Some(ui) = v.ui.upgrade() {
            ui.global::<TwFeed>().set_find_query(SharedString::new());
        }
        v.publish_find();
    }));
    g.on_find_search({
        let v = Rc::downgrade(&view);
        move |q| {
            if let Some(v) = v.upgrade() {
                v.borrow_mut().find_search(q.trim());
            }
        }
    });
    g.on_find_done(with(TwitchView::find_done));
    g.on_find_toggle({
        let v = Rc::downgrade(&view);
        move |i| {
            let Some(v) = v.upgrade() else { return };
            if v.borrow_mut().find_toggle(i as usize) {
                start_sync(&v, false);
            }
        }
    });
    g.on_open_console(|| open_url(CONSOLE_URL));
    g.on_open_activate(with(|v| {
        let url = v.code.as_ref().map_or(ACTIVATE_URL, |c| c.verification_uri.as_str());
        // Twitch hands back an https link; anything else falls back to the plain page.
        open_url(if url.starts_with("https://www.twitch.tv/") { url } else { ACTIVATE_URL });
    }));

    view.borrow_mut().reload();
    start_sync(&view, false);
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, SYNC_EVERY, {
        let v = Rc::downgrade(&view);
        move || {
            if let Some(view) = v.upgrade() {
                start_sync(&view, false);
                view.borrow().publish_header();
            }
        }
    });
    view.borrow_mut()._timer = timer;
    if ui.get_page() == 2 {
        g.invoke_shown();
    }
    view
}

/// Runs one sync pass on a background thread, unless one is running or nobody is logged in.
/// `manual` (Refresh) also re-reads the follow list and re-checks recently checked channels.
/// The player's Follow button: adds the channel to the app's list (Helix cannot follow on Twitch) and syncs,
/// so its broadcasts and live status show up. Returns false when it could not be saved.
pub fn follow(view: &Rc<RefCell<TwitchView>>, id: &str, name: &str) -> bool {
    let saved = {
        let mut v = view.borrow_mut();
        let channel = Channel { platform: Platform::Twitch, external_id: id.into(), name: name.into() };
        let saved = v.store.upsert_channel(&channel, unix_now()).is_ok();
        v.reload();
        saved
    };
    if saved {
        start_sync(view, false);
    }
    saved
}

fn start_sync(view: &Rc<RefCell<TwitchView>>, manual: bool) {
    let mut v = view.borrow_mut();
    let (Some(path), Some(client_id), Some(session)) = (v.db_path.clone(), v.client_id.clone(), v.session.clone())
    else {
        v.reload();
        return;
    };
    if v.syncing {
        return;
    }
    v.syncing = true;
    v.progress.0.store(0, Ordering::Relaxed);
    v.progress.1.store(0, Ordering::Relaxed);
    v.publish_header();
    let (inbox, progress, ui, generation) = (v.sync_inbox.clone(), v.progress.clone(), v.ui.clone(), v.session_gen);
    drop(v);

    std::thread::spawn(move || {
        let notify = {
            let ui = ui.clone();
            move || {
                let ui = ui.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui.upgrade() {
                        ui.global::<TwFeed>().invoke_synced();
                    }
                });
            }
        };
        let done = match Store::open(&path) {
            Ok(store) => Sync { helix: Helix::new(&client_id), store, session, refreshed: false }
                .run(manual, &progress, &inbox, &notify),
            Err(e) => SyncDone::Ok { session, live: None, error: Some(format!("Couldn’t open the database: {e}")) },
        };
        inbox.lock().unwrap_or_else(|e| e.into_inner()).done = Some((generation, done));
        notify();
    });
}

/// One sync pass, on its own thread and database connection.
struct Sync {
    helix: Helix,
    store: Store,
    session: Session,
    refreshed: bool,
}

impl Sync {
    fn run(&mut self, manual: bool, progress: &(AtomicUsize, AtomicUsize), inbox: &Mutex<SyncInbox>, notify: &dyn Fn()) -> SyncDone {
        let now = unix_now();
        if self.session.tokens.expires_at - now < REFRESH_MARGIN {
            if let Err(e) = self.refresh() {
                return self.give_up(e);
            }
        }
        let synced_at = self.store.setting(FOLLOWS_SYNCED_KEY).ok().flatten().and_then(|t| t.parse::<i64>().ok());
        if manual || synced_at.is_none_or(|t| now - t >= FOLLOWS_EVERY) {
            let user = self.session.account.user_id.clone();
            match self.call(|h, token| h.followed_channels(&user, token)) {
                Ok(follows) => {
                    if twitch::sync_follows(&self.store, &follows, now).is_ok() {
                        let _ = self.store.set_setting(FOLLOWS_SYNCED_KEY, &now.to_string());
                        notify();
                    }
                }
                Err(e) => return self.give_up(e),
            }
        }
        // By id rather than `streams/followed`, so channels added in the app get live status too.
        let ids: Vec<String> = match self.store.list_channels(Platform::Twitch) {
            Ok(channels) => channels.into_iter().map(|c| c.channel.external_id).collect(),
            Err(e) => return self.give_up(ApiError::Other(e.to_string())),
        };
        let live = match self.call(|h, token| h.streams_for(&ids, token)) {
            Ok(live) => live,
            Err(e) => return self.give_up(e),
        };
        // Live streams show while the broadcasts are still being checked.
        inbox.lock().unwrap_or_else(|e| e.into_inner()).live = Some(live.clone());
        notify();

        let due = self.due(now, manual).unwrap_or_default();
        progress.1.store(due.len(), Ordering::Relaxed);
        let cfg = PollConfig::default();
        let (helix, store, access) = (&self.helix, &mut self.store, &self.session.tokens.access);
        let fetch = |id: &str| helix.videos(id, access, VOD_COUNT, unix_now());
        for (i, id) in due.iter().enumerate() {
            // A database error ends the pass; network failures back off per channel inside poll_vods.
            let failed = twitch::poll_vods(store, &cfg, id, unix_now(), &fetch).is_err();
            progress.0.store(i + 1, Ordering::Relaxed);
            if failed {
                break;
            }
            if (i + 1) % PROGRESS_EVERY == 0 {
                notify();
            }
        }
        SyncDone::Ok { session: self.session.clone(), live: Some(live), error: None }
    }

    /// Due channels; on Refresh also those not checked within `MANUAL_STALE`.
    fn due(&self, now: i64, manual: bool) -> daily_wisp_core::Result<Vec<String>> {
        let mut due = self.store.due_channels(Platform::Twitch, now, u32::MAX)?;
        if manual {
            for c in self.store.list_channels(Platform::Twitch)? {
                let id = c.channel.external_id;
                let st = self.store.poll_state(Platform::Twitch, &id)?.unwrap_or_default();
                if st.last_checked.is_none_or(|t| now - t >= MANUAL_STALE) && !due.contains(&id) {
                    due.push(id);
                }
            }
        }
        Ok(due)
    }

    /// A Helix call that refreshes the token once and retries when Twitch answers 401.
    fn call<T>(&mut self, f: impl Fn(&Helix, &str) -> Result<T, ApiError>) -> Result<T, ApiError> {
        match f(&self.helix, &self.session.tokens.access) {
            Err(ApiError::Unauthorized) if !self.refreshed => {
                self.refresh()?;
                f(&self.helix, &self.session.tokens.access)
            }
            r => r,
        }
    }

    /// The old refresh token stops working the moment this succeeds, so the new pair is saved at once.
    fn refresh(&mut self) -> Result<(), ApiError> {
        self.refreshed = true;
        self.session.tokens = self.helix.refresh(&self.session.tokens.refresh, unix_now())?;
        secret::save(&self.store, SECRET, &self.session.encode());
        Ok(())
    }

    fn give_up(&self, e: ApiError) -> SyncDone {
        match e {
            ApiError::Unauthorized => SyncDone::LoggedOut("Your Twitch login expired. Connect again.".into()),
            ApiError::Other(m) => SyncDone::Ok {
                session: self.session.clone(),
                live: None,
                error: Some(format!("Twitch didn’t respond ({m}). Showing what was saved.")),
            },
        }
    }
}

/// The device-code login, on its own thread. Messages go through `inbox` and `TwFeed.login-event`.
fn run_login(
    client_id: String,
    generation: i32,
    current: Arc<AtomicI32>,
    inbox: Arc<Mutex<Vec<(i32, LoginMsg)>>>,
    ui: slint::Weak<MainWindow>,
) {
    let send = |msg: LoginMsg| {
        inbox.lock().unwrap_or_else(|e| e.into_inner()).push((generation, msg));
        let ui = ui.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = ui.upgrade() {
                ui.global::<TwFeed>().invoke_login_event();
            }
        });
    };
    let helix = Helix::new(&client_id);
    let code = match helix.start_device_login(unix_now()) {
        Ok(code) => code,
        Err(ApiError::Unauthorized) => return send(LoginMsg::BadClientId),
        Err(e) => return send(LoginMsg::Failed(format!("Couldn’t start the Twitch login: {e}"))),
    };
    send(LoginMsg::Code(code.clone()));
    loop {
        std::thread::sleep(Duration::from_secs(code.interval));
        if current.load(Ordering::Relaxed) != generation {
            return;
        }
        if unix_now() >= code.expires_at {
            return send(LoginMsg::Expired);
        }
        match helix.poll_device_login(&code, unix_now()) {
            TokenPoll::Pending => {}
            TokenPoll::Granted(tokens) => {
                return match helix.validate(&tokens.access) {
                    Ok(account) => send(LoginMsg::Done(Session { tokens, account })),
                    Err(e) => send(LoginMsg::Failed(format!("Twitch approved, but checking the login failed: {e}"))),
                };
            }
            TokenPoll::Failed(m) => return send(LoginMsg::Failed(format!("Twitch refused the login ({m}). Try a new code."))),
        }
    }
}

impl TwitchView {
    fn demo(&self) -> bool {
        self.db_path.is_none()
    }

    fn account(&self) -> i32 {
        if self.session.is_some() || self.demo() {
            CONNECTED
        } else if self.client_id.is_none() {
            NO_CLIENT_ID
        } else {
            LOGGED_OUT
        }
    }

    fn save_client_id(&mut self, id: &str) {
        // Twitch Client IDs are 30 lowercase letters and digits; anything else is a paste of something else.
        if !(20..=64).contains(&id.len()) || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
            self.error = "That doesn’t look like a Client ID: it is about 30 letters and digits, on the app’s page under Client ID.".into();
            self.publish_header();
            return;
        }
        if self.store.set_setting(CLIENT_ID_KEY, id).is_err() {
            return;
        }
        // Tokens belong to the app that issued them.
        if self.client_id.as_deref() != Some(id) && self.session.is_some() {
            self.log_out();
        }
        self.client_id = Some(id.to_string());
        self.error.clear();
        self.code_expired = false;
        self.publish_header();
        let on_page = self.ui.upgrade().is_some_and(|ui| ui.get_page() == 2);
        if on_page && self.session.is_none() {
            self.start_login();
        }
    }

    fn start_login(&mut self) {
        let Some(client_id) = self.client_id.clone() else { return };
        if self.demo() {
            return;
        }
        let generation = self.login_gen.fetch_add(1, Ordering::Relaxed) + 1;
        self.code = None;
        self.code_expired = false;
        self.error.clear();
        self.publish_header();
        let (current, inbox, ui) = (self.login_gen.clone(), self.login_inbox.clone(), self.ui.clone());
        std::thread::spawn(move || run_login(client_id, generation, current, inbox, ui));
    }

    fn login_event(&mut self) {
        let msgs = std::mem::take(&mut *self.login_inbox.lock().unwrap_or_else(|e| e.into_inner()));
        let current = self.login_gen.load(Ordering::Relaxed);
        for (generation, msg) in msgs {
            if generation != current {
                continue;
            }
            match msg {
                LoginMsg::Code(code) => {
                    self.code = Some(code);
                    self.start_countdown();
                }
                LoginMsg::Done(session) => {
                    secret::save(&self.store, SECRET, &session.encode());
                    self.session = Some(session);
                    self.session_gen += 1;
                    self.code = None;
                    // The follow list is read on the first pass.
                    let _ = self.store.set_setting(FOLLOWS_SYNCED_KEY, "0");
                }
                LoginMsg::Failed(e) => {
                    self.code = None;
                    self.error = e;
                }
                LoginMsg::Expired => {
                    self.code = None;
                    self.code_expired = true;
                }
                LoginMsg::BadClientId if !BUNDLED_CLIENT_ID.is_empty() && self.client_id.as_deref() != Some(BUNDLED_CLIENT_ID) => {
                    // A saved Client ID that Twitch rejects gives way to the app's own.
                    let _ = self.store.set_setting(CLIENT_ID_KEY, "");
                    self.client_id = Some(BUNDLED_CLIENT_ID.to_string());
                    if let Some(ui) = self.ui.upgrade() {
                        ui.global::<TwFeed>().set_client_id(SharedString::new());
                    }
                    self.error = "Twitch didn’t accept the saved Client ID, so the app’s own is used now. Press Connect again.".into();
                }
                LoginMsg::BadClientId => {
                    // The setting and the field keep the value, so it can be corrected rather than retyped.
                    self.client_id = None;
                    self.error = "Twitch doesn’t know this Client ID. Copy it again from your app’s page on dev.twitch.tv (Client Type must be Public).".into();
                }
            }
        }
        if self.code.is_none() {
            self.countdown.stop();
        }
        self.publish_header();
        if self.session.is_some() && !self.syncing {
            // Needs the Rc for the thread's report; the timer's next tick would also do it, a frame later.
            let ui = self.ui.clone();
            slint::Timer::single_shot(Duration::ZERO, move || {
                if let Some(ui) = ui.upgrade() {
                    ui.global::<TwFeed>().invoke_refresh();
                }
            });
        }
    }

    fn start_countdown(&mut self) {
        let ui = self.ui.clone();
        let Some(expires_at) = self.code.as_ref().map(|c| c.expires_at) else { return };
        self.countdown.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
            if let Some(ui) = ui.upgrade() {
                ui.global::<TwFeed>().set_wait_label(wait_label(expires_at, unix_now()).into());
            }
        });
    }

    fn log_out(&mut self) {
        secret::delete(&self.store, SECRET);
        self.session = None;
        self.session_gen += 1;
        self.login_gen.fetch_add(1, Ordering::Relaxed);
        self.code = None;
        self.countdown.stop();
        self.live.clear();
        self.live_checked = None;
        self.reload();
    }

    fn synced(&mut self) {
        let (live, done) = {
            let mut inbox = self.sync_inbox.lock().unwrap_or_else(|e| e.into_inner());
            (inbox.live.take(), inbox.done.take())
        };
        if let Some(live) = live.filter(|_| self.session.is_some()) {
            self.live = live;
            self.live_checked = Some(unix_now());
        }
        if let Some((generation, done)) = done {
            self.syncing = false;
            // Logged out or in again meanwhile: the pass's session is not the current one.
            if generation == self.session_gen {
                match done {
                    SyncDone::Ok { session, live, error } => {
                        self.session = Some(session);
                        if let Some(live) = live {
                            self.live = live;
                            self.live_checked = Some(unix_now());
                        }
                        self.error = error.unwrap_or_default();
                    }
                    SyncDone::LoggedOut(e) => {
                        self.log_out();
                        self.error = e;
                    }
                }
            }
        }
        self.reload();
    }

    fn find_search(&mut self, query: &str) {
        let Some(find) = &mut self.find else { return };
        find.query = query.to_string();
        find.outcome = None;
        find.searching = false;
        if query.is_empty() {
            return self.publish_find();
        }
        if self.db_path.is_none() {
            find.outcome = Some(Ok(demo_results()));
            return self.publish_find();
        }
        let Some((client_id, access)) =
            self.client_id.clone().zip(self.session.as_ref().map(|s| s.tokens.access.clone()))
        else {
            find.outcome = Some(Err("Searching Twitch needs a Twitch login.".into()));
            return self.publish_find();
        };
        find.searching = true;
        self.find_gen += 1;
        self.publish_find();
        let (generation, query, inbox, ui) = (self.find_gen, query.to_string(), self.find_inbox.clone(), self.ui.clone());
        std::thread::spawn(move || {
            let outcome = Helix::new(&client_id).search_channels(&query, &access, FIND_COUNT).map_err(|e| match e {
                // The sync pass owns token refreshes (refresh tokens are single use); it runs every 2 minutes.
                ApiError::Unauthorized => "Twitch didn’t accept the login just now. Try again in a minute.".to_string(),
                ApiError::Other(m) => format!("Couldn’t search Twitch ({m})."),
            });
            *inbox.lock().unwrap_or_else(|e| e.into_inner()) = Some((generation, outcome));
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    ui.global::<TwFeed>().invoke_find_done();
                }
            });
        });
    }

    fn find_done(&mut self) {
        let Some((generation, outcome)) = self.find_inbox.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return;
        };
        // A newer search started, or the view was closed meanwhile.
        let Some(find) = self.find.as_mut().filter(|_| generation == self.find_gen) else { return };
        find.searching = false;
        find.outcome = Some(outcome);
        self.publish_find();
    }

    /// Adds a result to the app's channels, or removes one added here. Returns true when a sync should
    /// fetch the new channel's broadcasts and live status.
    fn find_toggle(&mut self, index: usize) -> bool {
        let Some(Find { outcome: Some(Ok(results)), .. }) = &self.find else { return false };
        let Some(r) = results.get(index) else { return false };
        let sources = self.store.channel_sources(Platform::Twitch).unwrap_or_default();
        let added = match sources.iter().find(|(id, _)| *id == r.id) {
            // Followed on Twitch: the follow sync would only add it back.
            Some((_, false)) => return false,
            Some((_, true)) => {
                let _ = self.store.remove_channel(Platform::Twitch, &r.id);
                self.live.retain(|s| s.user_id != r.id);
                false
            }
            None => {
                let channel = Channel { platform: Platform::Twitch, external_id: r.id.clone(), name: r.name.clone() };
                self.store.upsert_channel(&channel, unix_now()).is_ok()
            }
        };
        self.publish_find();
        self.reload();
        added
    }

    fn publish_find(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<TwFeed>();
        g.set_finding(self.find.is_some());
        let Some(find) = &self.find else {
            g.set_results(ModelRc::default());
            return;
        };
        let (label, results): (String, &[ChannelResult]) = match &find.outcome {
            _ if find.searching => (format!("Searching Twitch for “{}”…", find.query), &[]),
            None => ("Search by name. Results come from Twitch, not your feed.".into(), &[]),
            Some(Err(e)) => (e.clone(), &[]),
            Some(Ok(r)) if r.is_empty() => (format!("No Twitch channels for “{}”", find.query), &[]),
            Some(Ok(r)) => (format!("{} channels on Twitch · results come from Twitch, not your feed", r.len()), r),
        };
        let sources = self.store.channel_sources(Platform::Twitch).unwrap_or_default();
        let rows: Vec<ChannelResultData> = results
            .iter()
            .map(|r| ChannelResultData {
                name: r.name.as_str().into(),
                sub: result_sub(r).into(),
                live: r.live,
                avatar: r.avatar_url.as_str().into(),
                state: match sources.iter().find(|(id, _)| *id == r.id) {
                    None => 0,
                    Some((_, true)) => 1,
                    Some((_, false)) => 2,
                },
            })
            .collect();
        g.set_find_label(label.into());
        g.set_results(ModelRc::new(VecModel::from(rows)));
    }

    /// Searches Twitch's live streams; an empty query goes back to the feed.
    fn start_search(&mut self, query: &str) {
        if query.is_empty() {
            self.search = None;
            if let Some(ui) = self.ui.upgrade() {
                ui.global::<TwFeed>().set_query(SharedString::new());
            }
            return self.regroup_and_publish();
        }
        self.search_gen += 1;
        let mut search = LiveSearch { query: query.to_string(), channel: None, outcome: None, at: unix_now() };
        let token = self.client_id.clone().zip(self.session.as_ref().map(|s| s.tokens.access.clone()));
        let (generation, inbox, ui) = (self.search_gen, self.search_inbox.clone(), self.ui.clone());
        let report = move |outcome: SearchOutcome| {
            *inbox.lock().unwrap_or_else(|e| e.into_inner()) = Some((generation, outcome));
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    ui.global::<TwFeed>().invoke_search_done();
                }
            });
        };
        match token {
            _ if self.demo() => {
                let q = query.to_lowercase();
                let live = demo_live(unix_now()).into_iter().filter(|s| live_matches(s, &q)).collect();
                search.outcome = Some(Ok(Found { live, ..Found::default() }));
            }
            None => match twitch::parse_login(query) {
                Err(e) => search.outcome = Some(Err(e)),
                Ok(login) => {
                    search.channel = Some(login.clone());
                    std::thread::spawn(move || {
                        let outcome = ytdlp::twitch_channel(&login, CHANNEL_VODS).map(|(live, vods)| Found { live: live.into_iter().collect(), vods });
                        report(outcome);
                    });
                }
            },
            Some((client_id, access)) => {
                let query = query.to_string();
                std::thread::spawn(move || {
                    let outcome = Helix::new(&client_id).search_live(&query, &access, SEARCH_COUNT).map_err(|e| match e {
                        // Only the sync pass refreshes tokens (single use); it runs every 2 minutes.
                        ApiError::Unauthorized => "Twitch didn’t accept the login just now. Try again in a minute.".to_string(),
                        ApiError::Other(m) => format!("Couldn’t search Twitch ({m})."),
                    });
                    report(outcome.map(|live| Found { live, ..Found::default() }));
                });
            }
        }
        self.search = Some(search);
        self.regroup_and_publish();
    }

    fn search_done(&mut self) {
        let Some((generation, outcome)) = self.search_inbox.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return;
        };
        // A newer search started, or the user went back to the feed meanwhile.
        let Some(search) = self.search.as_mut().filter(|_| generation == self.search_gen) else { return };
        search.outcome = Some(outcome);
        search.at = unix_now();
        self.regroup_and_publish();
    }

    fn search_results(&self) -> &[LiveStream] {
        match &self.search {
            Some(LiveSearch { outcome: Some(Ok(r)), .. }) => &r.live,
            _ => &[],
        }
    }

    fn search_vods(&self) -> &[TwitchVod] {
        match &self.search {
            Some(LiveSearch { outcome: Some(Ok(r)), .. }) => &r.vods,
            _ => &[],
        }
    }

    fn regroup_and_publish(&mut self) {
        self.regroup();
        self.publish_header();
    }

    fn filter(&self) -> FeedFilter {
        FeedFilter { unseen_only: self.chip == 2, ..FeedFilter::default() }
    }

    fn reload(&mut self) {
        if self.chip == 1 {
            self.items.clear();
            self.next = None;
        } else if let Ok(page) = self.store.get_feed(Platform::Twitch, &self.filter(), None, PAGE) {
            self.items = page.items;
            self.next = page.next;
        }
        self.regroup();
        self.publish_header();
    }

    fn load_more(&mut self) {
        if self.search.is_some() {
            return;
        }
        let Some(cursor) = self.next else { return };
        let Ok(page) = self.store.get_feed(Platform::Twitch, &self.filter(), Some(cursor), PAGE) else { return };
        let first_new_row = self.items.len() / self.columns;
        self.items.extend(page.items);
        self.next = page.next;
        // Only the last partial row and the new rows change, so the list keeps its scroll position.
        for (i, row) in self.item_rows(first_new_row).into_iter().enumerate() {
            let at = self.lead_rows + first_new_row + i;
            if at < self.rows.row_count() {
                self.rows.set_row_data(at, row);
            } else {
                self.rows.push(row);
            }
        }
    }

    fn regroup(&mut self) {
        let now = unix_now();
        let mut rows = Vec::new();
        if let Some(search) = &self.search {
            let live: Vec<_> = self
                .search_results()
                .iter()
                .enumerate()
                .map(|(i, s)| FeedCardData { id: SEARCH_ID - i as i32, ..live_card(0, s, now, search.at) })
                .collect();
            let vods: Vec<_> = self.search_vods().iter().enumerate().map(|(i, v)| channel_vod_card(i, v, search, now)).collect();
            // A channel opened by name gets the feed's sections; live search results are one grid.
            let titled = search.channel.is_some() && !live.is_empty() && !vods.is_empty();
            if titled {
                rows.push(header("Live now", live.len(), true));
            }
            rows.extend(live.chunks(self.columns).map(cards_row));
            if titled {
                rows.push(header("Past broadcasts", 0, false));
            }
            rows.extend(vods.chunks(self.columns).map(cards_row));
            self.lead_rows = 0;
            self.rows.set_vec(rows);
            return;
        }
        let show_live = self.chip != 2 && !self.live.is_empty();
        if show_live {
            if self.chip == 0 {
                rows.push(header("Live now", self.live.len(), true));
            }
            let bucket = self.live_checked.unwrap_or(0);
            let cards: Vec<_> = self.live.iter().enumerate().map(|(i, s)| live_card(i, s, now, bucket)).collect();
            rows.extend(cards.chunks(self.columns).map(cards_row));
            if self.chip == 0 && !self.items.is_empty() {
                rows.push(header("Recent broadcasts", 0, false));
            }
        }
        self.lead_rows = rows.len();
        rows.extend(self.item_rows(0));
        self.rows.set_vec(rows);
    }

    fn item_rows(&self, from_row: usize) -> Vec<TwRow> {
        let now = unix_now();
        let cards: Vec<_> = self.items.iter().skip(from_row * self.columns).map(|s| vod_card(s, now)).collect();
        cards.chunks(self.columns).map(cards_row).collect()
    }

    fn toggle_seen(&mut self, id: i64) {
        let Some(pos) = self.items.iter().position(|s| s.id == id) else { return };
        let seen = !self.items[pos].item.seen;
        if self.store.mark_seen(id, seen).is_err() {
            return;
        }
        if self.chip == 2 && seen {
            self.reload();
            return;
        }
        self.items[pos].item.seen = seen;
        let row = pos / self.columns;
        if let Some(r) = self.item_rows(row).into_iter().next() {
            self.rows.set_row_data(self.lead_rows + row, r);
        }
        self.publish_header();
    }

    fn open(&mut self, id: i32) {
        let Some(req) = self.request(id) else { return };
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<TwFeed>().set_playing(id);
        }
        self.player.borrow_mut().play(req);
        if self.items.iter().any(|s| s.id == i64::from(id) && !s.item.seen) {
            self.toggle_seen(id.into());
        }
    }

    fn request(&self, id: i32) -> Option<PlayRequest> {
        if id <= CHANNEL_VOD_ID {
            let v = self.search_vods().get((CHANNEL_VOD_ID - id) as usize)?;
            let channel = self.search.as_ref().and_then(|s| s.channel.clone()).unwrap_or_default();
            // No user id without a login, so no Follow button.
            return Some(PlayRequest { url: v.url(), title: v.title.clone(), channel, channel_id: String::new(), page: 2 });
        }
        if id <= LIVE_ID {
            let s = if id <= SEARCH_ID {
                self.search_results().get((SEARCH_ID - id) as usize)?
            } else {
                self.live.get((LIVE_ID - id) as usize)?
            };
            return Some(PlayRequest {
                url: s.url(),
                title: s.title.clone(),
                channel: s.name.clone(),
                channel_id: s.user_id.clone(),
                page: 2,
            });
        }
        let s = self.items.iter().find(|s| s.id == i64::from(id))?;
        Some(PlayRequest {
            url: s.item.url.clone(),
            title: s.item.title.clone(),
            channel: s.item.channel_name.clone(),
            channel_id: s.item.channel_id.clone(),
            page: 2,
        })
    }

    fn publish_header(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<TwFeed>();
        let now = unix_now();
        let channels = self.store.list_channels(Platform::Twitch).unwrap_or_default();
        let account = self.account();
        g.set_account(account);
        g.set_login(self.session.as_ref().map(|s| s.account.login.as_str()).unwrap_or("demo").into());
        g.set_code(self.code.as_ref().map(|c| c.user_code.as_str()).unwrap_or_default().into());
        g.set_code_expired(self.code_expired);
        if let Some(c) = &self.code {
            g.set_wait_label(wait_label(c.expires_at, now).into());
        }
        g.set_error(self.error.as_str().into());
        g.set_channel_count(channels.len() as i32);
        g.set_unseen(channels.iter().map(|c| c.unseen).sum::<u32>() as i32);
        g.set_live_count(self.live.len() as i32);
        // Names only on the home page, so no preview bucket.
        let live_now: Vec<_> = self.live.iter().take(HOME_COUNT).enumerate().map(|(i, s)| live_card(i, s, now, 0)).collect();
        g.set_live_now(ModelRc::new(VecModel::from(live_now)));
        g.set_chip(self.chip);
        g.set_refreshing(self.syncing);
        let (done, total) = (self.progress.0.load(Ordering::Relaxed), self.progress.1.load(Ordering::Relaxed));
        g.set_sync_done(if self.syncing { done as i32 } else { 0 });
        g.set_sync_total(if self.syncing { total as i32 } else { 0 });
        g.set_updated(if self.syncing && total > 0 {
            format!("Checking {total} channels… {done} done").into()
        } else if self.syncing {
            "Checking Twitch…".into()
        } else {
            let vods = self.store.last_checked(Platform::Twitch).ok().flatten();
            match (self.live_checked, vods) {
                (Some(l), Some(v)) => format!("Live status {} · VODs {}", ago(now, l), ago(now, v)).into(),
                (Some(l), None) => format!("Live status {}", ago(now, l)).into(),
                _ => SharedString::new(),
            }
        });

        g.set_search_mode(self.search.is_some());
        let (label, title, body): (String, String, String) = match &self.search {
            Some(LiveSearch { channel: Some(login), outcome, .. }) => match outcome {
                None => (format!("Loading “{login}” from Twitch…"), "Loading the channel…".into(), String::new()),
                Some(Err(e)) => (format!("Couldn’t open “{login}”"), "Couldn’t open that channel".into(), e.clone()),
                Some(Ok(f)) => {
                    let name = f.live.first().map_or(login.as_str(), |s| s.name.as_str());
                    let state = if f.live.is_empty() { "offline" } else { "live now" };
                    let past = match f.vods.len() {
                        0 => "no past broadcasts".to_string(),
                        1 => "1 past broadcast".to_string(),
                        n => format!("{n} past broadcasts"),
                    };
                    let empty = f.live.is_empty() && f.vods.is_empty();
                    (
                        format!("{name} · {state} · {past}"),
                        if empty { format!("{name} is offline") } else { String::new() },
                        if empty { "This channel keeps no past broadcasts. Come back when it’s live.".into() } else { String::new() },
                    )
                }
            },
            // Without a login, text that is not a channel name only gets the hint.
            Some(LiveSearch { outcome: Some(Err(e)), channel: None, .. }) if account != CONNECTED => {
                ("Not a channel name".into(), "Not a channel name".into(), e.clone())
            }
            Some(LiveSearch { query, outcome: None, .. }) => {
                (format!("Searching Twitch for “{query}”…"), "Searching Twitch…".into(), String::new())
            }
            Some(LiveSearch { query, outcome: Some(Err(e)), .. }) => {
                (format!("Search for “{query}” failed"), "Couldn’t search Twitch".into(), e.clone())
            }
            Some(LiveSearch { query, outcome: Some(Ok(r)), .. }) if r.live.is_empty() => (
                format!("Nobody live on Twitch for “{query}”"),
                format!("Nobody is live for “{query}”"),
                "Only live channels are searched. Try a streamer’s name or other words.".into(),
            ),
            Some(LiveSearch { query, outcome: Some(Ok(r)), .. }) => {
                let n = if r.live.len() == 1 { "1 live stream".to_string() } else { format!("{} live streams", r.live.len()) };
                (format!("{n} on Twitch for “{query}”"), String::new(), String::new())
            }
            None => (String::new(), String::new(), String::new()),
        };
        g.set_results_label(label.into());
        if self.search.is_some() {
            g.set_empty_title(title.into());
            g.set_empty_body(body.into());
            return;
        }

        let (title, body) = if account != CONNECTED && channels.is_empty() {
            ("Watch any Twitch channel", "Type a channel’s name or paste its link above. Its live stream and past broadcasts play right here, no account needed.")
        } else if account == CONNECTED && channels.is_empty() && self.live.is_empty() {
            if self.syncing {
                ("Loading your follows…", "This takes a moment the first time.")
            } else {
                ("You don’t follow anyone on Twitch yet", "Use Find channels to add some, or follow channels on Twitch and press Refresh.")
            }
        } else if self.chip == 1 && self.live.is_empty() {
            ("Nobody you follow is live", "Live channels show up here. The app checks every 2 minutes.")
        } else if self.chip != 1 && self.items.is_empty() && self.live.is_empty() {
            if self.chip == 2 {
                ("All caught up", "No unwatched broadcasts.")
            } else if self.syncing {
                ("Checking your channels…", "Past broadcasts show up here as each channel is checked.")
            } else {
                ("No past broadcasts yet", "Channels that keep their broadcasts (VODs) show them here.")
            }
        } else {
            ("", "")
        };
        g.set_empty_title(title.into());
        g.set_empty_body(body.into());
    }
}

/// Called when the player closes, like `YtFeed.playing`.
pub fn clear_playing(ui: &MainWindow) {
    ui.global::<TwFeed>().set_playing(-1);
}

fn header(text: &str, count: usize, live: bool) -> TwRow {
    TwRow { header: text.into(), count: count as i32, live, cards: ModelRc::default() }
}

fn cards_row(cards: &[FeedCardData]) -> TwRow {
    TwRow { cards: ModelRc::new(VecModel::from(cards.to_vec())), ..TwRow::default() }
}

fn vod_card(s: &StoredItem, now: i64) -> FeedCardData {
    let it = &s.item;
    FeedCardData {
        id: s.id as i32,
        title: it.title.as_str().into(),
        channel: it.channel_name.as_str().into(),
        when: ago(now, it.published_at).into(),
        duration: it.duration_secs.map(duration).unwrap_or_default().into(),
        seen: it.seen,
        thumb_id: it.thumbnail_url.clone().unwrap_or_default().into(),
        ..Default::default()
    }
}

/// `bucket` changes with each live check, so the cards ask for a fresh preview (src/thumb_view.rs).
fn live_card(index: usize, s: &LiveStream, now: i64, bucket: i64) -> FeedCardData {
    FeedCardData {
        id: LIVE_ID - index as i32,
        title: s.title.as_str().into(),
        channel: s.name.as_str().into(),
        when: format!("Live · {}", uptime(now - s.started_at)).into(),
        thumb_id: if s.thumbnail_url.is_empty() { SharedString::new() } else { format!("{}#{bucket}", s.thumbnail_url).into() },
        live: true,
        // yt-dlp (no login) gives no count.
        viewers: if s.viewers == 0 { SharedString::new() } else { viewers(s.viewers).into() },
        ..Default::default()
    }
}

/// A past broadcast of a channel opened without a login. The date comes from the thumbnail; views stand in
/// when it is missing.
fn channel_vod_card(index: usize, v: &TwitchVod, search: &LiveSearch, now: i64) -> FeedCardData {
    let live_name = search.outcome.as_ref().and_then(|o| o.as_ref().ok()).and_then(|f| f.live.first()).map(|s| s.name.clone());
    let channel = live_name.or_else(|| search.channel.clone()).unwrap_or_default();
    FeedCardData {
        id: CHANNEL_VOD_ID - index as i32,
        title: v.title.as_str().into(),
        channel: channel.into(),
        when: match (v.started_at, v.views) {
            (Some(t), _) => ago(now, t),
            (None, Some(n)) => views(n),
            (None, None) => String::new(),
        }
        .into(),
        duration: v.duration_secs.map(duration).unwrap_or_default().into(),
        thumb_id: v.thumbnail_url.as_str().into(),
        ..Default::default()
    }
}

/// "Live · Minecraft · day 41 of the city build", or "Minecraft · last title" while offline.
fn result_sub(r: &ChannelResult) -> String {
    let parts: Vec<&str> =
        [if r.live { "Live" } else { "" }, r.game.as_str(), r.title.as_str()].into_iter().filter(|p| !p.is_empty()).collect();
    parts.join(" · ")
}

/// Demo search: words found in the channel name, title or game (`query` is lowercase).
fn live_matches(s: &LiveStream, query: &str) -> bool {
    query.split_whitespace().all(|w| {
        [&s.name, &s.title, &s.game].iter().any(|f| f.to_lowercase().contains(w))
    })
}

/// "12m", "2h 14m".
fn uptime(secs: i64) -> String {
    let m = secs.max(0) / 60;
    if m < 60 { format!("{m}m") } else { format!("{}h {:02}m", m / 60, m % 60) }
}

/// "73", "864", "1.2k", "18.4k", "120k".
fn viewers(n: u32) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..100_000 => format!("{:.1}k", n as f64 / 1000.0).replace(".0k", "k"),
        _ => format!("{}k", n / 1000),
    }
}

/// "Waiting · 24:13", or "Code expired" once the time is up.
fn wait_label(expires_at: i64, now: i64) -> String {
    let left = expires_at - now;
    if left <= 0 { "Code expired".into() } else { format!("Waiting · {}:{:02}", left / 60, left % 60) }
}

/// Live streams for `--demo`, which has no account.
fn demo_live(now: i64) -> Vec<LiveStream> {
    let s = |name: &str, title: &str, game: &str, viewers: u32, mins: i64| LiveStream {
        user_id: format!("demo-{name}"),
        login: name.to_lowercase(),
        name: name.into(),
        title: title.into(),
        game: game.into(),
        viewers,
        started_at: now - mins * 60,
        thumbnail_url: String::new(),
    };
    vec![
        s("Shroud", "chill ranked grind, then maybe that new survival game", "VALORANT", 18_400, 134),
        s("japanesewithkaname", "日本語で雑談 — slow Japanese chat for learners | !anki !discord", "Just Chatting", 1_200, 47),
        s("MinecraftBuilds_Kaz", "Building a whole medieval city block by block — day 41", "Minecraft", 864, 302),
        s("kiwo", "cozy sunday art stream", "Art", 73, 12),
    ]
}

/// Search results for `--demo`: one channel already followed, one live.
fn demo_results() -> Vec<ChannelResult> {
    let r = |id: &str, name: &str, game: &str, live: bool, title: &str| ChannelResult {
        id: id.into(),
        login: name.to_lowercase(),
        name: name.into(),
        game: game.into(),
        live,
        title: title.into(),
        avatar_url: String::new(),
    };
    vec![
        r("demo-kaz", "MinecraftBuilds_Kaz", "Minecraft", true, "Building a whole medieval city block by block — day 41"),
        r("demo-hermit", "HermitBuilds", "Minecraft", false, "Hardcore season 3, episode 12"),
        r("demo-redstone", "RedstoneRachel", "Minecraft", true, "Fully automatic sugar cane farm, 0 to 40k/h"),
        r("demo-cozy", "cozy_blocks", "Minecraft", false, "Cottage builds and lo-fi"),
        r("demo-speed", "speedrun_minecraft", "Minecraft", false, "Any% glitchless practice"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_round_trips_and_rejects_partial_values() {
        let s = Session {
            tokens: Tokens { access: "a".into(), refresh: "r".into(), expires_at: 42 },
            account: Account { user_id: "1".into(), login: "me".into() },
        };
        let back = Session::decode(&s.encode()).unwrap();
        assert_eq!((back.tokens, back.account.login), (s.tokens, "me".to_string()));
        assert!(Session::decode("a\nr\n42").is_none());
        assert!(Session::decode("a\nr\nsoon\n1\nme").is_none());
    }

    #[test]
    fn result_lines() {
        let mut r = demo_results().remove(0);
        assert_eq!(result_sub(&r), "Live · Minecraft · Building a whole medieval city block by block — day 41");
        (r.live, r.game, r.title) = (false, String::new(), "hi".into());
        assert_eq!(result_sub(&r), "hi");
    }

    #[test]
    fn demo_search_matches_every_word() {
        let live = demo_live(0);
        let hits = |q: &str| live.iter().filter(|s| live_matches(s, q)).count();
        assert_eq!(hits("minecraft"), 1);
        assert_eq!(hits("japanese chat"), 1);
        assert_eq!(hits("minecraft chat"), 0);
    }

    #[test]
    fn labels() {
        assert_eq!(viewers(73), "73");
        assert_eq!(viewers(1_000), "1k");
        assert_eq!(viewers(1_249), "1.2k");
        assert_eq!(viewers(18_400), "18.4k");
        assert_eq!(viewers(120_500), "120k");
        assert_eq!(uptime(12 * 60), "12m");
        assert_eq!(uptime(134 * 60), "2h 14m");
        assert_eq!(wait_label(100, 100), "Code expired");
        assert_eq!(wait_label(100 + 24 * 60 + 13, 100), "Waiting · 24:13");
    }
}