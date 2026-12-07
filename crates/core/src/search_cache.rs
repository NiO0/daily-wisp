//! YouTube search results kept in SQLite, in two ways:
//!
//! - **Per search** (table `ytsearch_cache`), so a repeat search shows at once. Stale-while-revalidate:
//!   within `fresh_secs` a cached search is used as it is; after that it is still shown right away while a
//!   new request runs in the background and replaces it; past `max_age_secs` it is dropped.
//! - **Per video** (table `ytsearch_videos`, full-text index `ytsearch_videos_fts`), so the search pill can
//!   show matches while you type, before YouTube is asked. Every result card the app received goes in, and
//!   the followed channels' YouTube videos join through a trigger on the feed's `feed_items` (the feed is
//!   the core, so this module may depend on it). Capped at [`MAX_VIDEOS`], the ones seen longest ago go
//!   first. Nothing is fetched just to fill it.
//!
//! Only what a result card shows is stored (no descriptions, thumbnails come from the id).

use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::error::Result;
use crate::store::{fts_query, Store};
use crate::ytdlp::SearchResult;

pub const MODULE: &str = "ytsearch";
const MIGRATIONS: &[&str] = &[
    "CREATE TABLE ytsearch_cache (
    key TEXT PRIMARY KEY,
    fetched_at INTEGER NOT NULL,
    results TEXT NOT NULL,
    ctoken TEXT,
    visitor_data TEXT
);",
    // 2: videos for searching as you type. `prefix` keeps a short last word fast ("rust tu"); `seen_at` is
    // when the video last came in, for the cap.
    r#"
CREATE TABLE ytsearch_videos (
    id         INTEGER PRIMARY KEY,
    video_id   TEXT NOT NULL UNIQUE,
    title      TEXT NOT NULL,
    channel    TEXT NOT NULL,
    channel_id TEXT NOT NULL,
    duration   INTEGER,
    views      INTEGER,
    live       INTEGER NOT NULL DEFAULT 0,
    seen_at    INTEGER NOT NULL
);
CREATE INDEX ytsearch_videos_by_seen ON ytsearch_videos (seen_at);
CREATE VIRTUAL TABLE ytsearch_videos_fts USING fts5 (
    title, channel,
    content = 'ytsearch_videos', content_rowid = 'id',
    tokenize = 'unicode61 remove_diacritics 2',
    prefix = '1 2 3'
);
CREATE TRIGGER ytsearch_videos_ai AFTER INSERT ON ytsearch_videos BEGIN
    INSERT INTO ytsearch_videos_fts (rowid, title, channel) VALUES (new.id, new.title, new.channel);
END;
CREATE TRIGGER ytsearch_videos_ad AFTER DELETE ON ytsearch_videos BEGIN
    INSERT INTO ytsearch_videos_fts (ytsearch_videos_fts, rowid, title, channel)
    VALUES ('delete', old.id, old.title, old.channel);
END;
CREATE TRIGGER ytsearch_videos_au AFTER UPDATE OF title, channel ON ytsearch_videos
WHEN old.title IS NOT new.title OR old.channel IS NOT new.channel BEGIN
    INSERT INTO ytsearch_videos_fts (ytsearch_videos_fts, rowid, title, channel)
    VALUES ('delete', old.id, old.title, old.channel);
    INSERT INTO ytsearch_videos_fts (rowid, title, channel) VALUES (new.id, new.title, new.channel);
END;
-- New YouTube videos of followed channels, as the feed check stores them (any connection, any thread).
CREATE TRIGGER ytsearch_videos_from_feed AFTER INSERT ON feed_items
WHEN new.platform = 'youtube' AND new.title <> '' BEGIN
    INSERT INTO ytsearch_videos (video_id, title, channel, channel_id, duration, views, live, seen_at)
    VALUES (new.external_id, new.title, new.channel_name, new.channel_id, new.duration_secs, NULL,
            new.kind = 'live', new.fetched_at)
    ON CONFLICT (video_id) DO NOTHING;
END;
-- What the database already holds: the cached searches' cards, then the feed's YouTube videos.
INSERT INTO ytsearch_videos (video_id, title, channel, channel_id, duration, views, live, seen_at)
SELECT json_extract(r.value, '$[0]'), json_extract(r.value, '$[1]'),
       coalesce(json_extract(r.value, '$[2]'), ''), coalesce(json_extract(r.value, '$[3]'), ''),
       json_extract(r.value, '$[4]'), json_extract(r.value, '$[5]'),
       coalesce(json_extract(r.value, '$[6]'), 0), c.fetched_at
FROM ytsearch_cache c
JOIN json_each(CASE WHEN json_valid(c.results) THEN c.results ELSE '[]' END) r
WHERE json_type(r.value, '$[0]') = 'text' AND json_type(r.value, '$[1]') = 'text'
ON CONFLICT (video_id) DO UPDATE SET seen_at = max(seen_at, excluded.seen_at);
INSERT INTO ytsearch_videos (video_id, title, channel, channel_id, duration, views, live, seen_at)
SELECT external_id, title, channel_name, channel_id, duration_secs, NULL, kind = 'live', fetched_at
FROM feed_items WHERE platform = 'youtube' AND title <> ''
ON CONFLICT (video_id) DO NOTHING;
"#,
];

/// Videos kept for searching as you type: about 36 MB at most (measured 7 Dec 2026 with typical titles).
pub const MAX_VIDEOS: usize = 100_000;
/// Matches ranked per search: the newest this many. Ranking all of them took 75-125 ms at 100k videos for
/// a word in half the titles or a one-letter prefix; with the cap 5-9 ms.
const RANKED: i64 = 2_000;

/// Settings keys, in seconds.
pub const FRESH_KEY: &str = "ytsearch_fresh_secs";
pub const MAX_AGE_KEY: &str = "ytsearch_max_age_secs";
/// Defaults: an hour fresh, a week at most.
pub const DEFAULT_FRESH_SECS: i64 = 3600;
pub const DEFAULT_MAX_AGE_SECS: i64 = 7 * 86_400;

/// Where the next page of a search starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    pub ctoken: String,
    pub visitor_data: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Cached {
    pub fetched_at: i64,
    pub results: Vec<SearchResult>,
    pub next: Option<Cursor>,
}

/// How fresh a cached search is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    Fresh,
    /// Show it, but ask YouTube again.
    Stale,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Expiry {
    pub fresh_secs: i64,
    pub max_age_secs: i64,
}

impl Expiry {
    /// From the settings table, falling back to the defaults.
    pub fn from_settings(store: &Store) -> Self {
        let read = |key: &str, default: i64| {
            store.setting(key).ok().flatten().and_then(|v| v.trim().parse::<i64>().ok()).filter(|v| *v >= 0).unwrap_or(default)
        };
        let fresh_secs = read(FRESH_KEY, DEFAULT_FRESH_SECS);
        Expiry { fresh_secs, max_age_secs: read(MAX_AGE_KEY, DEFAULT_MAX_AGE_SECS).max(fresh_secs) }
    }

    pub fn freshness(&self, fetched_at: i64, now: i64) -> Option<Freshness> {
        let age = now.saturating_sub(fetched_at);
        if age <= self.fresh_secs {
            Some(Freshness::Fresh)
        } else if age <= self.max_age_secs {
            Some(Freshness::Stale)
        } else {
            None
        }
    }
}

pub fn enable(store: &mut Store) -> Result<()> {
    store.migrate_module(MODULE, MIGRATIONS)
}

/// The cache key: the query folded (case, spaces) plus the filters' own key.
pub fn key(query: &str, filters_key: &str) -> String {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    format!("{}\u{1f}{filters_key}", words.join(" "))
}

pub fn get(store: &Store, key: &str) -> Result<Option<Cached>> {
    let row = store
        .connection()
        .query_row(
            "SELECT fetched_at, results, ctoken, visitor_data FROM ytsearch_cache WHERE key = ?1",
            params![key],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?)),
        )
        .optional()?;
    Ok(row.map(|(fetched_at, results, ctoken, visitor_data)| Cached {
        fetched_at,
        results: decode(&results),
        next: ctoken.map(|ctoken| Cursor { ctoken, visitor_data }),
    }))
}

/// Stores the first page of a search (later pages are fetched on scroll and not kept).
pub fn put(store: &Store, key: &str, fetched_at: i64, results: &[SearchResult], next: Option<&Cursor>) -> Result<()> {
    store.connection().execute(
        "INSERT INTO ytsearch_cache (key, fetched_at, results, ctoken, visitor_data) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(key) DO UPDATE SET fetched_at = ?2, results = ?3, ctoken = ?4, visitor_data = ?5",
        params![key, fetched_at, encode(results), next.map(|c| &c.ctoken), next.and_then(|c| c.visitor_data.as_ref())],
    )?;
    Ok(())
}

/// Drops searches older than `max_age_secs`.
pub fn prune(store: &Store, now: i64, max_age_secs: i64) -> Result<usize> {
    Ok(store.connection().execute("DELETE FROM ytsearch_cache WHERE fetched_at < ?1", params![now - max_age_secs])?)
}

/// Keeps result cards for searching as you type: new videos are added, known ones take the newer details
/// (a missing channel, length or view count keeps the one stored).
pub fn remember(store: &Store, results: &[SearchResult], now: i64) -> Result<()> {
    let tx = store.connection().unchecked_transaction()?;
    {
        let mut st = tx.prepare_cached(
            "INSERT INTO ytsearch_videos (video_id, title, channel, channel_id, duration, views, live, seen_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT (video_id) DO UPDATE SET
                 title = excluded.title,
                 channel = CASE WHEN excluded.channel = '' THEN channel ELSE excluded.channel END,
                 channel_id = CASE WHEN excluded.channel_id = '' THEN channel_id ELSE excluded.channel_id END,
                 duration = coalesce(excluded.duration, duration),
                 views = coalesce(excluded.views, views),
                 live = excluded.live,
                 seen_at = max(seen_at, excluded.seen_at)",
        )?;
        for r in results.iter().filter(|r| !r.video_id.is_empty() && !r.title.is_empty()) {
            let views = r.views.map(|v| v.min(i64::MAX as u64) as i64);
            st.execute(params![r.video_id, r.title, r.channel, r.channel_id, r.duration_secs, views, r.live, now])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Kept videos matching `query` as it is typed (every word, the last one may be cut short), best match
/// first, at most `limit`. Titles count twice as much as channel names. When more than [`RANKED`] videos
/// match, only the newest of them are ranked.
pub fn search_saved(store: &Store, query: &str, limit: usize) -> Result<Vec<SearchResult>> {
    let Some(fts) = fts_query(query) else { return Ok(Vec::new()) };
    let mut st = store.connection().prepare_cached(
        "WITH m AS MATERIALIZED (
             SELECT rowid AS id, bm25(ytsearch_videos_fts, 2.0, 1.0) AS score
             FROM ytsearch_videos_fts WHERE ytsearch_videos_fts MATCH ?1
             ORDER BY rowid DESC LIMIT ?3
         )
         SELECT v.video_id, v.title, v.channel, v.channel_id, v.duration, v.views, v.live
         FROM m JOIN ytsearch_videos v ON v.id = m.id
         ORDER BY m.score, v.seen_at DESC LIMIT ?2",
    )?;
    let rows = st.query_map(params![fts, limit as i64, RANKED], |r| {
        Ok(SearchResult {
            video_id: r.get(0)?,
            title: r.get(1)?,
            channel: r.get(2)?,
            channel_id: r.get(3)?,
            duration_secs: r.get::<_, Option<i64>>(4)?.and_then(|d| u32::try_from(d).ok()),
            views: r.get::<_, Option<i64>>(5)?.and_then(|v| u64::try_from(v).ok()),
            live: r.get(6)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Drops the videos seen longest ago, so at most `keep` stay. Returns how many went.
pub fn trim_saved(store: &Store, keep: usize) -> Result<usize> {
    Ok(store.connection().execute(
        "DELETE FROM ytsearch_videos WHERE id IN
             (SELECT id FROM ytsearch_videos ORDER BY seen_at DESC, id DESC LIMIT -1 OFFSET ?1)",
        params![keep as i64],
    )?)
}

/// Compact rows: [id, title, channel, channel id, seconds or null, views or null, live].
fn encode(results: &[SearchResult]) -> String {
    let rows: Vec<Value> = results
        .iter()
        .map(|r| json!([r.video_id, r.title, r.channel, r.channel_id, r.duration_secs, r.views, r.live]))
        .collect();
    Value::Array(rows).to_string()
}

fn decode(text: &str) -> Vec<SearchResult> {
    let Ok(Value::Array(rows)) = serde_json::from_str::<Value>(text) else { return Vec::new() };
    rows.iter()
        .filter_map(|row| {
            let s = |i: usize| row.get(i).and_then(Value::as_str).map(str::to_string);
            Some(SearchResult {
                video_id: s(0)?,
                title: s(1).unwrap_or_default(),
                channel: s(2).unwrap_or_default(),
                channel_id: s(3).unwrap_or_default(),
                duration_secs: row.get(4).and_then(Value::as_u64).map(|v| v as u32),
                views: row.get(5).and_then(Value::as_u64),
                live: row.get(6).and_then(Value::as_bool).unwrap_or(false),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Item, ItemKind, Platform};

    fn result(id: &str) -> SearchResult {
        SearchResult {
            video_id: id.into(),
            title: "A \"title\" | x".into(),
            channel: "Ch".into(),
            channel_id: "UC1".into(),
            duration_secs: Some(61),
            views: None,
            live: false,
        }
    }

    #[test]
    fn round_trip_and_replace() {
        let mut store = Store::open_in_memory().unwrap();
        enable(&mut store).unwrap();
        let k = key("  Rust   LANG ", "a");
        assert_eq!(k, key("rust lang", "a"));
        assert_ne!(k, key("rust lang", "b"));
        assert!(get(&store, &k).unwrap().is_none());
        let next = Cursor { ctoken: "tok".into(), visitor_data: Some("vd".into()) };
        put(&store, &k, 100, &[result("a"), result("b")], Some(&next)).unwrap();
        let c = get(&store, &k).unwrap().unwrap();
        assert_eq!(c.results, vec![result("a"), result("b")]);
        assert_eq!(c.next, Some(next));
        put(&store, &k, 200, &[result("c")], None).unwrap();
        let c = get(&store, &k).unwrap().unwrap();
        assert_eq!((c.fetched_at, c.results.len(), c.next), (200, 1, None));
        assert_eq!(prune(&store, 1000, 500).unwrap(), 1);
    }

    fn card(id: &str, title: &str, channel: &str) -> SearchResult {
        SearchResult {
            video_id: id.into(),
            title: title.into(),
            channel: channel.into(),
            channel_id: format!("UC{id}"),
            duration_secs: Some(600),
            views: Some(1234),
            live: false,
        }
    }

    fn ids(found: Vec<SearchResult>) -> Vec<String> {
        found.into_iter().map(|r| r.video_id).collect()
    }

    fn feed_item(platform: Platform, id: &str, title: &str, kind: ItemKind) -> Item {
        Item {
            platform,
            external_id: id.into(),
            channel_id: "UCfeed".into(),
            channel_name: "Feed Channel".into(),
            title: title.into(),
            description: "words only in the description".into(),
            published_at: 50,
            kind,
            url: format!("https://example.com/{id}"),
            thumbnail_url: None,
            duration_secs: None,
            seen: false,
            fetched_at: 60,
        }
    }

    fn fts_ok(store: &Store) {
        store
            .connection()
            .execute("INSERT INTO ytsearch_videos_fts (ytsearch_videos_fts) VALUES ('integrity-check')", [])
            .expect("full-text index matches the rows");
    }

    fn saved_store() -> Store {
        let mut store = Store::open_in_memory().unwrap();
        enable(&mut store).unwrap();
        store
    }

    #[test]
    fn saved_videos_match_as_typed() {
        let store = saved_store();
        let cards = [
            card("a", "Rust tutorial for beginners", "Code Channel"),
            card("b", "Café music to study", "Lofi Place"),
            card("c", "Learn Go in one video", "Code Channel"),
            card("d", "Code review tips", "Other"),
        ];
        remember(&store, &cards, 100).unwrap();
        let find = |q: &str| ids(search_saved(&store, q, 10).unwrap());
        assert_eq!(find("ru"), ["a"]);
        assert_eq!(find("RUST tut"), ["a"]);
        assert_eq!(find("cafe"), ["b"], "accents fold");
        assert_eq!(find("tutorial go"), Vec::<String>::new(), "every word must match");
        assert_eq!(find("  "), Vec::<String>::new());
        // Channel names match too, but a title match ranks first.
        let code = find("code");
        assert_eq!(code.len(), 3);
        assert_eq!(code[0], "d");
        assert_eq!(search_saved(&store, "rust", 10).unwrap()[0], cards[0], "the card comes back whole");
        assert_eq!(search_saved(&store, "code", 1).unwrap().len(), 1, "limit");
        // Typed text never breaks the query syntax.
        for odd in ["\"", "*", "-", "a OR", "NEAR(", "rust -", "c++", "日本", "'", "(", "AND"] {
            assert!(search_saved(&store, odd, 10).is_ok(), "{odd:?}");
        }
        fts_ok(&store);
    }

    #[test]
    fn remembering_again_updates_one_row() {
        let store = saved_store();
        remember(&store, &[card("a", "Old title", "Ch")], 100).unwrap();
        let mut newer = card("a", "New title", "");
        newer.views = None;
        newer.channel_id = String::new();
        remember(&store, &[newer], 200).unwrap();
        assert!(search_saved(&store, "old", 10).unwrap().is_empty());
        let found = search_saved(&store, "new", 10).unwrap();
        assert_eq!(found.len(), 1);
        // Missing details keep the stored ones.
        assert_eq!((found[0].channel.as_str(), found[0].channel_id.as_str(), found[0].views), ("Ch", "UCa", Some(1234)));
        let n: i64 = store.connection().query_row("SELECT count(*) FROM ytsearch_videos", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        // Cards without an id or title are skipped.
        remember(&store, &[card("", "No id", "Ch"), card("z", "", "Ch")], 300).unwrap();
        let n: i64 = store.connection().query_row("SELECT count(*) FROM ytsearch_videos", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        fts_ok(&store);
    }

    #[test]
    fn trim_keeps_the_most_recent() {
        let store = saved_store();
        for (i, id) in ["a", "b", "c", "d", "e"].into_iter().enumerate() {
            remember(&store, &[card(id, &format!("video {id}"), "Ch")], i as i64).unwrap();
        }
        // Seen again: now the most recent.
        remember(&store, &[card("a", "video a", "Ch")], 10).unwrap();
        assert_eq!(trim_saved(&store, 3).unwrap(), 2);
        let mut left = ids(search_saved(&store, "video", 10).unwrap());
        left.sort();
        assert_eq!(left, ["a", "d", "e"]);
        assert_eq!(trim_saved(&store, 3).unwrap(), 0);
        fts_ok(&store);
    }

    #[test]
    fn feed_youtube_videos_join() {
        let mut store = saved_store();
        store
            .upsert_items(&[
                feed_item(Platform::YouTube, "yt1", "Followed channel upload", ItemKind::Upload),
                feed_item(Platform::YouTube, "yt2", "Followed channel stream", ItemKind::Live),
                feed_item(Platform::Rss, "https://odysee.com/x", "Followed channel on Odysee", ItemKind::Upload),
            ])
            .unwrap();
        let found = search_saved(&store, "followed", 10).unwrap();
        let mut got: Vec<(String, bool)> = found.iter().map(|r| (r.video_id.clone(), r.live)).collect();
        got.sort();
        assert_eq!(got, [("yt1".to_string(), false), ("yt2".to_string(), true)]);
        assert_eq!(found[0].channel, "Feed Channel");
        // Descriptions are not searched.
        assert!(search_saved(&store, "description", 10).unwrap().is_empty());
        // A search card for a feed video keeps one row and adds the view count.
        remember(&store, &[card("yt1", "Followed channel upload", "Feed Channel")], 100).unwrap();
        let n: i64 = store.connection().query_row("SELECT count(*) FROM ytsearch_videos", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 2);
        assert_eq!(search_saved(&store, "upload", 10).unwrap()[0].views, Some(1234));
        fts_ok(&store);
    }

    #[test]
    fn upgrade_fills_from_cache_and_feed() {
        let mut store = Store::open_in_memory().unwrap();
        store.migrate_module(MODULE, &MIGRATIONS[..1]).unwrap();
        put(&store, &key("old search", "a"), 500, &[card("a", "Cached result", "Ch"), card("f", "Feed video", "Ch")], None).unwrap();
        store
            .connection()
            .execute("INSERT INTO ytsearch_cache (key, fetched_at, results) VALUES ('broken', 1, 'not json')", [])
            .unwrap();
        store.upsert_items(&[feed_item(Platform::YouTube, "f", "Feed video", ItemKind::Upload)]).unwrap();
        enable(&mut store).unwrap();
        assert_eq!(ids(search_saved(&store, "cached", 10).unwrap()), ["a"]);
        let f = search_saved(&store, "feed video", 10).unwrap();
        // In both: one row, the cached card's details.
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].views, Some(1234));
        fts_ok(&store);
    }

    #[test]
    fn freshness_windows() {
        let e = Expiry { fresh_secs: 10, max_age_secs: 100 };
        assert_eq!(e.freshness(0, 10), Some(Freshness::Fresh));
        assert_eq!(e.freshness(0, 11), Some(Freshness::Stale));
        assert_eq!(e.freshness(0, 101), None);
    }
}
