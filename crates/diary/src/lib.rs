//! Diary module (handover sections 15 and 22.1): the game being played and the book being read, and a
//! shelf of past ones with ratings, dates and notes.
//!
//! Owns the `diary_` tables in the shared SQLite file and nothing else. Each kind has at most one
//! current entry: starting another pauses the one before, which goes on the shelf until it is resumed.
//! Covers are an https URL (cached like thumbnails) or a local image file; [`cover_search_url`] and
//! [`parse_cover`] find one on Steam (games), Open Library (books), Wikipedia (movies) or TVmaze (TV shows).
//! Which shelves the page shows is a setting here too ([`shelves`]).

use minimal_feed_core::rusqlite::{params, OptionalExtension, Row};
use minimal_feed_core::{Result, Store};

pub const MODULE: &str = "diary";

const MIGRATIONS: &[&str] = &[r#"
CREATE TABLE diary_entries (
    id          INTEGER PRIMARY KEY,
    kind        INTEGER NOT NULL,
    title       TEXT NOT NULL,
    by_name     TEXT NOT NULL DEFAULT '',
    cover       TEXT NOT NULL DEFAULT '',
    status      INTEGER NOT NULL,
    rating      INTEGER NOT NULL DEFAULT 0,
    progress    INTEGER NOT NULL DEFAULT 0,
    total       INTEGER NOT NULL DEFAULT 0,
    started_on  TEXT,
    finished_on TEXT,
    note        TEXT NOT NULL DEFAULT '',
    updated_at  INTEGER NOT NULL
);
CREATE INDEX diary_entries_kind ON diary_entries (kind, status);
"#, r#"
-- Each game or book has chapters (acts, areas, book chapters), and each chapter its journal notes.
CREATE TABLE diary_chapters (
    id       INTEGER PRIMARY KEY,
    entry_id INTEGER NOT NULL,
    title    TEXT NOT NULL,
    position INTEGER NOT NULL
);
CREATE INDEX diary_chapters_entry ON diary_chapters (entry_id, position);
CREATE TABLE diary_notes (
    id         INTEGER PRIMARY KEY,
    chapter_id INTEGER NOT NULL,
    written_on TEXT NOT NULL,
    text       TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX diary_notes_chapter ON diary_notes (chapter_id, created_at);
"#];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Game = 0,
    Book = 1,
    Movie = 2,
    /// A TV show.
    Show = 3,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Game, Kind::Book, Kind::Movie, Kind::Show];

    pub fn from_i64(v: i64) -> Kind {
        match v {
            1 => Kind::Book,
            2 => Kind::Movie,
            3 => Kind::Show,
            _ => Kind::Game,
        }
    }

    /// The name in settings and test flags.
    pub fn key(self) -> &'static str {
        ["game", "book", "movie", "show"][self as usize]
    }

    pub fn from_key(key: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.key() == key)
    }
}

/// Which shelves the Diary page shows, by `Kind`, as a comma list of keys. Games and books when unset
/// (the shelves the diary started with).
const SHELVES: &str = "diary.shelves";

pub fn shelves(store: &Store) -> [bool; 4] {
    let saved = store.setting(SHELVES).ok().flatten();
    let saved = saved.as_deref().unwrap_or("game,book");
    Kind::ALL.map(|k| saved.split(',').any(|s| s.trim() == k.key()))
}

/// Shows or hides a shelf; the entries stay stored. The last shelf shown can't be hidden (false).
pub fn set_shelf(store: &Store, kind: Kind, on: bool) -> Result<bool> {
    let mut now = shelves(store);
    now[kind as usize] = on;
    if !now.contains(&true) {
        return Ok(false);
    }
    let keys: Vec<&str> = Kind::ALL.iter().filter(|k| now[**k as usize]).map(|k| k.key()).collect();
    store.set_setting(SHELVES, &keys.join(","))?;
    Ok(true)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Current = 0,
    Finished = 1,
    /// Put down for another one; on the shelf until resumed.
    Paused = 2,
}

impl Status {
    fn from_i64(v: i64) -> Status {
        match v {
            0 => Status::Current,
            2 => Status::Paused,
            _ => Status::Finished,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub id: i64,
    pub kind: Kind,
    pub title: String,
    /// Author for books, studio for games; empty when not given.
    pub by: String,
    /// https URL or local file path; empty for none.
    pub cover: String,
    pub status: Status,
    /// 1-5 stars, 0 = not rated.
    pub rating: i64,
    /// Hours played, the page reached, or the episodes watched (movies: unused).
    pub progress: i64,
    /// Pages in the book or episodes in the show; 0 when unknown (and for games and movies).
    pub total: i64,
    /// `YYYY-MM-DD`
    pub started_on: Option<String>,
    pub finished_on: Option<String>,
    pub note: String,
}

const COLUMNS: &str =
    "id, kind, title, by_name, cover, status, rating, progress, total, started_on, finished_on, note";

fn row_to_entry(row: &Row) -> minimal_feed_core::rusqlite::Result<Entry> {
    Ok(Entry {
        id: row.get(0)?,
        kind: Kind::from_i64(row.get(1)?),
        title: row.get(2)?,
        by: row.get(3)?,
        cover: row.get(4)?,
        status: Status::from_i64(row.get(5)?),
        rating: row.get(6)?,
        progress: row.get(7)?,
        total: row.get(8)?,
        started_on: row.get(9)?,
        finished_on: row.get(10)?,
        note: row.get(11)?,
    })
}

/// Runs the module's migrations. Call once when the module is enabled.
pub fn enable(store: &mut Store) -> Result<()> {
    store.migrate_module(MODULE, MIGRATIONS)
}

pub fn get(store: &Store, id: i64) -> Result<Option<Entry>> {
    Ok(store
        .connection()
        .query_row(&format!("SELECT {COLUMNS} FROM diary_entries WHERE id = ?1"), [id], row_to_entry)
        .optional()?)
}

/// The game being played or the book being read.
pub fn current(store: &Store, kind: Kind) -> Result<Option<Entry>> {
    Ok(store
        .connection()
        .query_row(
            &format!("SELECT {COLUMNS} FROM diary_entries WHERE kind = ?1 AND status = 0 ORDER BY updated_at DESC LIMIT 1"),
            [kind as i64],
            row_to_entry,
        )
        .optional()?)
}

/// Finished and paused entries, most recent first (the one put down last stands next to the current one).
pub fn shelf(store: &Store, kind: Kind) -> Result<Vec<Entry>> {
    let mut stmt = store.connection().prepare_cached(&format!(
        "SELECT {COLUMNS} FROM diary_entries WHERE kind = ?1 AND status != 0
         ORDER BY COALESCE(finished_on, date(updated_at, 'unixepoch')) DESC, updated_at DESC, id DESC"
    ))?;
    let rows = stmt.query_map([kind as i64], row_to_entry)?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// What the add dialog collects.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NewEntry {
    pub title: String,
    pub by: String,
    pub cover: String,
    pub total: i64,
    /// Finished already (goes straight on the shelf) rather than started today.
    pub finished: bool,
    pub rating: i64,
}

/// Adds an entry. A current one pauses the kind's current entry. Returns None for an empty title.
pub fn add(store: &Store, kind: Kind, new: &NewEntry, today: &str, now: i64) -> Result<Option<i64>> {
    let title = new.title.trim();
    if title.is_empty() {
        return Ok(None);
    }
    let conn = store.connection();
    if !new.finished {
        pause_current(store, kind, now)?;
    }
    let (status, started, finished) =
        if new.finished { (Status::Finished, None, Some(today)) } else { (Status::Current, Some(today), None) };
    conn.execute(
        "INSERT INTO diary_entries (kind, title, by_name, cover, status, rating, total, started_on, finished_on, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            kind as i64,
            title,
            new.by.trim(),
            new.cover.trim(),
            status as i64,
            new.rating.clamp(0, 5),
            new.total.max(0),
            started,
            finished,
            now
        ],
    )?;
    Ok(Some(conn.last_insert_rowid()))
}

fn pause_current(store: &Store, kind: Kind, now: i64) -> Result<()> {
    store.connection().execute(
        "UPDATE diary_entries SET status = 2, updated_at = ?2 WHERE kind = ?1 AND status = 0",
        params![kind as i64, now],
    )?;
    Ok(())
}

/// Title, by, cover and page count, from the edit dialog.
pub fn update(store: &Store, id: i64, title: &str, by: &str, cover: &str, total: i64, now: i64) -> Result<bool> {
    let title = title.trim();
    if title.is_empty() {
        return Ok(false);
    }
    let n = store.connection().execute(
        "UPDATE diary_entries SET title = ?2, by_name = ?3, cover = ?4, total = ?5, updated_at = ?6 WHERE id = ?1",
        params![id, title, by.trim(), cover.trim(), total.max(0), now],
    )?;
    Ok(n > 0)
}

/// Makes a paused or finished entry the current one again (pausing the one being played or read).
/// A finished one is started over: its finish date is cleared.
pub fn resume(store: &Store, id: i64, today: &str, now: i64) -> Result<bool> {
    let Some(e) = get(store, id)? else { return Ok(false) };
    if e.status == Status::Current {
        return Ok(true);
    }
    pause_current(store, e.kind, now)?;
    let started = if e.status == Status::Finished { Some(today.to_string()) } else { e.started_on };
    store.connection().execute(
        "UPDATE diary_entries SET status = 0, finished_on = NULL, started_on = ?2, updated_at = ?3 WHERE id = ?1",
        params![id, started, now],
    )?;
    Ok(true)
}

/// Finishes an entry with its rating (0-5) and note.
pub fn finish(store: &Store, id: i64, rating: i64, note: &str, today: &str, now: i64) -> Result<bool> {
    let n = store.connection().execute(
        "UPDATE diary_entries SET status = 1, rating = ?2, note = ?3, finished_on = ?4, updated_at = ?5 WHERE id = ?1",
        params![id, rating.clamp(0, 5), note.trim(), today, now],
    )?;
    Ok(n > 0)
}

pub fn set_rating(store: &Store, id: i64, rating: i64) -> Result<bool> {
    let n = store
        .connection()
        .execute("UPDATE diary_entries SET rating = ?2 WHERE id = ?1", params![id, rating.clamp(0, 5)])?;
    Ok(n > 0)
}

pub fn set_note(store: &Store, id: i64, note: &str) -> Result<bool> {
    let n = store.connection().execute("UPDATE diary_entries SET note = ?2 WHERE id = ?1", params![id, note.trim()])?;
    Ok(n > 0)
}

/// Moves progress by `delta` (hours or pages), kept within 0 and the page count when known.
pub fn step_progress(store: &Store, id: i64, delta: i64) -> Result<Option<i64>> {
    let Some(e) = get(store, id)? else { return Ok(None) };
    let mut p = (e.progress + delta).max(0);
    if e.total > 0 {
        p = p.min(e.total);
    }
    store.connection().execute("UPDATE diary_entries SET progress = ?2 WHERE id = ?1", params![id, p])?;
    Ok(Some(p))
}

/// Removes an entry with its chapters and notes.
pub fn remove(store: &Store, id: i64) -> Result<bool> {
    let conn = store.connection();
    conn.execute(
        "DELETE FROM diary_notes WHERE chapter_id IN (SELECT id FROM diary_chapters WHERE entry_id = ?1)",
        [id],
    )?;
    conn.execute("DELETE FROM diary_chapters WHERE entry_id = ?1", [id])?;
    Ok(conn.execute("DELETE FROM diary_entries WHERE id = ?1", [id])? > 0)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Chapter {
    pub id: i64,
    pub title: String,
    pub notes: i64,
}

/// An entry's chapters in order, with how many notes each has.
pub fn chapters(store: &Store, entry_id: i64) -> Result<Vec<Chapter>> {
    let mut stmt = store.connection().prepare_cached(
        "SELECT c.id, c.title, (SELECT COUNT(*) FROM diary_notes n WHERE n.chapter_id = c.id)
         FROM diary_chapters c WHERE c.entry_id = ?1 ORDER BY c.position, c.id",
    )?;
    let rows = stmt.query_map([entry_id], |r| Ok(Chapter { id: r.get(0)?, title: r.get(1)?, notes: r.get(2)? }))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Adds a chapter at the end. An empty title becomes "Chapter N". None if the entry does not exist.
pub fn add_chapter(store: &Store, entry_id: i64, title: &str) -> Result<Option<i64>> {
    if get(store, entry_id)?.is_none() {
        return Ok(None);
    }
    let conn = store.connection();
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM diary_chapters WHERE entry_id = ?1", [entry_id], |r| r.get(0))?;
    let title = match title.trim() {
        "" => format!("Chapter {}", n + 1),
        t => t.to_string(),
    };
    conn.execute(
        "INSERT INTO diary_chapters (entry_id, title, position) VALUES (?1, ?2, ?3)",
        params![entry_id, title, n],
    )?;
    Ok(Some(conn.last_insert_rowid()))
}

pub fn rename_chapter(store: &Store, id: i64, title: &str) -> Result<bool> {
    let title = title.trim();
    if title.is_empty() {
        return Ok(false);
    }
    Ok(store.connection().execute("UPDATE diary_chapters SET title = ?2 WHERE id = ?1", params![id, title])? > 0)
}

/// Removes a chapter and its notes.
pub fn remove_chapter(store: &Store, id: i64) -> Result<bool> {
    let conn = store.connection();
    conn.execute("DELETE FROM diary_notes WHERE chapter_id = ?1", [id])?;
    Ok(conn.execute("DELETE FROM diary_chapters WHERE id = ?1", [id])? > 0)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    pub id: i64,
    /// `YYYY-MM-DD`
    pub written_on: String,
    pub text: String,
}

/// A chapter's notes, oldest first (it reads like a journal).
pub fn notes(store: &Store, chapter_id: i64) -> Result<Vec<Note>> {
    let mut stmt = store.connection().prepare_cached(
        "SELECT id, written_on, text FROM diary_notes WHERE chapter_id = ?1 ORDER BY created_at, id",
    )?;
    let rows = stmt.query_map([chapter_id], |r| Ok(Note { id: r.get(0)?, written_on: r.get(1)?, text: r.get(2)? }))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Writes a note in a chapter. None for empty text.
pub fn add_note(store: &Store, chapter_id: i64, text: &str, today: &str, now: i64) -> Result<Option<i64>> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let conn = store.connection();
    conn.execute(
        "INSERT INTO diary_notes (chapter_id, written_on, text, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![chapter_id, today, text, now],
    )?;
    Ok(Some(conn.last_insert_rowid()))
}

pub fn remove_note(store: &Store, id: i64) -> Result<bool> {
    Ok(store.connection().execute("DELETE FROM diary_notes WHERE id = ?1", [id])? > 0)
}

/// Percent-encodes a query value.
fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.trim().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Where to look a cover up: Steam's store search for games, Open Library's search for books,
/// English Wikipedia's film articles (their infobox poster) for movies, TVmaze for TV shows. None need
/// a key. (iTunes' movie search answered nothing from the user's region, checked 19 Nov 2026.)
pub fn cover_search_url(kind: Kind, title: &str) -> String {
    match kind {
        Kind::Game => format!("https://store.steampowered.com/api/storesearch/?term={}&cc=us&l=english", encode(title)),
        Kind::Book => format!(
            "https://openlibrary.org/search.json?q={}&limit=12&fields=title,author_name,cover_i,number_of_pages_median",
            encode(title)
        ),
        // `pilicense=any`: posters are non-free images, which page images leave out by default.
        Kind::Movie => format!(
            "https://en.wikipedia.org/w/api.php?action=query&format=json&formatversion=2&generator=search\
             &gsrsearch={}+hastemplate%3A%22Infobox_film%22&gsrlimit=10&prop=pageimages%7Cdescription\
             &piprop=thumbnail&pithumbsize=600&pilicense=any",
            encode(title)
        ),
        Kind::Show => format!("https://api.tvmaze.com/search/shows?q={}", encode(title)),
    }
}

/// The director in a Wikipedia film description: "2024 film by Denis Villeneuve" -> "Denis Villeneuve".
fn director(description: &str) -> String {
    description.rsplit_once(" by ").map(|(_, who)| who.trim().to_string()).unwrap_or_default()
}

/// A found cover: the result's name, its image URL, who made it (a book's first author, a film's
/// director, a show's network; may be empty) and, for books, the usual page count (0 if unknown).
#[derive(Debug, Clone, PartialEq)]
pub struct FoundCover {
    pub name: String,
    pub url: String,
    pub by: String,
    pub pages: i64,
}

/// Every result with a cover from the search response of [`cover_search_url`], best match first.
/// Games get Steam's portrait library art (600x900, close to a case's shape); books Open Library's
/// large cover; movies the article's poster; shows TVmaze's medium poster.
pub fn parse_covers(kind: Kind, json: &str) -> Vec<FoundCover> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else { return Vec::new() };
    let name = |x: &serde_json::Value, key: &str| x[key].as_str().unwrap_or_default().to_string();
    match kind {
        Kind::Game => v["items"]
            .as_array()
            .into_iter()
            .flatten()
            // Soundtracks come up for most games and have no portrait art.
            .filter(|i| !name(i, "name").to_lowercase().contains("soundtrack"))
            .filter_map(|i| {
                let id = i["id"].as_u64()?;
                Some(FoundCover {
                    name: name(i, "name"),
                    url: format!("https://cdn.cloudflare.steamstatic.com/steam/apps/{id}/library_600x900.jpg"),
                    by: String::new(),
                    pages: 0,
                })
            })
            .collect(),
        Kind::Book => v["docs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| {
                Some(FoundCover {
                    name: name(d, "title"),
                    url: format!("https://covers.openlibrary.org/b/id/{}-L.jpg", d["cover_i"].as_u64()?),
                    by: d["author_name"][0].as_str().unwrap_or_default().to_string(),
                    pages: d["number_of_pages_median"].as_i64().unwrap_or(0),
                })
            })
            .collect(),
        Kind::Movie => {
            // Pages come in page-id order; `index` is the search rank.
            let mut pages: Vec<&serde_json::Value> = v["query"]["pages"].as_array().into_iter().flatten().collect();
            pages.sort_by_key(|p| p["index"].as_i64().unwrap_or(i64::MAX));
            pages
                .into_iter()
                .filter_map(|p| {
                    Some(FoundCover {
                        name: name(p, "title"),
                        url: p["thumbnail"]["source"].as_str()?.to_string(),
                        by: director(p["description"].as_str().unwrap_or_default()),
                        pages: 0,
                    })
                })
                .collect()
        }
        Kind::Show => v
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| {
                let s = &r["show"];
                let image = &s["image"];
                // The medium poster (210x295, ~30 KB): originals often pass the 512 KB thumbnail limit.
                let url = image["medium"].as_str().or(image["original"].as_str())?;
                let network = s["network"]["name"].as_str().or(s["webChannel"]["name"].as_str()).unwrap_or_default();
                Some(FoundCover { name: name(s, "name"), url: url.to_string(), by: network.to_string(), pages: 0 })
            })
            .collect(),
    }
}

/// The best match of [`parse_covers`].
pub fn parse_cover(kind: Kind, json: &str) -> Option<FoundCover> {
    parse_covers(kind, json).into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        let mut s = Store::open_in_memory().unwrap();
        enable(&mut s).unwrap();
        s
    }

    fn new(title: &str) -> NewEntry {
        NewEntry { title: title.into(), ..NewEntry::default() }
    }

    #[test]
    fn starting_a_new_one_pauses_the_current_one() {
        let s = store();
        let a = add(&s, Kind::Game, &new("Hades"), "2026-11-01", 1).unwrap().unwrap();
        let b = add(&s, Kind::Game, &new("Outer Wilds"), "2026-11-10", 2).unwrap().unwrap();
        assert_eq!(current(&s, Kind::Game).unwrap().unwrap().id, b);
        let shelf = shelf(&s, Kind::Game).unwrap();
        assert_eq!(shelf.len(), 1);
        assert_eq!((shelf[0].id, shelf[0].status), (a, Status::Paused));
        // Books are separate.
        assert!(current(&s, Kind::Book).unwrap().is_none());
        assert_eq!(add(&s, Kind::Book, &new("  "), "2026-11-10", 3).unwrap(), None);
    }

    #[test]
    fn finish_and_resume() {
        let s = store();
        let a = add(&s, Kind::Book, &NewEntry { total: 300, ..new("Dune") }, "2026-10-01", 1).unwrap().unwrap();
        assert_eq!(step_progress(&s, a, 120).unwrap(), Some(120));
        assert_eq!(step_progress(&s, a, 500).unwrap(), Some(300));
        assert_eq!(step_progress(&s, a, -400).unwrap(), Some(0));
        assert!(finish(&s, a, 7, " great ", "2026-11-02", 2).unwrap());
        let e = get(&s, a).unwrap().unwrap();
        assert_eq!((e.status, e.rating, e.note.as_str(), e.finished_on.as_deref()), (Status::Finished, 5, "great", Some("2026-11-02")));
        assert!(current(&s, Kind::Book).unwrap().is_none());

        let b = add(&s, Kind::Book, &new("Piranesi"), "2026-11-03", 3).unwrap().unwrap();
        assert!(resume(&s, a, "2026-11-18", 4).unwrap());
        let e = get(&s, a).unwrap().unwrap();
        assert_eq!((e.status, e.finished_on, e.started_on.as_deref()), (Status::Current, None, Some("2026-11-18")));
        assert_eq!(get(&s, b).unwrap().unwrap().status, Status::Paused);
    }

    #[test]
    fn shelf_is_most_recent_first() {
        let s = store();
        let done = |t: &str| NewEntry { finished: true, ..new(t) };
        add(&s, Kind::Game, &done("Old"), "2025-01-01", 1).unwrap();
        add(&s, Kind::Game, &done("New"), "2026-06-01", 2).unwrap();
        let titles: Vec<String> = shelf(&s, Kind::Game).unwrap().into_iter().map(|e| e.title).collect();
        assert_eq!(titles, ["New", "Old"]);
    }

    #[test]
    fn chapters_and_notes() {
        let s = store();
        let e = add(&s, Kind::Game, &new("Elden Ring"), "2026-11-01", 1).unwrap().unwrap();
        let c1 = add_chapter(&s, e, "  ").unwrap().unwrap();
        let c2 = add_chapter(&s, e, "Limgrave").unwrap().unwrap();
        assert_eq!(add_chapter(&s, 999, "x").unwrap(), None);
        assert_eq!(add_note(&s, c2, " ", "2026-11-02", 2).unwrap(), None);
        add_note(&s, c2, "Beat Margit.", "2026-11-02", 2).unwrap();
        add_note(&s, c2, "Found the Roundtable.", "2026-11-03", 3).unwrap();
        let ch = chapters(&s, e).unwrap();
        assert_eq!(ch.iter().map(|c| (c.title.as_str(), c.notes)).collect::<Vec<_>>(), [("Chapter 1", 0), ("Limgrave", 2)]);
        assert_eq!(notes(&s, c2).unwrap()[0].text, "Beat Margit.");
        assert!(rename_chapter(&s, c1, "Prologue").unwrap());
        assert!(remove(&s, e).unwrap());
        assert!(chapters(&s, e).unwrap().is_empty());
        assert!(notes(&s, c2).unwrap().is_empty());
    }

    #[test]
    fn cover_search() {
        assert_eq!(
            cover_search_url(Kind::Game, "Elden Ring: Nightreign"),
            "https://store.steampowered.com/api/storesearch/?term=Elden+Ring%3A+Nightreign&cc=us&l=english"
        );
        let steam = r#"{"total":2,"items":[{"type":"app","name":"ELDEN RING","id":1245620},{"type":"app","name":"ELDEN RING Official Soundtrack","id":1},{"type":"app","name":"ELDEN RING NIGHTREIGN","id":2622380}]}"#;
        assert_eq!(
            parse_cover(Kind::Game, steam).unwrap().url,
            "https://cdn.cloudflare.steamstatic.com/steam/apps/1245620/library_600x900.jpg"
        );
        let names: Vec<String> = parse_covers(Kind::Game, steam).into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["ELDEN RING", "ELDEN RING NIGHTREIGN"]);
        let ol = r#"{"docs":[{"title":"Dune"},{"title":"Dune","author_name":["Frank Herbert"],"cover_i":11481354,"number_of_pages_median":612}]}"#;
        assert_eq!(
            parse_cover(Kind::Book, ol),
            Some(FoundCover {
                name: "Dune".into(),
                url: "https://covers.openlibrary.org/b/id/11481354-L.jpg".into(),
                by: "Frank Herbert".into(),
                pages: 612
            })
        );
        assert_eq!(parse_cover(Kind::Book, r#"{"docs":[]}"#), None);
        assert!(parse_covers(Kind::Game, "not json").is_empty());
    }

    #[test]
    fn movie_and_show_covers() {
        assert!(cover_search_url(Kind::Movie, "Dune 2").contains("gsrsearch=Dune+2+hastemplate%3A%22Infobox_film%22"));
        assert_eq!(cover_search_url(Kind::Show, "The Bear"), "https://api.tvmaze.com/search/shows?q=The+Bear");
        // Shaped like Wikipedia's answer (19 Nov 2026): page-id order, rank in `index`, one without a poster.
        let wiki = r#"{"query":{"pages":[
            {"title":"Dune (1984 film)","index":3,"thumbnail":{"source":"https://upload.wikimedia.org/a.jpg"},"description":"American space opera by David Lynch"},
            {"title":"Dune (2021 film)","index":1,"thumbnail":{"source":"https://upload.wikimedia.org/b.jpg"},"description":"Film by Denis Villeneuve"},
            {"title":"Dune: Part Three","index":2,"description":"Upcoming film"}]}}"#;
        let hits = parse_covers(Kind::Movie, wiki);
        let got: Vec<(&str, &str)> = hits.iter().map(|h| (h.name.as_str(), h.by.as_str())).collect();
        assert_eq!(got, [("Dune (2021 film)", "Denis Villeneuve"), ("Dune (1984 film)", "David Lynch")]);
        assert_eq!(hits[0].url, "https://upload.wikimedia.org/b.jpg");
        // TVmaze: the network, else the streaming service; shows without a poster are skipped.
        let maze = r#"[
            {"show":{"name":"Severance","network":null,"webChannel":{"name":"Apple TV"},"image":{"medium":"m.jpg","original":"o.jpg"}}},
            {"show":{"name":"Sev","network":{"name":"BBC One"},"image":null}},
            {"show":{"name":"The Bear","network":{"name":"FX"},"image":{"medium":"bear.jpg"}}}]"#;
        let hits = parse_covers(Kind::Show, maze);
        let got: Vec<(&str, &str, &str)> = hits.iter().map(|h| (h.name.as_str(), h.url.as_str(), h.by.as_str())).collect();
        assert_eq!(got, [("Severance", "m.jpg", "Apple TV"), ("The Bear", "bear.jpg", "FX")]);
    }

    #[test]
    fn shelves_setting() {
        let s = store();
        assert_eq!(shelves(&s), [true, true, false, false]);
        assert!(set_shelf(&s, Kind::Movie, true).unwrap());
        assert!(set_shelf(&s, Kind::Game, false).unwrap());
        assert_eq!(shelves(&s), [false, true, true, false]);
        assert!(set_shelf(&s, Kind::Book, false).unwrap());
        // The last one stays.
        assert!(!set_shelf(&s, Kind::Movie, false).unwrap());
        assert_eq!(shelves(&s), [false, false, true, false]);
        assert_eq!(Kind::from_key("show"), Some(Kind::Show));
        assert_eq!(Kind::from_i64(3), Kind::Show);
        // Movies and shows keep their own current one.
        add(&s, Kind::Movie, &NewEntry { title: "Paprika".into(), ..NewEntry::default() }, "2026-11-19", 1).unwrap();
        add(&s, Kind::Show, &NewEntry { title: "The Bear".into(), ..NewEntry::default() }, "2026-11-19", 2).unwrap();
        assert_eq!(current(&s, Kind::Movie).unwrap().unwrap().title, "Paprika");
        assert_eq!(current(&s, Kind::Show).unwrap().unwrap().kind, Kind::Show);
    }
}
