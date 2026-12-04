//! YouTube search results kept in SQLite (table `ytsearch_cache`), so a repeat search shows at once.
//!
//! Stale-while-revalidate: within `fresh_secs` a cached search is used as it is; after that it is still
//! shown right away while a new request runs in the background and replaces it; past `max_age_secs` it
//! is dropped. Only what a result card shows is stored (no descriptions, thumbnails come from the id).

use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::error::Result;
use crate::store::Store;
use crate::ytdlp::SearchResult;

pub const MODULE: &str = "ytsearch";
const MIGRATIONS: &[&str] = &["CREATE TABLE ytsearch_cache (
    key TEXT PRIMARY KEY,
    fetched_at INTEGER NOT NULL,
    results TEXT NOT NULL,
    ctoken TEXT,
    visitor_data TEXT
);"];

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

    #[test]
    fn freshness_windows() {
        let e = Expiry { fresh_secs: 10, max_age_secs: 100 };
        assert_eq!(e.freshness(0, 10), Some(Freshness::Fresh));
        assert_eq!(e.freshness(0, 11), Some(Freshness::Stale));
        assert_eq!(e.freshness(0, 101), None);
    }
}
