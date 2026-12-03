//! The Music page (ui/music.slint): YouTube Music songs and internet radio, played by the core's
//! audio-only mpv (`audio::Audio`), which starts on the first play and lives until the app ends.
//!
//! Queue rules: a song from search results or recently played plays and then its radio mix (YouTube
//! Music's endless "similar songs" list, fetched in the background); a liked song plays and then the
//! rest of the liked list; a station plays until stopped. Next takes the queue's first song (fetching a
//! mix when the queue is empty); Previous restarts the song after 3 s, else goes back one. The next two
//! songs are resolved ahead (`Prefetcher`), so skipping is quick.
//!
//! Network calls (search, mixes, stations) run on short-lived threads; each kind carries a generation
//! number, so an answer that arrives after a newer request is dropped. Nothing polls.

use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;

use minimal_feed_core::audio::{Audio, AudioEvent};
use minimal_feed_core::http::HttpFetcher;
use minimal_feed_core::player::{find_mpv, Quality};
use minimal_feed_core::youtube_play::Prefetcher;
use minimal_feed_core::Store;
use minimal_feed_music::{self as music, Played, Station, Track};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::media_session::{self, Button, NowPlaying, Source};
use crate::player_view::MPV_PATH_KEY;
use crate::{MainWindow, Music, MusicItem};

const VOLUME_KEY: &str = "music.volume";
const SEARCH_LIMIT: u32 = 30;
/// Failed songs skipped in a row before playback stops (offline, say).
const MAX_SKIPS: u32 = 3;

thread_local! {
    /// The view, for answers coming back from other threads (Rc is not Send).
    static VIEW: RefCell<Weak<RefCell<View>>> = const { RefCell::new(Weak::new()) };
}

/// Runs `f` on the view, on the UI thread, from any thread.
fn later(f: impl FnOnce(&mut View) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(v) = VIEW.with(|w| w.borrow().upgrade()) {
            f(&mut v.borrow_mut());
        }
    });
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Idle = 0,
    Loading = 1,
    Playing = 2,
    Paused = 3,
    Failed = 4,
}

pub struct View {
    ui: slint::Weak<MainWindow>,
    store: Rc<Store>,
    http: Arc<HttpFetcher>,
    audio: Option<Audio>,
    prefetch: Prefetcher,
    tab: i32,
    mood: i32,
    results: Vec<Played>,
    has_results: bool,
    results_title: String,
    searching: bool,
    error: String,
    search_gen: u64,
    liked: Vec<Track>,
    liked_ids: HashSet<String>,
    stations: Vec<Station>,
    saved_ids: HashSet<String>,
    recent: Vec<Played>,
    queue: VecDeque<Track>,
    history: Vec<Played>,
    now: Option<Played>,
    state: State,
    pos: u32,
    len: u32,
    on_air: String,
    volume: u32,
    muted: bool,
    mixing: bool,
    mix_gen: u64,
    skips: u32,
}

fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn clock(secs: u32) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// "Artist · Album", leaving out an album that is only the song's title again.
fn track_sub(t: &Track) -> String {
    if t.album.is_empty() || t.album == t.title || t.album == t.artist {
        t.artist.clone()
    } else if t.artist.is_empty() {
        t.album.clone()
    } else {
        format!("{} · {}", t.artist, t.album)
    }
}

/// "jazz, smooth · US · 128 kbps": the first three tags, the country and the bitrate when known.
fn station_sub(s: &Station) -> String {
    let tags: Vec<&str> = s.tags.split(',').map(str::trim).filter(|t| !t.is_empty()).take(3).collect();
    let mut parts = Vec::new();
    if !tags.is_empty() {
        parts.push(tags.join(", "));
    }
    if !s.country.is_empty() {
        parts.push(s.country.clone());
    }
    if s.bitrate > 0 {
        parts.push(format!("{} kbps", s.bitrate));
    }
    parts.join(" · ")
}

/// Station favicons only over https (the thumbnail loader reads anything else as a video id).
fn favicon(s: &Station) -> String {
    if s.favicon.starts_with("https://") {
        s.favicon.clone()
    } else {
        String::new()
    }
}

fn key(p: &Played) -> &str {
    match p {
        Played::Track(t) => &t.id,
        Played::Station(s) => &s.uuid,
    }
}

impl View {
    fn track_item(&self, t: &Track) -> MusicItem {
        MusicItem {
            key: t.id.as_str().into(),
            title: t.title.as_str().into(),
            sub: track_sub(t).into(),
            art: music::art_url(&t.art, 120).into(),
            length: if t.secs > 0 { clock(t.secs).into() } else { SharedString::new() },
            station: false,
            liked: self.liked_ids.contains(&t.id),
        }
    }

    fn station_item(&self, s: &Station) -> MusicItem {
        MusicItem {
            key: s.uuid.as_str().into(),
            title: s.name.as_str().into(),
            sub: station_sub(s).into(),
            art: favicon(s).into(),
            length: SharedString::new(),
            station: true,
            liked: self.saved_ids.contains(&s.uuid),
        }
    }

    fn item(&self, p: &Played) -> MusicItem {
        match p {
            Played::Track(t) => self.track_item(t),
            Played::Station(s) => self.station_item(s),
        }
    }

    fn model(items: Vec<MusicItem>) -> ModelRc<MusicItem> {
        ModelRc::new(VecModel::from(items))
    }

    fn reload_saved(&mut self) {
        self.liked = music::liked(&self.store).unwrap_or_default();
        self.liked_ids = self.liked.iter().map(|t| t.id.clone()).collect();
        self.stations = music::saved_stations(&self.store).unwrap_or_default();
        self.saved_ids = self.stations.iter().map(|s| s.uuid.clone()).collect();
        self.recent = music::recent(&self.store, 20).unwrap_or_default();
    }

    /// Everything the lists show.
    fn publish_lists(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<Music>();
        g.set_tab(self.tab);
        g.set_mood(self.mood);
        g.set_searching(self.searching);
        g.set_has_results(self.has_results);
        g.set_results_title(self.results_title.as_str().into());
        g.set_error(self.error.as_str().into());
        g.set_results(Self::model(self.results.iter().map(|p| self.item(p)).collect()));
        g.set_liked(Self::model(self.liked.iter().map(|t| self.track_item(t)).collect()));
        g.set_recent(Self::model(self.recent.iter().map(|p| self.item(p)).collect()));
        g.set_stations(Self::model(self.stations.iter().map(|s| self.station_item(s)).collect()));
        self.publish_queue();
        self.publish_now();
    }

    fn publish_queue(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<Music>();
        g.set_queue(Self::model(self.queue.iter().map(|t| self.track_item(t)).collect()));
        g.set_mixing(self.mixing);
        g.set_can_next(!self.queue.is_empty() || matches!(self.now, Some(Played::Track(_))));
        g.set_can_prev(!self.history.is_empty() || (matches!(self.now, Some(Played::Track(_))) && self.pos > 0));
    }

    fn publish_now(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<Music>();
        g.set_state(self.state as i32);
        match &self.now {
            Some(p) => {
                g.set_now(self.item(p));
                g.set_now_art(match p {
                    Played::Track(t) => music::art_url(&t.art, 544).into(),
                    Played::Station(s) => favicon(s).into(),
                });
            }
            None => {
                g.set_now(MusicItem::default());
                g.set_now_art(SharedString::new());
            }
        }
        g.set_on_air(self.on_air.as_str().into());
        g.set_volume(self.volume as f32 / 100.0);
        g.set_muted(self.muted);
        self.publish_time();
        self.publish_session();
    }

    /// The Windows media session (Phone Link, KDE Connect, the media flyout).
    fn publish_session(&self) {
        let live = matches!(self.state, State::Loading | State::Playing | State::Paused);
        let now = self.now.as_ref().filter(|_| live).map(|p| {
            let (title, artist, thumb, can_skip) = match p {
                Played::Track(t) => (t.title.clone(), t.artist.clone(), music::art_url(&t.art, 544), true),
                // A station's current song when it sends one, the station under it.
                Played::Station(s) if !self.on_air.is_empty() => (self.on_air.clone(), s.name.clone(), favicon(s), false),
                Played::Station(s) => (s.name.clone(), "Radio".into(), favicon(s), false),
            };
            NowPlaying { title, artist, thumb, playing: !matches!(self.state, State::Paused), can_skip }
        });
        media_session::update(Source::Music, now);
    }

    fn publish_time(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<Music>();
        g.set_pos(self.pos as i32);
        g.set_len(self.len as i32);
        g.set_pos_text(clock(self.pos).into());
        g.set_len_text(clock(self.len).into());
        g.set_can_prev(!self.history.is_empty() || (matches!(self.now, Some(Played::Track(_))) && self.pos > 0));
    }

    /// Updates the `liked` flag of rows already shown, in place, so lists keep their scroll and hover.
    fn refresh_flags(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<Music>();
        for m in [g.get_results(), g.get_recent(), g.get_queue()] {
            for i in 0..m.row_count() {
                if let Some(mut row) = m.row_data(i) {
                    let liked = if row.station { self.saved_ids.contains(row.key.as_str()) } else { self.liked_ids.contains(row.key.as_str()) };
                    if row.liked != liked {
                        row.liked = liked;
                        m.set_row_data(i, row);
                    }
                }
            }
        }
        g.set_liked(Self::model(self.liked.iter().map(|t| self.track_item(t)).collect()));
        g.set_stations(Self::model(self.stations.iter().map(|s| self.station_item(s)).collect()));
        if let Some(p) = &self.now {
            g.set_now(self.item(p));
        }
    }

    // ---- Playback ----

    /// The audio mpv, started on first use. None when mpv is missing (the error says where to get it).
    fn audio(&mut self) -> Option<&Audio> {
        if self.audio.is_none() {
            let configured = self.store.setting(MPV_PATH_KEY).ok().flatten();
            let Some(mpv) = find_mpv(configured.as_deref()) else {
                self.fail("mpv is not installed. Settings, Feeds has an Install button.");
                return None;
            };
            let volume = if self.muted { 0 } else { self.volume };
            match Audio::start(&mpv, volume, |e| later(move |v| v.on_event(e))) {
                Ok(a) => {
                    crate::job::tie_audio_to_app(&a);
                    self.audio = Some(a);
                }
                Err(e) => {
                    self.fail(&format!("Couldn’t start mpv. Check that it’s installed. ({e})"));
                    return None;
                }
            }
        }
        self.audio.as_ref()
    }

    fn fail(&mut self, text: &str) {
        self.state = State::Failed;
        self.error = text.into();
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<Music>().set_error(text.into());
        }
        self.publish_now();
    }

    /// Plays one song or station now. `remember` puts what played before into the history (not when
    /// going back).
    fn start(&mut self, p: Played, remember: bool) {
        if remember {
            if let Some(prev) = self.now.take().filter(|n| matches!(n, Played::Track(_))) {
                self.history.push(prev);
                if self.history.len() > 50 {
                    self.history.remove(0);
                }
            }
        }
        let (url, title) = match &p {
            Played::Track(t) => (music::watch_url(&t.id), format!("{} - {}", t.artist, t.title)),
            Played::Station(s) => (s.url.clone(), s.name.clone()),
        };
        if let Played::Station(s) = &p {
            // radio-browser counts plays this way, as its API asks of clients.
            let (http, url) = (self.http.clone(), music::click_url(&s.uuid));
            std::thread::spawn(move || {
                let _ = http.get_text(&url, &[]);
            });
        }
        let _ = music::record_played(&self.store, &p, now_secs());
        self.recent = music::recent(&self.store, 20).unwrap_or_default();
        self.now = Some(p);
        self.state = State::Loading;
        self.error.clear();
        (self.pos, self.len) = (0, 0);
        self.on_air.clear();
        if let Some(a) = self.audio() {
            a.play(&url, &title);
        }
        self.prefetch_queue();
        if let Some(ui) = self.ui.upgrade() {
            let g = ui.global::<Music>();
            g.set_error(SharedString::new());
            g.set_recent(Self::model(self.recent.iter().map(|p| self.item(p)).collect()));
        }
        self.publish_queue();
        self.publish_now();
    }

    fn prefetch_queue(&self) {
        let urls: Vec<String> = self.queue.iter().take(2).map(|t| music::watch_url(&t.id)).collect();
        if !urls.is_empty() {
            self.prefetch.want(urls, Quality::Audio);
        }
    }

    fn play_from(&mut self, list: i32, i: usize) {
        self.skips = 0;
        match list {
            0 => {
                let Some(p) = self.results.get(i).cloned() else { return };
                let song = matches!(p, Played::Track(_));
                self.queue.clear();
                self.start(p, true);
                if song {
                    self.mix(false);
                }
            }
            1 => {
                let Some(t) = self.liked.get(i).cloned() else { return };
                self.queue = self.liked[i + 1..].iter().cloned().collect();
                self.mix_gen += 1;
                self.mixing = false;
                self.start(Played::Track(t), true);
            }
            2 => {
                let Some(p) = self.recent.get(i).cloned() else { return };
                let song = matches!(p, Played::Track(_));
                self.queue.clear();
                self.start(p, true);
                if song {
                    self.mix(false);
                }
            }
            3 => {
                let Some(s) = self.stations.get(i).cloned() else { return };
                self.queue.clear();
                self.start(Played::Station(s), true);
            }
            4 => {
                if i >= self.queue.len() {
                    return;
                }
                let t = self.queue.drain(..=i).next_back();
                if let Some(t) = t {
                    self.start(Played::Track(t), true);
                }
            }
            _ => {}
        }
    }

    fn next(&mut self) {
        if let Some(t) = self.queue.pop_front() {
            self.start(Played::Track(t), true);
        } else if matches!(self.now, Some(Played::Track(_))) {
            // Nothing queued: keep going with the song's mix.
            self.mix(true);
        }
    }

    fn prev(&mut self) {
        let song = matches!(self.now, Some(Played::Track(_)));
        if song && (self.pos >= 3 || self.history.is_empty()) {
            if let Some(a) = &self.audio {
                a.seek(0.0);
                if self.state == State::Paused {
                    a.set_paused(false);
                }
            }
            self.pos = 0;
            self.publish_time();
            return;
        }
        let Some(p) = self.history.pop() else { return };
        if let Some(Played::Track(t)) = self.now.take() {
            self.queue.push_front(t);
        }
        self.start(p, false);
    }

    fn toggle(&mut self) {
        match self.state {
            State::Playing | State::Loading => {
                if let Some(a) = &self.audio {
                    a.set_paused(true);
                }
                self.state = State::Paused;
            }
            State::Paused if self.audio.is_some() => {
                if self.len > 0 && self.pos + 1 >= self.len && self.queue.is_empty() {
                    // Ended with nothing after it: play it again.
                    if let Some(p) = self.now.clone() {
                        self.start(p, false);
                        return;
                    }
                }
                if let Some(a) = &self.audio {
                    a.set_paused(false);
                }
                self.state = State::Playing;
            }
            // Failed, or mpv went away: try the same one again.
            State::Paused | State::Failed => {
                if let Some(p) = self.now.clone() {
                    self.start(p, false);
                    return;
                }
            }
            State::Idle => {}
        }
        self.publish_now();
    }

    fn on_event(&mut self, e: AudioEvent) {
        match e {
            AudioEvent::Playing => {
                if self.state == State::Loading {
                    self.state = State::Playing;
                    self.skips = 0;
                    self.publish_now();
                }
            }
            AudioEvent::Position(p) => {
                if self.state == State::Loading {
                    self.state = State::Playing;
                    self.skips = 0;
                    self.publish_now();
                }
                self.pos = p;
                self.publish_time();
            }
            AudioEvent::Duration(d) => {
                // Live streams report a growing buffer as their length: stations have none.
                if matches!(self.now, Some(Played::Track(_))) {
                    self.len = d.map_or(0, |d| d.round() as u32);
                    self.publish_time();
                }
            }
            AudioEvent::Paused(p) => {
                if p && matches!(self.state, State::Playing | State::Loading) {
                    self.state = State::Paused;
                    self.publish_now();
                } else if !p && self.state == State::Paused {
                    self.state = State::Playing;
                    self.publish_now();
                }
            }
            AudioEvent::StreamTitle(t) => {
                self.on_air = t;
                if let Some(ui) = self.ui.upgrade() {
                    ui.global::<Music>().set_on_air(self.on_air.as_str().into());
                }
            }
            AudioEvent::Buffering(_) => {}
            AudioEvent::Ended => {
                if self.queue.is_empty() && !matches!(self.now, Some(Played::Track(_))) {
                    self.state = State::Paused;
                    self.publish_now();
                } else {
                    self.next();
                }
            }
            AudioEvent::Failed(why) => {
                eprintln!("Music: playback failed: {why}");
                self.skips += 1;
                let station = matches!(self.now, Some(Played::Station(_)));
                self.fail(if station { "This station isn’t responding. Try another." } else { "Couldn’t play this song. Try another." });
                if !station && self.skips < MAX_SKIPS && !self.queue.is_empty() {
                    slint::Timer::single_shot(Duration::from_millis(1500), || {
                        if let Some(v) = VIEW.with(|w| w.borrow().upgrade()) {
                            let mut v = v.borrow_mut();
                            if v.state == State::Failed {
                                v.next();
                            }
                        }
                    });
                }
            }
            AudioEvent::Exited => {
                self.audio = None;
                if matches!(self.state, State::Playing | State::Loading) {
                    self.fail("Playback stopped. Press play to retry.");
                }
            }
        }
    }

    // ---- Network ----

    /// Fills the queue with the current song's radio mix; `then_play` plays its first song once it arrives.
    fn mix(&mut self, then_play: bool) {
        let Some(Played::Track(t)) = &self.now else { return };
        self.mix_gen += 1;
        self.mixing = true;
        self.publish_queue();
        let (gen, id, http) = (self.mix_gen, t.id.clone(), self.http.clone());
        std::thread::spawn(move || {
            let req = music::radio_request(&id);
            let tracks = http.post_text(&req.url, &req.headers, &req.body).map(|(_, body)| music::parse_radio(&body));
            later(move |v| {
                if v.mix_gen != gen {
                    return;
                }
                v.mixing = false;
                match tracks {
                    Ok(tracks) => {
                        let played: HashSet<&str> = v.history.iter().map(key).chain(std::iter::once(id.as_str())).collect();
                        v.queue = tracks.into_iter().filter(|t| !played.contains(t.id.as_str())).collect();
                        v.prefetch_queue();
                        if then_play {
                            v.next();
                        }
                    }
                    Err(e) => {
                        eprintln!("Music: song mix failed: {e}");
                        v.error = "Couldn’t load the song mix. Check the connection.".into();
                        if let Some(ui) = v.ui.upgrade() {
                            ui.global::<Music>().set_error(v.error.as_str().into());
                        }
                    }
                }
                v.publish_queue();
            });
        });
    }

    fn search(&mut self, query: &str) {
        let q = query.trim().to_string();
        if q.is_empty() {
            return self.clear_results();
        }
        self.mood = -1;
        let title = if self.tab == 0 { format!("Songs for “{q}”") } else { format!("Stations for “{q}”") };
        if self.tab == 0 {
            let req = music::search_request(&q);
            self.fetch(title, move |http| http.post_text(&req.url, &req.headers, &req.body).map(|(_, b)| music::parse_search(&b).into_iter().map(Played::Track).collect()));
        } else {
            let url = music::stations_by_name_url(&q, SEARCH_LIMIT);
            self.fetch(title, move |http| http.get_text(&url, &[]).map(|(_, b)| music::parse_stations(&b).into_iter().map(Played::Station).collect()));
        }
    }

    fn pick_mood(&mut self, i: i32) {
        if i == self.mood {
            return self.clear_results();
        }
        let Some(&(label, field, value)) = music::MOODS.get(i as usize) else { return };
        self.mood = i;
        let url = music::stations_by_url(field, value, SEARCH_LIMIT);
        self.fetch(format!("{label} stations"), move |http| http.get_text(&url, &[]).map(|(_, b)| music::parse_stations(&b).into_iter().map(Played::Station).collect()));
    }

    /// Popular stations, the first time the Radio tab opens with nothing saved.
    fn top_stations(&mut self) {
        let url = music::top_stations_url(SEARCH_LIMIT);
        self.fetch("Popular stations".into(), move |http| http.get_text(&url, &[]).map(|(_, b)| music::parse_stations(&b).into_iter().map(Played::Station).collect()));
    }

    /// Runs one search-like request on a thread; its answer becomes the results unless a newer one came.
    fn fetch(&mut self, title: String, run: impl FnOnce(&HttpFetcher) -> Result<Vec<Played>, String> + Send + 'static) {
        self.search_gen += 1;
        self.searching = true;
        self.error.clear();
        self.publish_lists();
        let (gen, http) = (self.search_gen, self.http.clone());
        std::thread::spawn(move || {
            let found = run(&http);
            later(move |v| {
                if v.search_gen != gen {
                    return;
                }
                v.searching = false;
                match found {
                    Ok(found) => {
                        // radio-browser lists some stations twice (same name, another stream).
                        let mut seen = HashSet::new();
                        v.results = found.into_iter().filter(|p| match p {
                            Played::Station(s) => seen.insert(s.name.trim().to_lowercase()),
                            Played::Track(t) => seen.insert(t.id.clone()),
                        }).collect();
                        v.has_results = true;
                        v.results_title = title;
                        // The top songs are the likeliest clicks.
                        let urls: Vec<String> = v.results.iter().take(3).filter_map(|p| match p {
                            Played::Track(t) => Some(music::watch_url(&t.id)),
                            Played::Station(_) => None,
                        }).collect();
                        if !urls.is_empty() {
                            v.prefetch.want(urls, Quality::Audio);
                        }
                    }
                    Err(e) => {
                        eprintln!("Music: search failed: {e}");
                        v.error = "Couldn’t reach the music service. Check the connection.".into();
                    }
                }
                v.publish_lists();
            });
        });
    }

    fn clear_results(&mut self) {
        self.search_gen += 1;
        self.searching = false;
        self.has_results = false;
        self.results.clear();
        self.mood = -1;
        self.error.clear();
        self.publish_lists();
    }

    fn set_tab(&mut self, tab: i32) {
        if tab == self.tab {
            return;
        }
        self.tab = tab;
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<Music>().set_query(SharedString::new());
        }
        self.clear_results();
        if tab == 1 && self.stations.is_empty() {
            self.top_stations();
        }
    }

    // ---- Likes ----

    fn toggle_like(&mut self, p: &Played) {
        let now = now_secs();
        let _ = match p {
            Played::Track(t) if self.liked_ids.contains(&t.id) => music::unlike(&self.store, &t.id),
            Played::Track(t) => music::like(&self.store, t, now),
            Played::Station(s) if self.saved_ids.contains(&s.uuid) => music::unsave_station(&self.store, &s.uuid),
            Played::Station(s) => music::save_station(&self.store, s, now),
        };
        self.reload_saved();
        self.refresh_flags();
    }

    fn like_at(&mut self, list: i32, i: usize) {
        let p = match list {
            0 => self.results.get(i).cloned(),
            1 => self.liked.get(i).cloned().map(Played::Track),
            2 => self.recent.get(i).cloned(),
            3 => self.stations.get(i).cloned().map(Played::Station),
            4 => self.queue.get(i).cloned().map(Played::Track),
            _ => None,
        };
        if let Some(p) = p {
            self.toggle_like(&p);
        }
    }

    // ---- Volume ----

    fn set_volume(&mut self, f: f32) {
        let v = (f.clamp(0.0, 1.0) * 100.0).round() as u32;
        if v == self.volume && !self.muted {
            return;
        }
        self.volume = v;
        self.muted = false;
        if let Some(a) = &self.audio {
            a.set_volume(v);
        }
        let _ = self.store.set_setting(VOLUME_KEY, &v.to_string());
        if let Some(ui) = self.ui.upgrade() {
            let g = ui.global::<Music>();
            g.set_volume(f.clamp(0.0, 1.0));
            g.set_muted(false);
        }
    }

    fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        if let Some(a) = &self.audio {
            a.set_volume(if self.muted { 0 } else { self.volume });
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<Music>().set_muted(self.muted);
        }
    }

    fn stop(&mut self) {
        if let Some(a) = &self.audio {
            a.stop();
        }
        self.now = None;
        self.queue.clear();
        self.history.clear();
        self.state = State::Idle;
        self.mix_gen += 1;
        self.mixing = false;
        self.publish_queue();
        self.publish_now();
    }
}

pub fn install(ui: &MainWindow, store: Rc<Store>, today: &Rc<crate::day::Today>) -> Rc<RefCell<View>> {
    let volume = store.setting(VOLUME_KEY).ok().flatten().and_then(|v| v.parse().ok()).unwrap_or(60u32).min(100);
    let view = Rc::new(RefCell::new(View {
        ui: ui.as_weak(),
        store,
        http: Arc::new(HttpFetcher::with_timeout(Duration::from_secs(12))),
        audio: None,
        prefetch: Prefetcher::new(),
        tab: 0,
        mood: -1,
        results: Vec::new(),
        has_results: false,
        results_title: String::new(),
        searching: false,
        error: String::new(),
        search_gen: 0,
        liked: Vec::new(),
        liked_ids: HashSet::new(),
        stations: Vec::new(),
        saved_ids: HashSet::new(),
        recent: Vec::new(),
        queue: VecDeque::new(),
        history: Vec::new(),
        now: None,
        state: State::Idle,
        pos: 0,
        len: 0,
        on_air: String::new(),
        volume,
        muted: false,
        mixing: false,
        mix_gen: 0,
        skips: 0,
    }));
    VIEW.with(|w| *w.borrow_mut() = Rc::downgrade(&view));
    {
        let mut v = view.borrow_mut();
        v.reload_saved();
        v.publish_lists();
    }
    // Settings, Data may have deleted the liked songs and stations: reload them.
    let w = Rc::downgrade(&view);
    today.on_change(move |_| {
        if let Some(v) = w.upgrade() {
            let mut v = v.borrow_mut();
            v.reload_saved();
            v.publish_lists();
        }
    });
    let g = ui.global::<Music>();
    g.set_moods(ModelRc::new(VecModel::from(music::MOODS.iter().map(|(l, _, _)| SharedString::from(*l)).collect::<Vec<_>>())));

    let with = |f: fn(&mut View)| {
        let v = Rc::downgrade(&view);
        move || {
            if let Some(v) = v.upgrade() {
                f(&mut v.borrow_mut());
            }
        }
    };
    g.on_toggle(with(View::toggle));
    g.on_next(with(|v| {
        v.skips = 0;
        v.next();
    }));
    g.on_prev(with(View::prev));
    g.on_toggle_mute(with(View::toggle_mute));
    g.on_cleared(with(View::clear_results));
    g.on_stop(with(View::stop));
    // The Windows media session's buttons (a phone through Phone Link or KDE Connect, media keys).
    let v = Rc::downgrade(&view);
    media_session::on_button(Source::Music, move |b| {
        let Some(v) = v.upgrade() else { return };
        let mut v = v.borrow_mut();
        let playing = matches!(v.state, State::Playing | State::Loading);
        match b {
            Button::Play if !playing => v.toggle(),
            Button::Pause if playing => v.toggle(),
            Button::Next => {
                v.skips = 0;
                v.next();
            }
            Button::Previous => v.prev(),
            Button::Stop => v.stop(),
            _ => {}
        }
    });
    g.on_start_mix(with(|v| v.mix(false)));
    g.on_like_now(with(|v| {
        if let Some(p) = v.now.clone() {
            v.toggle_like(&p);
        }
    }));
    g.on_video_started(with(|v| {
        if matches!(v.state, State::Playing | State::Loading) {
            v.toggle();
        }
    }));
    let w = Rc::downgrade(&view);
    g.on_search(move |q| {
        if let Some(v) = w.upgrade() {
            v.borrow_mut().search(&q);
        }
    });
    let w = Rc::downgrade(&view);
    g.on_set_tab(move |t| {
        if let Some(v) = w.upgrade() {
            v.borrow_mut().set_tab(t);
        }
    });
    let w = Rc::downgrade(&view);
    g.on_pick_mood(move |i| {
        if let Some(v) = w.upgrade() {
            v.borrow_mut().pick_mood(i);
        }
    });
    let w = Rc::downgrade(&view);
    g.on_play(move |list, i| {
        if let Some(v) = w.upgrade() {
            v.borrow_mut().play_from(list, i.max(0) as usize);
        }
    });
    let w = Rc::downgrade(&view);
    g.on_like(move |list, i| {
        if let Some(v) = w.upgrade() {
            v.borrow_mut().like_at(list, i.max(0) as usize);
        }
    });
    let w = Rc::downgrade(&view);
    g.on_seek(move |f| {
        if let Some(v) = w.upgrade() {
            let mut v = v.borrow_mut();
            if v.len > 0 {
                let secs = (f.clamp(0.0, 1.0) * v.len as f32) as u32;
                if let Some(a) = &v.audio {
                    a.seek(secs as f64);
                }
                v.pos = secs;
                v.publish_time();
            }
        }
    });
    let w = Rc::downgrade(&view);
    g.on_set_volume(move |f| {
        if let Some(v) = w.upgrade() {
            v.borrow_mut().set_volume(f);
        }
    });
    view
}

/// Test flags: `--music-tab radio`, `--music-search "<words>"`, `--music-mood N`, `--music-play <video id>`.
pub fn apply_flags(view: &Rc<RefCell<View>>) {
    let args: Vec<String> = std::env::args().collect();
    let after = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
    let mut v = view.borrow_mut();
    if after("--music-tab").as_deref() == Some("radio") {
        v.set_tab(1);
    }
    if let Some(q) = after("--music-search") {
        if let Some(ui) = v.ui.upgrade() {
            ui.global::<Music>().set_query(q.as_str().into());
        }
        v.search(&q);
    }
    if let Some(i) = after("--music-mood").and_then(|s| s.parse().ok()) {
        v.pick_mood(i);
    }
    if let Some(id) = after("--music-play") {
        let t = v.liked.iter().find(|t| t.id == id).cloned().unwrap_or(Track { id, title: "Test song".into(), ..Track::default() });
        v.start(Played::Track(t), true);
        v.mix(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_and_subtitles() {
        assert_eq!(clock(0), "0:00");
        assert_eq!(clock(338), "5:38");
        assert_eq!(clock(3723), "1:02:03");
        let t = Track { title: "Get Lucky".into(), artist: "Daft Punk".into(), album: "Get Lucky".into(), ..Track::default() };
        assert_eq!(track_sub(&t), "Daft Punk");
        let t = Track { album: "Random Access Memories".into(), ..t };
        assert_eq!(track_sub(&t), "Daft Punk · Random Access Memories");
        let s = Station { tags: "jazz, smooth,lounge,bar".into(), country: "US".into(), bitrate: 128, ..Station::default() };
        assert_eq!(station_sub(&s), "jazz, smooth, lounge · US · 128 kbps");
        assert_eq!(favicon(&Station { favicon: "http://x/icon.png".into(), ..Station::default() }), "");
    }
}
