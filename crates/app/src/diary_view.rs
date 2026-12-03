//! The Diary page (ui/diary.slint) over the diary module: a shelf each for games, books, movies and TV
//! shows, the ones switched on in Settings (`diary::shelves`).
//!
//! The current one of each kind stands face out; finished and paused ones stand spine out, most recent
//! first. One item is open at a time across all shelves (kept here by id, so it stays open while it is
//! rated or edited); its window lists its chapters and the selected chapter's journal notes. Covers are
//! https URLs (loaded through `Thumbs`, like feed thumbnails) or local files, which "Browse…" copies into
//! the app's `covers` folder so they survive the original moving. In the add / edit dialog, a pause in
//! typing the title sends it to Steam (games), Open Library (books), Wikipedia (movies) or TVmaze
//! (shows); the first hit becomes the cover unless the user chose one, and "Other covers" lists the rest.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use minimal_feed_core::http::HttpFetcher;
use minimal_feed_core::Store;
use minimal_feed_diary::{self as diary, Entry, FoundCover, Kind, NewEntry, Status};
use slint::{Color, ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};
use time::{Date, Month};

use crate::day::Today;
use crate::spine_text::{self, Face, Spec};
use crate::{ChapterData, CoverHit, Diary, DiaryEntry, MainWindow, NoteData, ShelfData};

/// How long typing must pause before the title is looked up.
const LOOKUP_PAUSE: Duration = Duration::from_millis(700);

/// Cloth and print colors for made-up covers and book spines (light ones get dark ink).
const TONES: [(u32, bool); 12] = [
    (0x23395b, false),
    (0x6b2737, false),
    (0x2f4f3a, false),
    (0xc89b3c, true),
    (0x2a6f73, false),
    (0xe6dcc3, true),
    (0x3a3a3a, false),
    (0xa4502c, false),
    (0x5a3d5c, false),
    (0x7d9bbd, true),
    (0x8a8f4a, false),
    (0xd7a9a0, true),
];

pub struct View {
    store: Rc<Store>,
    ui: slint::Weak<MainWindow>,
    today: Date,
    covers_dir: PathBuf,
    /// The shelves shown (`Diary.shelves`). Kept, so an update changes rows in place and each shelf
    /// keeps its scroll position.
    shelves: Rc<VecModel<ShelfData>>,
    /// The open item (one at a time, across all shelves) and its selected chapter (0 none).
    open: Option<(Kind, i64)>,
    /// The first shelf's kind while nothing is current on any shelf (the inline add form's kind).
    idle_kind: Option<i32>,
    chapter: i64,
    /// Local cover files, decoded once.
    files: HashMap<String, Image>,
    /// Spine titles drawn turned (src/spine_text.rs), and the window scale they are drawn for.
    spines: spine_text::Cache,
    scale: f32,
    /// The dialog's cover lookup: a pause after typing a title starts it; the thread leaves its
    /// (request number, title, hits) here before signalling `Diary.covers-found`.
    lookup_timer: slint::Timer,
    lookup_seq: u32,
    lookup_inbox: Arc<Mutex<Option<(u32, String, Vec<FoundCover>)>>>,
    /// Shows the hits once they arrive (the button was pressed, not a pause in typing).
    show_hits: bool,
    hits: Vec<FoundCover>,
    /// The title `hits` were found for.
    hits_for: String,
    /// The (cover, by, pages) the lookup filled in; a field still holding its value may be replaced.
    filled: (String, String, String),
}

fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.to_lowercase().bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn rgb(v: u32) -> Color {
    Color::from_rgb_u8((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

fn kind_of(k: i32) -> Kind {
    Kind::from_i64(k as i64)
}

/// A shelf's name in the stats line, for `n` of them: "game", "TV show".
fn noun(kind: Kind) -> &'static str {
    ["game", "book", "movie", "TV show"][kind as usize]
}

/// "3 games, 5 books and 1 movie" from the counts that aren't 0.
fn tally(counts: &[(Kind, usize)]) -> String {
    let parts: Vec<String> = counts
        .iter()
        .filter(|(_, n)| *n > 0)
        .map(|(k, n)| format!("{n} {}{}", noun(*k), if *n == 1 { "" } else { "s" }))
        .collect();
    match parts.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

/// "3 Nov", with the year when it is not this year.
fn day_label(iso: &str, today: Date) -> String {
    let Some(d) = crate::parse_date(iso) else { return String::new() };
    let month = &d.month().to_string()[..3];
    if d.year() == today.year() {
        format!("{} {month}", d.day())
    } else {
        format!("{} {month} {}", d.day(), d.year())
    }
}

fn when(e: &Entry, today: Date) -> String {
    let started = e.started_on.as_deref().map(|d| day_label(d, today)).unwrap_or_default();
    match e.status {
        Status::Current if started.is_empty() => String::new(),
        Status::Current => format!("since {started}"),
        Status::Finished => {
            let Some(d) = e.finished_on.as_deref().and_then(crate::parse_date) else { return "Finished".into() };
            // Past years read better as a month: "Finished March 2025".
            if d.year() == today.year() {
                format!("Finished {}", day_label(&d.to_string(), today))
            } else {
                format!("Finished {} {}", d.month(), d.year())
            }
        }
        Status::Paused if started.is_empty() => "Paused".into(),
        Status::Paused => format!("Paused · started {started}"),
    }
}

impl View {
    fn cover_image(&mut self, cover: &str) -> Option<Image> {
        if cover.is_empty() || cover.starts_with("https://") {
            return None;
        }
        if let Some(img) = self.files.get(cover) {
            return Some(img.clone());
        }
        let img = Image::load_from_path(Path::new(cover)).ok()?;
        self.files.insert(cover.to_string(), img.clone());
        Some(img)
    }

    fn entry_data(&mut self, e: &Entry) -> DiaryEntry {
        let h = fnv(&e.title);
        let (tone, light) = TONES[(h % TONES.len() as u64) as usize];
        let file = self.cover_image(&e.cover);
        let thick = if e.total > 0 && e.kind == Kind::Show {
            // Box sets: a season or two is thin, eight seasons is thick.
            ((e.total as f32 - 8.0) / 72.0).clamp(0.0, 1.0)
        } else if e.total > 0 {
            ((e.total as f32 - 120.0) / 480.0).clamp(0.0, 1.0)
        } else {
            ((h >> 8) % 100) as f32 / 100.0 * 0.6 + 0.2
        };
        let tall = ((h >> 20) % 100) as f32 / 100.0;
        let ink = if light { 0x2b2118 } else { 0xf5efe2 };
        let spine_art = if e.id == 0 { Image::default() } else { self.spine_art(e, thick, tall, ink) };
        DiaryEntry {
            spine_art,
            id: e.id as i32,
            kind: e.kind as i32,
            title: e.title.as_str().into(),
            by: e.by.as_str().into(),
            cover_url: if e.cover.starts_with("https://") { e.cover.as_str().into() } else { SharedString::new() },
            has_file: file.is_some(),
            cover_file: file.unwrap_or_default(),
            status: e.status as i32,
            rating: e.rating as i32,
            progress: e.progress as i32,
            total: e.total as i32,
            when: when(e, self.today).into(),
            note: e.note.as_str().into(),
            tone: rgb(tone),
            ink: rgb(ink),
            thick,
            tall,
        }
    }

    /// The spine's title, drawn turned. Font, size and room follow the spines in ui/diary.slint
    /// (GameSpine, BookSpine, MovieSpine, ShowSpine: their SpineText's size and its margins).
    fn spine_art(&mut self, e: &Entry, thick: f32, tall: f32, ink: u32) -> Image {
        let white = [255, 255, 255];
        let tone_ink = [(ink >> 16) as u8, (ink >> 8) as u8, ink as u8];
        let (face, size, run, ink) = match e.kind {
            // On the insert's spine in the game's color (ui/diary.slint GameSpine).
            Kind::Game => (Face::Sans, 12.0, 216 - 28, tone_ink),
            Kind::Book => {
                let (w, h) = ((20.0 + thick * 24.0).round(), (226.0 * (0.76 + tall * 0.24)).round());
                (Face::Serif, (w * 0.42).min(12.0), h as u32 - 48, tone_ink)
            }
            Kind::Movie => (Face::Sans, 11.0, 212 - 40, white),
            Kind::Show => (Face::Sans, ((28.0 + thick * 16.0).round() * 0.4).min(12.0), 214 - 44, tone_ink),
        };
        let scale = (self.scale * 100.0).round() as u32;
        self.spines.get(Spec { text: e.title.clone(), face, size: (size * 100.0f32).round() as u32, run, ink, scale })
    }

    fn publish(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        // Spine titles are drawn for the window's scale (Interface size, the display's own scaling).
        self.scale = ui.window().scale_factor();
        let g = ui.global::<Diary>();
        let year = self.today.year().to_string();
        let on = diary::shelves(&self.store);
        // Its shelf was switched off.
        if self.open.is_some_and(|(k, _)| !on[k as usize]) {
            self.open = None;
        }
        let mut finished = Vec::new();
        let mut shelves = Vec::new();
        for kind in Kind::ALL.into_iter().filter(|k| on[*k as usize]) {
            let current = diary::current(&self.store, kind).ok().flatten();
            let shelf = diary::shelf(&self.store, kind).unwrap_or_default();
            let done = shelf
                .iter()
                .filter(|e| e.status == Status::Finished && e.finished_on.as_deref().is_some_and(|d| d.starts_with(&year)))
                .count();
            finished.push((kind, done));
            let open_id = self.open.filter(|(ok, _)| *ok == kind).map(|(_, id)| id);
            let index = open_id.and_then(|id| shelf.iter().position(|e| e.id == id));
            // Gone (deleted), and not the current one either: nothing is open.
            if open_id.is_some() && index.is_none() && current.as_ref().map(|e| e.id) != open_id {
                self.open = None;
            }
            let current = current.map(|e| self.entry_data(&e)).unwrap_or_default();
            let rows: Vec<DiaryEntry> = shelf.iter().map(|e| self.entry_data(e)).collect();
            let shown = index.map(|i| rows[i].clone()).unwrap_or_else(|| current.clone());
            if self.open.is_some_and(|(ok, _)| ok == kind) {
                g.set_opened(shown.clone());
            }
            let selected = index.map_or(-1, |i| i as i32);
            shelves.push(ShelfData { kind: kind as i32, current, items: ModelRc::new(VecModel::from(rows)), selected, shown });
        }
        // Nothing current on any shelf: the open area offers the add form for the first shelf (games first).
        let idle_kind = shelves.iter().all(|s| s.current.id == 0).then(|| shelves.first().map(|s| s.kind)).flatten();
        let same = self.shelves.row_count() == shelves.len()
            && shelves.iter().enumerate().all(|(i, s)| self.shelves.row_data(i).is_some_and(|old| old.kind == s.kind));
        if same {
            for (i, s) in shelves.into_iter().enumerate() {
                self.shelves.set_row_data(i, s);
            }
        } else {
            self.shelves.set_vec(shelves);
        }
        self.publish_journal(&ui);
        let done = tally(&finished);
        g.set_stats(if done.is_empty() { SharedString::new() } else { format!("{year} so far: {done} finished.").into() });
        self.idle_kind = idle_kind;
        self.offer_inline();
    }

    /// Shows the inline add form while nothing is current or open and no dialog is up; takes it away
    /// once something is.
    fn offer_inline(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<Diary>();
        match self.idle_kind.filter(|_| self.open.is_none()) {
            Some(kind) if !g.get_editing() => {
                self.open_dialog(kind_of(kind), None);
                g.set_inline(true);
            }
            None if g.get_inline() => {
                g.set_editing(false);
                g.set_inline(false);
            }
            _ => {}
        }
    }

    /// The open one's chapters and the selected chapter's notes. The chapter stays selected while it
    /// exists; otherwise the last one (where writing usually goes on) is.
    fn publish_journal(&mut self, ui: &MainWindow) {
        let g = ui.global::<Diary>();
        g.set_open_kind(self.open.map_or(-1, |(k, _)| k as i32));
        let chapters = self.open.map(|(_, id)| diary::chapters(&self.store, id).unwrap_or_default()).unwrap_or_default();
        let chapter = chapters.iter().find(|c| c.id == self.chapter).or(chapters.last());
        self.chapter = chapter.map_or(0, |c| c.id);
        g.set_chapter(self.chapter as i32);
        g.set_chapter_title(chapter.map(|c| c.title.as_str()).unwrap_or_default().into());
        let notes: Vec<NoteData> = diary::notes(&self.store, self.chapter)
            .unwrap_or_default()
            .into_iter()
            .map(|n| {
                let date = crate::parse_date(&n.written_on)
                    .map(|d| format!("{:.3} {}", d.weekday().to_string(), day_label(&n.written_on, self.today)))
                    .unwrap_or(n.written_on);
                NoteData { id: n.id as i32, date: date.into(), text: n.text.into() }
            })
            .collect();
        g.set_notes(ModelRc::new(VecModel::from(notes)));
        let rows: Vec<ChapterData> = chapters
            .into_iter()
            .map(|c| ChapterData { id: c.id as i32, title: c.title.into(), count: c.notes as i32 })
            .collect();
        g.set_chapters(ModelRc::new(VecModel::from(rows)));
    }

    fn open(&mut self, kind: Kind, id: i64) {
        let next = (id > 0).then_some((kind, id));
        if next != self.open {
            self.chapter = 0;
        }
        self.open = next;
        self.publish();
    }

    /// The dialog's case or book, from the fields as typed.
    fn refresh_preview(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<Diary>();
        let title = g.get_title().trim().to_string();
        let e = Entry {
            id: 0,
            kind: kind_of(g.get_edit_kind()),
            title: if title.is_empty() { "Title".into() } else { title },
            by: g.get_by().trim().to_string(),
            cover: g.get_cover().trim().to_string(),
            status: Status::Current,
            rating: 0,
            progress: 0,
            total: g.get_pages().trim().parse().unwrap_or(0),
            started_on: None,
            finished_on: None,
            note: String::new(),
        };
        let name = self.hits.iter().find(|h| h.url == e.cover).map(|h| h.name.as_str()).unwrap_or_default();
        g.set_cover_name(name.into());
        g.set_preview(self.entry_data(&e));
    }

    fn open_dialog(&mut self, kind: Kind, e: Option<Entry>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<Diary>();
        // Shelf buttons open the dialog; `offer_inline` turns this back on for the inline form.
        g.set_inline(false);
        g.set_edit_kind(kind as i32);
        g.set_edit_id(e.as_ref().map_or(-1, |e| e.id as i32));
        g.set_title(e.as_ref().map(|e| e.title.as_str()).unwrap_or_default().into());
        g.set_by(e.as_ref().map(|e| e.by.as_str()).unwrap_or_default().into());
        g.set_cover(e.as_ref().map(|e| e.cover.as_str()).unwrap_or_default().into());
        g.set_pages(e.as_ref().filter(|e| e.total > 0).map(|e| e.total.to_string()).unwrap_or_default().into());
        g.set_finished(false);
        g.set_rating(0);
        g.set_cover_status(SharedString::new());
        g.set_error(SharedString::new());
        g.set_editing(true);
        self.lookup_timer.stop();
        self.lookup_seq += 1;
        self.show_hits = false;
        self.hits.clear();
        self.hits_for.clear();
        self.filled = Default::default();
        g.set_covers(ModelRc::default());
        g.set_picking(false);
        self.refresh_preview();
    }

    /// Looks the dialog's title up on its kind's site (`site`) on a thread.
    fn look_up(&mut self, show: bool) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<Diary>();
        let title = g.get_title().trim().to_string();
        let kind = kind_of(g.get_edit_kind());
        self.lookup_seq += 1;
        self.show_hits = show;
        if title.is_empty() {
            if show {
                g.set_cover_status("Type the title first.".into());
            }
            return;
        }
        g.set_cover_status(format!("Looking on {}…", site(kind)).into());
        let (seq, inbox, weak) = (self.lookup_seq, self.lookup_inbox.clone(), self.ui.clone());
        std::thread::spawn(move || {
            let hits = HttpFetcher::new()
                .get_text(&diary::cover_search_url(kind, &title), &[])
                .ok()
                .filter(|(status, _)| *status == 200)
                .map(|(_, body)| diary::parse_covers(kind, &body))
                .unwrap_or_default();
            *inbox.lock().unwrap_or_else(|e| e.into_inner()) = Some((seq, title, hits));
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.global::<Diary>().invoke_covers_found();
                }
            });
        });
    }

    /// Takes in a finished lookup: lists the hits and, unless the user chose a cover of their own,
    /// uses the first one.
    fn covers_found(&mut self) {
        let Some((seq, title, hits)) = self.lookup_inbox.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<Diary>();
        // The dialog was closed, or a newer lookup started.
        if seq != self.lookup_seq || !g.get_editing() || g.get_title().trim() != title {
            return;
        }
        let site = site(kind_of(g.get_edit_kind()));
        let rows: Vec<CoverHit> = hits
            .iter()
            .map(|h| CoverHit { name: h.name.as_str().into(), url: h.url.as_str().into(), by: h.by.as_str().into() })
            .collect();
        g.set_covers(ModelRc::new(VecModel::from(rows)));
        self.hits = hits;
        self.hits_for = title;
        let Some(first) = self.hits.first().cloned() else {
            g.set_picking(false);
            g.set_cover_status(format!("Nothing found on {site}.").into());
            return;
        };
        if g.get_cover().trim().is_empty() || g.get_cover().as_str() == self.filled.0 {
            self.fill(&ui, &first);
        }
        g.set_cover_status(format!("Found on {site}.").into());
        if self.show_hits {
            g.set_picking(true);
        }
        self.refresh_preview();
    }

    /// Puts a hit's cover in, and its author and pages where those are empty or were filled by a
    /// lookup.
    fn fill(&mut self, ui: &MainWindow, hit: &FoundCover) {
        let g = ui.global::<Diary>();
        g.set_cover(hit.url.as_str().into());
        self.filled.0 = hit.url.clone();
        let by = g.get_by().trim().to_string();
        if (by.is_empty() || by == self.filled.1) && !hit.by.is_empty() {
            g.set_by(hit.by.as_str().into());
            self.filled.1 = hit.by.clone();
        }
        let pages = g.get_pages().trim().to_string();
        if (pages.is_empty() || pages == self.filled.2) && hit.pages > 0 {
            self.filled.2 = hit.pages.to_string();
            g.set_pages(self.filled.2.as_str().into());
        }
    }
}

fn site(kind: Kind) -> &'static str {
    ["Steam", "Open Library", "Wikipedia", "TVmaze"][kind as usize]
}

impl View {

    fn save(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<Diary>();
        let pages = g.get_pages().trim().to_string();
        let total = match pages.parse::<i64>() {
            _ if pages.is_empty() => 0,
            Ok(n) if n >= 0 => n,
            _ => {
                let what = if g.get_edit_kind() == Kind::Show as i32 { "Episodes should be a number, like 24." } else { "Pages should be a number, like 320." };
                g.set_error(what.into());
                return;
            }
        };
        let (title, by, cover) = (g.get_title().to_string(), g.get_by().to_string(), g.get_cover().to_string());
        if title.trim().is_empty() {
            g.set_error("Give it a title.".into());
            return;
        }
        let kind = kind_of(g.get_edit_kind());
        let now = crate::deck_view::unix_now();
        let saved = if g.get_edit_id() < 0 {
            let new = NewEntry { title, by, cover, total, finished: g.get_finished(), rating: g.get_rating() as i64 };
            let added = diary::add(&self.store, kind, &new, &self.today.to_string(), now);
            if let Ok(Some(id)) = added {
                // Opens the new one, ready for its first chapter.
                self.open = Some((kind, id));
                self.chapter = 0;
            }
            added.map(|id| id.is_some())
        } else {
            diary::update(&self.store, g.get_edit_id() as i64, &title, &by, &cover, total, now)
        };
        match saved {
            Ok(true) => {
                g.set_editing(false);
                self.publish();
            }
            Ok(false) => g.set_error("Give it a title.".into()),
            Err(e) => g.set_error(format!("Couldn’t save. Try again. ({e})").into()),
        }
    }
}

/// Copies a picked cover into the app's covers folder; returns the copy's path.
fn keep_cover(dir: &Path, picked: &Path) -> Option<PathBuf> {
    let ext = picked.extension()?.to_string_lossy().to_lowercase();
    std::fs::create_dir_all(dir).ok()?;
    let target = dir.join(format!("{:016x}.{ext}", fnv(&picked.to_string_lossy())));
    std::fs::copy(picked, &target).ok()?;
    Some(target)
}

pub fn install(ui: &MainWindow, store: Rc<Store>, today: &Rc<Today>) -> Rc<RefCell<View>> {
    let view = Rc::new(RefCell::new(View {
        store,
        ui: ui.as_weak(),
        today: today.get(),
        covers_dir: crate::data_dir().join("covers"),
        shelves: Rc::new(VecModel::default()),
        open: None,
        idle_kind: None,
        chapter: 0,
        files: HashMap::new(),
        spines: spine_text::Cache::default(),
        scale: 1.0,
        lookup_timer: slint::Timer::default(),
        lookup_seq: 0,
        lookup_inbox: Arc::new(Mutex::new(None)),
        show_hits: false,
        hits: Vec::new(),
        hits_for: String::new(),
        filled: Default::default(),
    }));
    ui.global::<Diary>().set_shelves(ModelRc::from(view.borrow().shelves.clone()));
    view.borrow_mut().publish();
    today.on_change({
        let view = Rc::downgrade(&view);
        move |day| {
            if let Some(v) = view.upgrade() {
                let mut v = v.borrow_mut();
                v.today = day;
                v.publish();
            }
        }
    });
    let g = ui.global::<Diary>();
    let now = crate::deck_view::unix_now;

    g.on_step({
        let view = view.clone();
        move |id, d| {
            let mut v = view.borrow_mut();
            if diary::step_progress(&v.store, id as i64, d as i64).is_ok() {
                v.publish();
            }
        }
    });
    g.on_rate({
        let view = view.clone();
        move |id, r| {
            let mut v = view.borrow_mut();
            if diary::set_rating(&v.store, id as i64, r as i64).is_ok() {
                v.publish();
            }
        }
    });
    g.on_resume({
        let view = view.clone();
        move |id| {
            let mut v = view.borrow_mut();
            let today = v.today.to_string();
            if diary::resume(&v.store, id as i64, &today, now()).is_ok() {
                v.publish();
            }
        }
    });
    g.on_open({
        let view = view.clone();
        move |kind, id| view.borrow_mut().open(kind_of(kind), id as i64)
    });
    g.on_pick_chapter({
        let view = view.clone();
        move |id| {
            let mut v = view.borrow_mut();
            v.chapter = id as i64;
            if let Some(ui) = v.ui.upgrade() {
                v.publish_journal(&ui);
            }
        }
    });
    g.on_add_chapter({
        let view = view.clone();
        move |title| {
            let mut v = view.borrow_mut();
            let Some((_, entry)) = v.open else { return };
            if let Ok(Some(id)) = diary::add_chapter(&v.store, entry, &title) {
                v.chapter = id;
                if let Some(ui) = v.ui.upgrade() {
                    v.publish_journal(&ui);
                }
            }
        }
    });
    g.on_remove_chapter({
        let view = view.clone();
        move |id| {
            let mut v = view.borrow_mut();
            if diary::remove_chapter(&v.store, id as i64).is_ok() {
                if let Some(ui) = v.ui.upgrade() {
                    v.publish_journal(&ui);
                }
            }
        }
    });
    g.on_add_note({
        let view = view.clone();
        move |text| {
            let mut v = view.borrow_mut();
            let today = v.today.to_string();
            if v.chapter > 0 && diary::add_note(&v.store, v.chapter, &text, &today, now()).is_ok() {
                if let Some(ui) = v.ui.upgrade() {
                    v.publish_journal(&ui);
                }
            }
        }
    });
    g.on_remove_note({
        let view = view.clone();
        move |id| {
            let mut v = view.borrow_mut();
            if diary::remove_note(&v.store, id as i64).is_ok() {
                if let Some(ui) = v.ui.upgrade() {
                    v.publish_journal(&ui);
                }
            }
        }
    });
    g.on_add({
        let view = view.clone();
        move |kind| view.borrow_mut().open_dialog(kind_of(kind), None)
    });
    g.on_edit({
        let view = view.clone();
        move |id| {
            let mut v = view.borrow_mut();
            if let Ok(Some(e)) = diary::get(&v.store, id as i64) {
                v.open_dialog(e.kind, Some(e));
            }
        }
    });
    g.on_fields_changed({
        let view = view.clone();
        move || view.borrow_mut().refresh_preview()
    });
    g.on_cancel({
        let view = view.clone();
        move || {
            let mut v = view.borrow_mut();
            if let Some(ui) = v.ui.upgrade() {
                ui.global::<Diary>().set_editing(false);
            }
            // Nothing current: the inline add form comes back.
            v.offer_inline();
        }
    });
    g.on_save({
        let view = view.clone();
        move || view.borrow_mut().save()
    });
    g.on_remove({
        let view = view.clone();
        move || {
            let mut v = view.borrow_mut();
            let Some(ui) = v.ui.upgrade() else { return };
            let g = ui.global::<Diary>();
            if diary::remove(&v.store, g.get_edit_id() as i64).is_ok() {
                g.set_editing(false);
                v.publish();
            }
        }
    });
    g.on_browse({
        let view = view.clone();
        move || {
            let dir = view.borrow().covers_dir.clone();
            let weak = view.borrow().ui.clone();
            // The dialog blocks its thread until closed.
            std::thread::spawn(move || {
                let picked = rfd::FileDialog::new()
                    .set_title("Choose a cover image")
                    .add_filter("Images", &["png", "jpg", "jpeg"])
                    .pick_file();
                let Some(copy) = picked.and_then(|p| keep_cover(&dir, &p)) else { return };
                let path = copy.to_string_lossy().into_owned();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    let g = ui.global::<Diary>();
                    g.set_cover(path.into());
                    g.set_cover_status(SharedString::new());
                    ui.global::<Diary>().invoke_fields_changed();
                });
            });
        }
    });
    g.on_title_edited({
        let view = view.clone();
        move || {
            let weak = Rc::downgrade(&view);
            let mut v = view.borrow_mut();
            // Drops a lookup still running for the old title.
            v.lookup_seq += 1;
            v.lookup_timer.start(slint::TimerMode::SingleShot, LOOKUP_PAUSE, move || {
                if let Some(view) = weak.upgrade() {
                    view.borrow_mut().look_up(false);
                }
            });
        }
    });
    g.on_find_cover({
        let view = view.clone();
        move || {
            let mut v = view.borrow_mut();
            let Some(ui) = v.ui.upgrade() else { return };
            let g = ui.global::<Diary>();
            // Hits for the title as typed are already in: just show them.
            if !v.hits.is_empty() && v.hits_for == g.get_title().trim() {
                g.set_picking(true);
            } else {
                v.lookup_timer.stop();
                v.look_up(true);
            }
        }
    });
    g.on_pick_cover({
        let view = view.clone();
        move |i| {
            let mut v = view.borrow_mut();
            let (Some(ui), Some(hit)) = (v.ui.upgrade(), v.hits.get(i as usize).cloned()) else { return };
            v.fill(&ui, &hit);
            // Chosen by hand: a later title edit keeps it.
            v.filled.0.clear();
            v.refresh_preview();
        }
    });
    g.on_covers_found({
        let view = view.clone();
        move || view.borrow_mut().covers_found()
    });
    g.on_finish({
        let view = view.clone();
        move |id| {
            let v = view.borrow();
            let (Some(ui), Ok(Some(e))) = (v.ui.upgrade(), diary::get(&v.store, id as i64)) else { return };
            let g = ui.global::<Diary>();
            g.set_finish_title(e.title.into());
            g.set_finish_rating(0);
            g.set_finish_note(SharedString::new());
            g.set_finishing(id);
        }
    });
    g.on_finish_save({
        let view = view.clone();
        move || {
            let mut v = view.borrow_mut();
            let Some(ui) = v.ui.upgrade() else { return };
            let g = ui.global::<Diary>();
            let id = g.get_finishing() as i64;
            let today = v.today.to_string();
            let note = g.get_finish_note().to_string();
            if diary::finish(&v.store, id, g.get_finish_rating() as i64, &note, &today, now()).is_ok() {
                g.set_finishing(-1);
                v.publish();
            }
        }
    });
    view
}

/// A few games and books, with real cover links (fetched like feed thumbnails), for `--demo`.
pub fn seed_demo(store: &Store, today: Date) -> Result<(), minimal_feed_core::Error> {
    let steam = |id: u32| format!("https://cdn.cloudflare.steamstatic.com/steam/apps/{id}/library_600x900.jpg");
    let ol = |id: u32| format!("https://covers.openlibrary.org/b/id/{id}-L.jpg");
    let date = |y: i32, m: Month, d: u8| Date::from_calendar_date(y, m, d).map(|d| d.to_string()).unwrap_or_default();
    let mut t = crate::deck_view::unix_now() - 400 * 86_400;
    let mut put = |kind: Kind, title: &str, by: &str, cover: String, total: i64, rating: i64, on: String| {
        t += 86_400;
        let new = NewEntry { title: title.into(), by: by.into(), cover, total, finished: true, rating };
        diary::add(store, kind, &new, &on, t)
    };
    // Finished, oldest first.
    put(Kind::Game, "Celeste", "Maddy Makes Games", steam(504230), 0, 4, date(2025, Month::March, 9))?;
    put(Kind::Game, "Hollow Knight", "Team Cherry", steam(367520), 0, 5, date(2025, Month::August, 30))?;
    let hades = put(Kind::Game, "Hades", "Supergiant Games", steam(1145360), 0, 5, date(2026, Month::February, 14))?;
    put(Kind::Game, "Outer Wilds", "Mobius Digital", steam(753640), 0, 5, date(2026, Month::June, 21))?;
    put(Kind::Book, "Atomic Habits", "James Clear", ol(12539702), 322, 3, date(2025, Month::May, 2))?;
    put(Kind::Book, "Norwegian Wood", "Haruki Murakami", ol(2237620), 389, 4, date(2025, Month::October, 11))?;
    let piranesi = put(Kind::Book, "Piranesi", "Susanna Clarke", ol(10226290), 272, 5, date(2026, Month::April, 3))?;
    put(Kind::Book, "Project Hail Mary", "Andy Weir", ol(11200092), 496, 5, date(2026, Month::September, 27))?;
    // Movies and shows (their shelves are off until switched on in Settings, or `--diary-shelves`).
    let wiki = |path: &str| format!("https://upload.wikimedia.org/wikipedia/en/{path}");
    let maze = |path: &str| format!("https://static.tvmaze.com/uploads/images/medium_portrait/{path}");
    put(Kind::Movie, "Spirited Away", "Hayao Miyazaki", wiki("d/db/Spirited_Away_Japanese_poster.png"), 0, 5, date(2025, Month::December, 20))?;
    put(Kind::Movie, "Arrival", "Denis Villeneuve", wiki("d/df/Arrival%2C_Movie_Poster.jpg"), 0, 4, date(2026, Month::March, 1))?;
    put(Kind::Movie, "Past Lives", "Celine Song", wiki("d/da/Past_Lives_film_poster.png"), 0, 5, date(2026, Month::October, 4))?;
    put(Kind::Show, "Shōgun", "FX", maze("506/1265637.jpg"), 10, 5, date(2026, Month::May, 9))?;
    put(Kind::Show, "Frieren: Beyond Journey's End", "NTV", maze("479/1198409.jpg"), 28, 5, date(2026, Month::August, 2))?;
    if let Some(id) = hades {
        diary::set_note(store, id, "One more run. Every time.")?;
    }
    if let Some(id) = piranesi {
        diary::set_note(store, id, "The beauty of the House is immeasurable.")?;
    }
    // Put down for the current ones (no cover: a made-up one is drawn).
    let start = |days: i64| (today - time::Duration::days(days)).to_string();
    let ago = |days: i64| crate::deck_view::unix_now() - days * 86_400;
    let current = |title: &str, by: &str, cover: String, total: i64| NewEntry {
        title: title.into(),
        by: by.into(),
        cover,
        total,
        ..NewEntry::default()
    };
    diary::add(store, Kind::Game, &current("Stardew Valley", "ConcernedApe", String::new(), 0), &start(40), ago(40))?;
    diary::add(store, Kind::Book, &current("Kitchen", "Banana Yoshimoto", String::new(), 152), &start(30), ago(30))?;
    if let Some(id) = diary::add(store, Kind::Show, &current("Severance", "Apple TV", maze("548/1371406.jpg"), 19), &start(12), ago(12))? {
        diary::step_progress(store, id, 13)?;
    }
    if let Some(id) = diary::add(store, Kind::Game, &current("Elden Ring", "FromSoftware", steam(1245620), 0), &start(16), ago(16))? {
        diary::step_progress(store, id, 64)?;
        let journal = [
            ("Limgrave", vec![(15, "Made a Samurai. Died to the Tree Sentinel four times before riding past it."), (13, "Margit finally down, with Rogier's spirit ash. Hands still shaking.")]),
            ("Liurnia of the Lakes", vec![(8, "The academy gate in the fog is the prettiest thing in the game so far."), (5, "Rennala: the second phase is a light show. Took the moon sorcery.")]),
            ("Caelid", vec![(1, "Everything here wants me dead. Got the Smithing Stones and ran.")]),
        ];
        for (chapter, notes) in journal {
            if let Some(c) = diary::add_chapter(store, id, chapter)? {
                for (days, text) in notes {
                    diary::add_note(store, c, text, &start(days), ago(days))?;
                }
            }
        }
    }
    if let Some(id) = diary::add(store, Kind::Book, &current("Le Petit Prince", "Antoine de Saint-Exupéry", ol(10708272), 96), &start(9), ago(9))? {
        diary::step_progress(store, id, 41)?;
        let journal = [
            ("I – Le dessin", vec![(9, "« Les grandes personnes ne comprennent jamais rien toutes seules. » New word: un boa fermé.")]),
            ("VII – La fleur", vec![(4, "Read it aloud twice. The passive voice is everywhere; looked up « se fâcher ».")]),
            ("XXI – Le renard", vec![(1, "« On ne voit bien qu’avec le cœur. » Copied the whole page into my notebook.")]),
        ];
        for (chapter, notes) in journal {
            if let Some(c) = diary::add_chapter(store, id, chapter)? {
                for (days, text) in notes {
                    diary::add_note(store, c, text, &start(days), ago(days))?;
                }
            }
        }
    }
    Ok(())
}
