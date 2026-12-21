//! Drives the player (ui/player.slint, handover 9.1) over the core's mpv controller.
//!
//! mpv draws into a native child window (src/video_surface.rs) that follows whichever VideoSlot exists:
//! under the dark strip or in the mini player, and covers the monitor in fullscreen. The window shows only
//! once mpv has a frame; until then the slot shows the UI's loading or error panel.
//!
//! On the feed pages (YouTube, Twitch) one mpv waits idle, and resting the pointer on a card preloads that
//! video paused, so a click usually only has to unpause it (about 2 s of yt-dlp and 1.5 s of buffering
//! saved). Leaving the feed pages kills mpv unless a video still plays in the mini player.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::Duration;

use daily_wisp_core::player::{find_player, CacheSize, Mpv, MpvEvent, MpvOptions, Quality};
use daily_wisp_core::youtube_play::{self, Prefetcher};
use daily_wisp_core::{Platform, Store};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::feed_view::open_url;
use crate::media_session::{self, Button, NowPlaying, Source};
use crate::video_surface::VideoSurface;
use crate::{MainWindow, Player, YtFeed};

/// How long the pointer rests on a card before its video preloads, so sweeping over the grid loads nothing.
const HOVER_DELAY: Duration = Duration::from_millis(350);
/// Settings keys: the default quality, and an mpv path for installs the search does not find.
const QUALITY_KEY: &str = "player_quality";
/// The video volume the user last set (0-100), kept across videos and app starts. The music player keeps its
/// own (music.volume).
const VOLUME_KEY: &str = "player_volume";
/// How long the volume has to stay put before it is saved.
const VOLUME_SAVE_DELAY: Duration = Duration::from_secs(1);
pub(crate) const MPV_PATH_KEY: &str = "mpv_path";

// Player.state
const CLOSED: i32 = 0;
const RESOLVING: i32 = 1;
const PLAYING: i32 = 2;
const ERROR: i32 = 3;

// Player.event kinds, from mpv's thread.
const EV_PLAYING: i32 = 1;
const EV_FAILED: i32 = 2;
const EV_FULLSCREEN_ON: i32 = 3;
const EV_FULLSCREEN_OFF: i32 = 4;
const EV_EXITED: i32 = 5;
const EV_PAUSED: i32 = 6;
const EV_RESUMED: i32 = 7;
const EV_VOLUME: i32 = 8;
const EV_QUALITY: i32 = 9;
const EV_SLOW: i32 = 10;
/// Fresh links fetched per video when YouTube serves one at a crawl; past that the connection itself is slow.
const MAX_REFETCHES: u32 = 2;

type Rect = (f32, f32, f32, f32);

/// What to play, and where it was opened from.
pub struct PlayRequest {
    pub url: String,
    pub title: String,
    pub channel: String,
    /// The channel's external id, for the Follow button; empty when unknown.
    pub channel_id: String,
    /// The page that shows the player: 1 YouTube, 2 Twitch, 8 Downloads.
    pub page: i32,
    /// A saved copy to play instead of streaming `url` (Downloads page). `url` stays the video's link, for
    /// copying it, the browser and the media session's picture.
    pub local: Option<LocalMedia>,
}

/// A downloaded video on disk.
#[derive(Clone, Debug, PartialEq)]
pub struct LocalMedia {
    pub file: PathBuf,
    /// Its sound, when that was saved as a file of its own (no ffmpeg).
    pub audio: Option<PathBuf>,
}

impl PlayRequest {
    /// What mpv has loaded for this request: the saved file, or the link.
    fn load_key(&self) -> String {
        match &self.local {
            Some(l) => l.file.to_string_lossy().into_owned(),
            None => self.url.clone(),
        }
    }
}

/// The file mpv has loaded: preloaded (paused, hidden) or playing.
struct Loaded {
    /// The link, or a saved file's path (`PlayRequest::load_key`).
    url: String,
    quality: Quality,
    /// mpv has its first frame.
    ready: bool,
    /// A preload failed; a click loads it again and shows the error if it fails twice.
    failed: bool,
}

fn is_feed_page(page: i32) -> bool {
    page == 1 || page == 2
}

pub struct PlayerView {
    me: Weak<RefCell<PlayerView>>,
    ui: slint::Weak<MainWindow>,
    store: Rc<Store>,
    /// Created when first needed, once the app window exists.
    surface: Option<VideoSurface>,
    mpv: Option<Mpv>,
    loaded: Option<Loaded>,
    current: Option<PlayRequest>,
    quality: Quality,
    state: i32,
    /// The page the app shows.
    page: i32,
    /// Bumped per mpv start, so events from an mpv that was replaced or killed are dropped.
    generation: i32,
    /// The card the pointer rests on, preloaded once `hover_timer` fires.
    hovered: Option<String>,
    hover_timer: slint::Timer,
    /// Resolves the YouTube cards on screen before they are hovered or clicked. Started on first use.
    prefetcher: Option<Prefetcher>,
    /// Links to resolve once the YouTube page shows, so starting the app on another page costs nothing.
    prefetch_later: Vec<String>,
    /// The current VideoSlot's place. Shared with the `place` callback, which can run while the view is
    /// borrowed (a slot is created during a property change the view made).
    rect: Rc<Cell<Option<Rect>>>,
    /// mpv paused the open video (its own button or the Windows media session).
    paused: bool,
    /// The volume the user last set (`VOLUME_KEY`), given to each mpv the view starts.
    volume: u32,
    /// Saves `volume` once it stops changing (`VOLUME_SAVE_DELAY`).
    volume_timer: slint::Timer,
    /// Fresh links fetched for the open video after slow downloads (`MAX_REFETCHES`).
    refetches: u32,
    /// mpv was told to decode only keyframes while the app is minimized (`on_minimized`).
    video_off: bool,
}

pub fn install(ui: &MainWindow, store: Rc<Store>) -> Rc<RefCell<PlayerView>> {
    let quality = saved_quality(&store).unwrap_or(Quality::P1080);
    let volume = store.setting(VOLUME_KEY).ok().flatten().and_then(|v| v.parse::<u32>().ok()).unwrap_or(100).min(100);
    let g = ui.global::<Player>();
    let labels: Vec<SharedString> = Quality::ALL.iter().map(|q| q.label().into()).collect();
    g.set_qualities(ModelRc::from(Rc::new(VecModel::from(labels))));
    g.set_quality(index(quality));
    let rect = Rc::new(Cell::new(None));
    let view = Rc::new_cyclic(|me| {
        RefCell::new(PlayerView {
            me: me.clone(),
            ui: ui.as_weak(),
            store,
            surface: None,
            mpv: None,
            loaded: None,
            current: None,
            quality,
            state: CLOSED,
            page: ui.get_page(),
            generation: 0,
            hovered: None,
            hover_timer: slint::Timer::default(),
            prefetcher: None,
            prefetch_later: Vec::new(),
            rect: rect.clone(),
            paused: false,
            volume,
            volume_timer: slint::Timer::default(),
            refetches: 0,
            video_off: false,
        })
    });
    crate::video_surface::on_minimized({
        let weak = Rc::downgrade(&view);
        move |minimized| {
            if let Some(v) = weak.upgrade() {
                v.borrow_mut().on_minimized(minimized);
            }
        }
    });

    let with = |f: fn(&mut PlayerView)| {
        let weak = Rc::downgrade(&view);
        move || {
            if let Some(v) = weak.upgrade() {
                f(&mut v.borrow_mut());
            }
        }
    };
    g.on_close(with(PlayerView::close));
    // The Windows media session's buttons (a phone through Phone Link or KDE Connect, media keys).
    let weak = Rc::downgrade(&view);
    media_session::on_button(Source::Video, move |b| {
        let Some(v) = weak.upgrade() else { return };
        let mut v = v.borrow_mut();
        match (b, &v.mpv) {
            (Button::Play, Some(mpv)) => mpv.set_paused(false),
            (Button::Pause, Some(mpv)) => mpv.set_paused(true),
            (Button::Stop, _) => v.close(),
            _ => {}
        }
    });
    g.on_expanded(with(|v| {
        if let Some(surface) = v.surface.as_ref().filter(|_| v.state == PLAYING) {
            surface.focus_video();
        }
    }));
    g.on_retry(with(PlayerView::start));
    g.on_retry_lower(with(|v| {
        if let Some(lower) = v.quality.lower() {
            v.set_quality(lower, false);
        }
    }));
    g.on_open_browser(with(|v| {
        if let Some(req) = &v.current {
            open_url(&req.url);
        }
    }));
    g.on_set_quality({
        let weak = Rc::downgrade(&view);
        move |i| {
            if let (Some(v), Some(&q)) = (weak.upgrade(), Quality::ALL.get(i as usize)) {
                v.borrow_mut().set_quality(q, true);
            }
        }
    });
    g.on_page_changed({
        let weak = Rc::downgrade(&view);
        move |page| {
            if let Some(v) = weak.upgrade() {
                v.borrow_mut().on_page(page);
            }
        }
    });
    g.on_place({
        let weak = Rc::downgrade(&view);
        move |x, y, w, h| {
            rect.set(Some((x, y, w, h)));
            // When the view is busy, it places the window itself once it is done.
            if let Some(v) = weak.upgrade() {
                if let Ok(v) = v.try_borrow() {
                    v.place_surface();
                }
            }
        }
    });
    g.on_event({
        let weak = Rc::downgrade(&view);
        move |generation, kind, text| {
            if let Some(v) = weak.upgrade() {
                v.borrow_mut().on_event(generation, kind, text.into());
            }
        }
    });
    // The start page gets no change event, and mpv's window needs the app window's native handle, which
    // is not there yet in the event loop's first pass.
    slint::Timer::single_shot(Duration::from_millis(300), {
        let weak = Rc::downgrade(&view);
        move || {
            if let Some(v) = weak.upgrade() {
                let mut v = v.borrow_mut();
                let page = v.page;
                v.on_page(page);
            }
        }
    });
    view
}

fn index(q: Quality) -> i32 {
    Quality::ALL.iter().position(|&x| x == q).unwrap_or(0) as i32
}

fn saved_quality(store: &Store) -> Option<Quality> {
    store.setting(QUALITY_KEY).ok().flatten().and_then(|k| Quality::from_key(&k))
}

/// mpv's cache folder. In the temp folder: mpv removes its cache file itself, and Windows cleans up after
/// a crash.
fn cache_dir() -> PathBuf {
    std::env::temp_dir().join("DailyWisp-mpv")
}

/// The cache for the next video: above 5 GB free on the cache drive, the whole video is read ahead to
/// disk while it plays, so jumps on the timeline seldom wait for the network (core `CacheSize`).
fn cache_size() -> CacheSize {
    CacheSize::for_free_space(free_bytes(&cache_dir()))
}

/// Bytes free for this user on the drive holding `dir`.
fn free_bytes(dir: &std::path::Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0u64;
    // SAFETY: `wide` is NUL-terminated and outlives the call; the null pointers skip the totals.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then_some(free)
}

/// The skin's colors (ModernZ options) for the platform of `url`: the accent.youtube.onDark /
/// accent.twitch.onDark tokens (the seek bar sits on dark video) with the plain accent for the handle, over
/// a near-black tinted the same way. The warm defaults in script-opts/modernz.conf are never seen while playing.
fn set_skin_colors(mpv: &Mpv, url: &str) {
    let (accent, handle, dark) =
        if url.contains("twitch.tv") { ("#B57EE6", "#7927B7", "#18131F") } else { ("#F06A6A", "#D72C2C", "#1F1515") };
    for (key, value) in [
        ("seekbarfg_color", accent),
        ("seek_handle_color", handle),
        ("seek_handle_border_color", accent),
        ("hover_effect_color", accent),
        ("nibble_color", accent),
        ("osc_color", dark),
    ] {
        mpv.set_script_opt(&format!("modernz-{key}"), value);
    }
}

impl PlayerView {
    pub fn play(&mut self, req: PlayRequest) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<Player>();
        g.set_title(req.title.as_str().into());
        g.set_url(req.url.as_str().into());
        g.set_channel(req.channel.as_str().into());
        g.set_page(req.page);
        g.set_local(req.local.is_some());
        g.set_mini(false);
        // A lower quality picked after an error applies to that video only.
        self.quality = saved_quality(&self.store).unwrap_or(self.quality);
        g.set_quality(index(self.quality));
        g.set_follow_state(i32::from(self.can_follow(&req)));
        self.current = Some(req);
        self.refetches = 0;
        self.hovered = None;
        self.start();
    }

    /// The video's channel is known and not in the app's list yet.
    fn can_follow(&self, req: &PlayRequest) -> bool {
        let platform = if req.page == 2 { Platform::Twitch } else { crate::feed_view::platform_of(&req.channel_id) };
        !req.channel_id.is_empty()
            && self
                .store
                .channel_sources(platform)
                .is_ok_and(|followed| !followed.iter().any(|(id, _)| *id == req.channel_id))
    }

    /// The open video, for the Download button.
    pub fn current(&self) -> Option<&PlayRequest> {
        self.current.as_ref()
    }

    /// The quality videos play at, which downloads use too.
    pub fn quality(&self) -> Quality {
        self.quality
    }

    /// Whether the open video plays from `file` (a download that is about to be deleted).
    pub fn plays_file(&self, file: &Path) -> bool {
        self.current.as_ref().and_then(|r| r.local.as_ref()).is_some_and(|l| l.file == file || l.audio.as_deref() == Some(file))
    }

    /// The playing video's channel for the Follow button: (page, channel id, name).
    pub fn follow_target(&self) -> Option<(i32, String, String)> {
        let req = self.current.as_ref().filter(|r| !r.channel_id.is_empty())?;
        Some((req.page, req.channel_id.clone(), req.channel.clone()))
    }

    /// The pointer rests on a card (`Some(url)`) or left it. After a short pause the video preloads.
    pub fn hover(&mut self, url: Option<String>) {
        self.hovered = url;
        if self.hovered.is_none() || self.state != CLOSED {
            self.hover_timer.stop();
            return;
        }
        let me = self.me.clone();
        self.hover_timer.start(slint::TimerMode::SingleShot, HOVER_DELAY, move || {
            if let Some(v) = me.upgrade() {
                let mut v = v.borrow_mut();
                if let Some(url) = v.hovered.take() {
                    v.preload(url);
                }
            }
        });
    }

    /// Resolves these YouTube links in the background (first ones first) at the current quality, so a
    /// hover or click on one skips yt-dlp. Replaces the links asked for before.
    pub fn prefetch(&mut self, urls: Vec<String>) {
        if self.page != 1 {
            self.prefetch_later = urls;
            return;
        }
        self.prefetcher.get_or_insert_with(Prefetcher::new).want(urls, self.quality);
    }

    /// Loads `url` paused and hidden, so a click on it only has to unpause.
    fn preload(&mut self, url: String) {
        if self.state != CLOSED || !is_feed_page(self.page) {
            return;
        }
        if self.loaded.as_ref().is_some_and(|l| l.url == url && l.quality == self.quality && !l.failed) {
            return;
        }
        if self.mpv.is_none() && self.spawn().is_err() {
            return;
        }
        if let Some(mpv) = &self.mpv {
            set_skin_colors(mpv, &url);
            mpv.set_cache(cache_size());
            mpv.load(&url, self.quality, true);
            self.loaded = Some(Loaded { url, quality: self.quality, ready: false, failed: false });
        }
    }

    /// Keeps an idle mpv on the feed pages and frees it elsewhere, unless a video still plays (docked).
    /// An embedded mpv is freed too: after a YouTube video a stopped one still held ~185 MB, a freed one
    /// gave all but ~20 MB back, and starting another costs the UI ~2 ms [measured 13 Dec 2026].
    fn on_page(&mut self, page: i32) {
        self.page = page;
        if page == 1 && !self.prefetch_later.is_empty() {
            let urls = std::mem::take(&mut self.prefetch_later);
            self.prefetch(urls);
        }
        if is_feed_page(page) {
            if self.mpv.is_none() && self.ensure_surface() {
                let _ = self.spawn();
            }
        } else if self.state == CLOSED {
            self.hover(None);
            self.mpv = None;
            self.loaded = None;
        }
    }

    /// Nobody sees a minimized app, so mpv decodes only keyframes while the sound plays on (core
    /// `Mpv::set_video`: CPU 8-10% → 2.6%, GPU 6-8% → 0); minimizing alone saved nothing.
    fn on_minimized(&mut self, minimized: bool) {
        let Some(mpv) = &self.mpv else { return };
        if minimized {
            mpv.set_video(false);
            self.video_off = true;
        } else if !minimized && self.video_off {
            mpv.set_video(true);
            self.video_off = false;
        }
    }

    /// Whether mpv can be embedded. Without a native window (other systems) mpv opens its own window, so
    /// it is only started to play, never kept idle.
    fn ensure_surface(&mut self) -> bool {
        if self.surface.is_none() {
            if let Some(ui) = self.ui.upgrade() {
                self.surface = VideoSurface::new(&ui);
            }
        }
        self.surface.is_some()
    }

    /// Starts an idle mpv. The error is the message for the error panel.
    fn spawn(&mut self) -> Result<(), String> {
        self.ensure_surface();
        let configured = self.store.setting(MPV_PATH_KEY).ok().flatten();
        // The app's own libmpv when it ships one, else mpv.exe.
        let Some(path) = find_player(configured.as_deref()) else {
            return Err("mpv isn’t installed. Install it in Settings (Feeds), then press Retry.".into());
        };
        self.mpv = None;
        self.loaded = None;
        self.generation += 1;
        let cache_dir = Some(cache_dir()).filter(|d| std::fs::create_dir_all(d).is_ok());
        let wid = self.surface.as_ref().map(VideoSurface::id);
        // The small cache to start with; `cache_size` sets the real one before each video.
        let (cache_mb, back_mb) = (CacheSize::SMALL.forward_mb, CacheSize::SMALL.back_mb);
        let volume = self.volume;
        let opts = MpvOptions { mpv: path, wid, cache_mb, cache_dir, back_mb, config_dir: crate::mpv_skin::dir(), volume };
        let weak = self.ui.clone();
        let generation = self.generation;
        let on_event = move |e: MpvEvent| {
            let (kind, text) = match e {
                MpvEvent::Playing => (EV_PLAYING, String::new()),
                MpvEvent::Failed(text) => (EV_FAILED, text),
                MpvEvent::Fullscreen(true) => (EV_FULLSCREEN_ON, String::new()),
                MpvEvent::Fullscreen(false) => (EV_FULLSCREEN_OFF, String::new()),
                MpvEvent::Exited => (EV_EXITED, String::new()),
                MpvEvent::Paused(true) => (EV_PAUSED, String::new()),
                MpvEvent::Paused(false) => (EV_RESUMED, String::new()),
                MpvEvent::Volume(v) => (EV_VOLUME, v.round().to_string()),
                MpvEvent::Quality(q) => (EV_QUALITY, q.key().to_string()),
                MpvEvent::Slow => (EV_SLOW, String::new()),
            };
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.global::<Player>().invoke_event(generation, kind, text.into());
                }
            });
        };
        let mpv = Mpv::start(&opts, None, self.quality, on_event)
            .map_err(|e| format!("Couldn’t start mpv ({}): {e}", opts.mpv.display()))?;
        crate::job::tie_to_app(&mpv);
        self.mpv = Some(mpv);
        Ok(())
    }

    /// Plays the current video at the current quality: unpauses it when it is preloaded, loads it otherwise.
    /// A saved copy plays from disk as it is.
    fn start(&mut self) {
        let Some(url) = self.current.as_ref().map(PlayRequest::load_key) else { return };
        self.set_state(RESOLVING);
        if self.mpv.is_none() {
            if let Err(e) = self.spawn() {
                return self.fail(e);
            }
        }
        let Some(mpv) = &self.mpv else { return };
        if let Some((local, title, link)) = self.current.as_ref().and_then(|r| Some((r.local.as_ref()?, &r.title, &r.url))) {
            set_skin_colors(mpv, link);
            mpv.load_file(&local.file, local.audio.as_deref(), title);
            self.loaded = Some(Loaded { url, quality: self.quality, ready: false, failed: false });
            return;
        }
        match &self.loaded {
            Some(l) if l.url == url && l.quality == self.quality && !l.failed => {
                let ready = l.ready;
                // The preload's sizes are from when the pointer rested on the card; free space may differ now.
                mpv.set_cache(cache_size());
                mpv.resume();
                // Not ready yet: the first-frame event shows it.
                if ready {
                    self.set_state(PLAYING);
                }
            }
            _ => {
                set_skin_colors(mpv, &url);
                mpv.set_cache(cache_size());
                mpv.load(&url, self.quality, false);
                self.loaded = Some(Loaded { url, quality: self.quality, ready: false, failed: false });
            }
        }
    }

    fn on_event(&mut self, generation: i32, kind: i32, text: String) {
        if generation != self.generation {
            return;
        }
        match kind {
            EV_PLAYING => {
                // mpv's window exists once it has a frame; it starts disabled, without mouse input.
                if let Some(surface) = &self.surface {
                    surface.enable_input();
                }
                if let Some(l) = &mut self.loaded {
                    l.ready = true;
                }
                if self.state == RESOLVING {
                    self.set_state(PLAYING);
                }
            }
            // A failed preload stays quiet; clicking the card tries again.
            EV_FAILED if self.state == CLOSED => {
                if let Some(l) = &mut self.loaded {
                    l.failed = true;
                    // Links resolved ahead may have gone stale; the retry asks yt-dlp again.
                    youtube_play::forget(&l.url);
                }
            }
            EV_FAILED => {
                if let Some(l) = &self.loaded {
                    youtube_play::forget(&l.url);
                }
                self.fail(text)
            }
            // Saved once it settles, so the next mpv (another video after this one was freed, or the next app
            // start) begins at the same level; a spin of the wheel is one write, not one per step. mpv itself
            // keeps it from one video to the next.
            EV_VOLUME => {
                if let Ok(v) = text.parse::<u32>() {
                    let v = v.min(100);
                    if v != self.volume {
                        self.volume = v;
                        let store = self.store.clone();
                        self.volume_timer.start(slint::TimerMode::SingleShot, VOLUME_SAVE_DELAY, move || {
                            let _ = store.set_setting(VOLUME_KEY, &v.to_string());
                        });
                    }
                }
            }
            // The right-click menu's Quality items: the same as the app's quality menu, so it also becomes the
            // default for later videos.
            EV_QUALITY if self.state == PLAYING || self.state == RESOLVING => {
                if let Some(q) = Quality::from_key(&text).filter(|&q| q != self.quality) {
                    self.set_quality(q, true);
                }
            }
            // YouTube serves some stream links at a crawl and others at full speed; a fresh link from yt-dlp,
            // reloaded at the same position, usually plays at full speed (core `SlowCheck`). Twitch and other
            // links, and saved copies (Downloads), are left alone.
            EV_SLOW if self.state == PLAYING && self.refetches < MAX_REFETCHES => {
                if let (Some(mpv), Some(req)) = (&self.mpv, &self.current) {
                    if youtube_play::is_video(&req.url) && req.local.is_none() {
                        self.refetches += 1;
                        eprintln!("YouTube stream downloads slowly, fetching a fresh link ({}/{MAX_REFETCHES})", self.refetches);
                        mpv.refetch(&req.url, self.quality);
                    }
                }
            }
            EV_FULLSCREEN_ON => self.set_fullscreen(true),
            EV_FULLSCREEN_OFF => self.set_fullscreen(false),
            // Preloads sit paused in the background: only the open video counts.
            EV_PAUSED | EV_RESUMED if self.state == PLAYING || self.state == RESOLVING => {
                self.paused = kind == EV_PAUSED;
                self.publish_session();
            }
            EV_EXITED => {
                self.mpv = None;
                self.loaded = None;
                // Quit from mpv itself (`q`) or a crash: close the player like Back.
                if self.state == RESOLVING || self.state == PLAYING {
                    self.close();
                }
            }
            _ => {}
        }
    }

    fn fail(&mut self, reason: String) {
        // mpv stays idle after a failed file and is reused for the retry.
        self.loaded = None;
        self.set_fullscreen(false);
        if let Some(ui) = self.ui.upgrade() {
            let g = ui.global::<Player>();
            g.set_error(reason.trim().into());
            let local = self.current.as_ref().is_some_and(|r| r.local.is_some());
            let lower = self.quality.lower().filter(|_| !local).map(|q| format!("Try {}", q.label())).unwrap_or_default();
            g.set_lower(lower.into());
        }
        self.set_state(ERROR);
    }

    /// `save` makes it the default for later videos (the menu); a retry at a lower quality does not.
    fn set_quality(&mut self, q: Quality, save: bool) {
        if save {
            let _ = self.store.set_setting(QUALITY_KEY, q.key());
        }
        self.quality = q;
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<Player>().set_quality(index(q));
        }
        // A saved copy has the one quality it was saved at (the menu is hidden for it).
        if self.current.as_ref().is_some_and(|r| r.local.is_some()) {
            return;
        }
        match (&self.mpv, &self.current, &mut self.loaded) {
            // mpv keeps the position, so no restart.
            (Some(mpv), Some(req), Some(l)) if self.state == PLAYING => {
                mpv.set_quality(&req.url, q);
                l.quality = q;
                self.set_state(RESOLVING);
            }
            _ => self.start(),
        }
    }

    /// Back, or the mini player's close. mpv stays idle on the feed pages and is freed elsewhere.
    pub fn close(&mut self) {
        self.set_fullscreen(false);
        self.current = None;
        self.loaded = None;
        match &self.mpv {
            Some(mpv) if is_feed_page(self.page) => mpv.stop(),
            _ => self.mpv = None,
        }
        self.set_state(CLOSED);
        // The next slot reports its own place.
        self.rect.set(None);
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<YtFeed>().set_playing(-1);
            crate::twitch_view::clear_playing(&ui);
        }
    }

    /// mpv's own window moves to a borderless window over the monitor and back; the app window stays as it
    /// is (see src/video_surface.rs for why it does not go fullscreen itself).
    fn set_fullscreen(&mut self, on: bool) {
        let Some(surface) = &self.surface else { return };
        surface.set_fullscreen(on);
        if !on {
            self.place_surface();
        }
    }

    /// The Windows media session: the open video, or nothing.
    fn publish_session(&self) {
        let now = self.current.as_ref().filter(|_| self.state == RESOLVING || self.state == PLAYING).map(|r| NowPlaying {
            title: r.title.clone(),
            artist: r.channel.clone(),
            thumb: media_session::youtube_thumb(&r.url),
            playing: !self.paused,
            can_skip: false,
        });
        media_session::update(Source::Video, now);
    }

    fn set_state(&mut self, state: i32) {
        let started = state == PLAYING && self.state != PLAYING;
        if state == RESOLVING || state == CLOSED {
            // A new video (or a reload) starts unpaused.
            self.paused = false;
        }
        self.state = state;
        self.publish_session();
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<Player>();
        g.set_state(state);
        if state == CLOSED {
            g.set_mini(false);
        }
        self.place_surface();
        // The video takes the keyboard when it starts in the big player, not in the mini player, where
        // the user is busy with another page.
        if let Some(surface) = self.surface.as_ref().filter(|_| started && !g.get_mini()) {
            surface.focus_video();
        }
    }

    /// Shows mpv's window over the current slot while a video plays, and hides it otherwise.
    fn place_surface(&self) {
        let (Some(surface), Some(ui)) = (&self.surface, self.ui.upgrade()) else { return };
        let rect = self.rect.get().filter(|_| self.state == PLAYING);
        surface.place(rect, ui.window().scale_factor());
    }
}
