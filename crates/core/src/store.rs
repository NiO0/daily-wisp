//! SQLite store with an FTS5 index over items (handover sections 3, 7 and 18.3).
//!
//! Each module owns its tables, prefixed with its id, and versions its own
//! schema in `schema_versions`. The feed core uses the `feed_` prefix.

use std::collections::HashSet;
use std::path::Path;

use rusqlite::{params, params_from_iter, types::Value, Connection, OptionalExtension, Row};

use crate::model::{
    Channel, ChannelSummary, FeedCursor, FeedFilter, FeedPage, Item, ItemKind, Platform,
    PollState, StoredItem,
};
use crate::import::{FollowedChannel, ImportDiff, ImportedChannel};
use crate::{Error, Result};

const FEED_MODULE: &str = "feed";
const SETTINGS_MODULE: &str = "settings";

// App-wide key/value settings (handover 18: settings live in the core, modules read their own keys).
const SETTINGS_MIGRATIONS: &[&str] = &["CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);"];

const FEED_MIGRATIONS: &[&str] = &[r#"
CREATE TABLE feed_channels (
    id          INTEGER PRIMARY KEY,
    platform    TEXT NOT NULL,
    external_id TEXT NOT NULL,
    name        TEXT NOT NULL,
    added_at    INTEGER NOT NULL,
    UNIQUE (platform, external_id)
);

CREATE TABLE feed_items (
    id            INTEGER PRIMARY KEY,
    platform      TEXT NOT NULL,
    external_id   TEXT NOT NULL,
    channel_id    TEXT NOT NULL,
    channel_name  TEXT NOT NULL,
    title         TEXT NOT NULL,
    description   TEXT NOT NULL DEFAULT '',
    published_at  INTEGER NOT NULL,
    kind          TEXT NOT NULL,
    url           TEXT NOT NULL,
    thumbnail_url TEXT,
    duration_secs INTEGER,
    seen          INTEGER NOT NULL DEFAULT 0,
    fetched_at    INTEGER NOT NULL,
    UNIQUE (platform, external_id)
);
CREATE INDEX feed_items_by_time ON feed_items (platform, published_at DESC, id DESC);
CREATE INDEX feed_items_by_channel ON feed_items (platform, channel_id, published_at DESC);

-- Conditional GET and backoff state per channel (handover section 8).
CREATE TABLE feed_poll_state (
    platform      TEXT NOT NULL,
    channel_id    TEXT NOT NULL,
    etag          TEXT,
    last_modified TEXT,
    last_checked  INTEGER,
    fail_count    INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (platform, channel_id)
);

CREATE VIRTUAL TABLE feed_items_fts USING fts5 (
    title, channel_name, description,
    content = 'feed_items', content_rowid = 'id'
);
CREATE TRIGGER feed_items_ai AFTER INSERT ON feed_items BEGIN
    INSERT INTO feed_items_fts (rowid, title, channel_name, description)
    VALUES (new.id, new.title, new.channel_name, new.description);
END;
CREATE TRIGGER feed_items_ad AFTER DELETE ON feed_items BEGIN
    INSERT INTO feed_items_fts (feed_items_fts, rowid, title, channel_name, description)
    VALUES ('delete', old.id, old.title, old.channel_name, old.description);
END;
CREATE TRIGGER feed_items_au AFTER UPDATE OF title, channel_name, description ON feed_items BEGIN
    INSERT INTO feed_items_fts (feed_items_fts, rowid, title, channel_name, description)
    VALUES ('delete', old.id, old.title, old.channel_name, old.description);
    INSERT INTO feed_items_fts (rowid, title, channel_name, description)
    VALUES (new.id, new.title, new.channel_name, new.description);
END;
"#,
    // 2: next due time, so the scheduler can sleep until the earliest one.
    r#"
ALTER TABLE feed_poll_state ADD COLUMN next_due INTEGER NOT NULL DEFAULT 0;
CREATE INDEX feed_poll_state_by_due ON feed_poll_state (platform, next_due);
"#,
    // 3: how a channel was followed, so a re-import never removes hand-added ones unasked (handover 22.1).
    "ALTER TABLE feed_channels ADD COLUMN source TEXT NOT NULL DEFAULT 'manual';",
    // 4: channel avatar (logo) image URL, fetched once from the channel page; NULL until then.
    "ALTER TABLE feed_channels ADD COLUMN avatar_url TEXT;",
];

const ITEM_COLUMNS: &str = "i.id, i.platform, i.external_id, i.channel_id, i.channel_name, \
    i.title, i.description, i.published_at, i.kind, i.url, i.thumbnail_url, \
    i.duration_secs, i.seen, i.fetched_at";

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        // The app polls on a background connection while the UI reads; wait briefly for its write lock.
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        // Small page cache keeps idle RAM low (handover section 17).
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA cache_size = -2000;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS schema_versions (
                 module  TEXT PRIMARY KEY,
                 version INTEGER NOT NULL
             );",
        )?;
        migrate(&mut conn, FEED_MODULE, FEED_MIGRATIONS)?;
        migrate(&mut conn, SETTINGS_MODULE, SETTINGS_MIGRATIONS)?;
        Ok(Store { conn })
    }

    /// Runs a module's pending migrations. Modules call this once when enabled.
    pub fn migrate_module(&mut self, module: &str, steps: &[&str]) -> Result<()> {
        migrate(&mut self.conn, module, steps)
    }

    /// The shared connection, for modules to query their own tables (handover 18.3: never another module's).
    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    pub fn upsert_channel(&self, channel: &Channel, now: i64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO feed_channels (platform, external_id, name, added_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (platform, external_id) DO UPDATE SET name = excluded.name",
            params![channel.platform.as_str(), channel.external_id, channel.name, now],
        )?;
        Ok(())
    }

    /// Updates the display name of a followed channel. Does nothing for a
    /// channel that is not followed, so a late poll cannot re-add it.
    pub fn rename_channel(&self, platform: Platform, external_id: &str, name: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE feed_channels SET name = ?3 WHERE platform = ?1 AND external_id = ?2",
            params![platform.as_str(), external_id, name],
        )?;
        Ok(())
    }

    /// Saves a followed channel's avatar image URL. Does nothing for a channel that is not followed.
    pub fn set_channel_avatar(&self, platform: Platform, external_id: &str, url: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE feed_channels SET avatar_url = ?3 WHERE platform = ?1 AND external_id = ?2",
            params![platform.as_str(), external_id, url],
        )?;
        Ok(())
    }

    /// Ids of followed channels that have no avatar URL yet, for the background avatar fetch.
    pub fn channels_missing_avatar(&self, platform: Platform) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT external_id FROM feed_channels
             WHERE platform = ?1 AND avatar_url IS NULL ORDER BY name COLLATE NOCASE",
        )?;
        let rows = stmt.query_map(params![platform.as_str()], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Removes the channel from follows. Its items stay for local search history.
    pub fn remove_channel(&self, platform: Platform, external_id: &str) -> Result<bool> {
        let n = self.conn.execute(
            "DELETE FROM feed_channels WHERE platform = ?1 AND external_id = ?2",
            params![platform.as_str(), external_id],
        )?;
        Ok(n > 0)
    }

    /// Channels for the filter panel, with unseen counts and last upload time.
    pub fn list_channels(&self, platform: Platform) -> Result<Vec<ChannelSummary>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT c.external_id, c.name,
                    COALESCE(SUM(i.seen = 0), 0), MAX(i.published_at), c.avatar_url
             FROM feed_channels c
             LEFT JOIN feed_items i
                    ON i.platform = c.platform AND i.channel_id = c.external_id
             WHERE c.platform = ?1
             GROUP BY c.id
             ORDER BY c.name COLLATE NOCASE",
        )?;
        let rows = stmt.query_map(params![platform.as_str()], |r| {
            Ok(ChannelSummary {
                channel: Channel {
                    platform,
                    external_id: r.get(0)?,
                    name: r.get(1)?,
                },
                unseen: r.get(2)?,
                last_upload: r.get(3)?,
                avatar_url: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Inserts new items and refreshes metadata of known ones, keeping their
    /// seen flag. Returns how many items were new.
    pub fn upsert_items(&mut self, items: &[Item]) -> Result<usize> {
        let tx = self.conn.transaction()?;
        let mut new = 0;
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO feed_items (platform, external_id, channel_id, channel_name,
                     title, description, published_at, kind, url, thumbnail_url,
                     duration_secs, seen, fetched_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                 ON CONFLICT (platform, external_id) DO NOTHING",
            )?;
            let mut update = tx.prepare_cached(
                // The yt-dlp fallback has no descriptions and dates rounded to midnight UTC: neither replaces what
                // the RSS feed stored, and a precise RSS date replaces a rounded one.
                "UPDATE feed_items SET channel_name = ?3, title = ?4,
                     description = CASE WHEN ?5 = '' THEN description ELSE ?5 END,
                     kind = ?6, thumbnail_url = COALESCE(?7, thumbnail_url),
                     duration_secs = COALESCE(?8, duration_secs), fetched_at = ?9,
                     published_at = CASE WHEN ?10 % 86400 = 0 THEN published_at ELSE ?10 END
                 WHERE platform = ?1 AND external_id = ?2",
            )?;
            for it in items {
                let inserted = insert.execute(params![
                    it.platform.as_str(),
                    it.external_id,
                    it.channel_id,
                    it.channel_name,
                    it.title,
                    it.description,
                    it.published_at,
                    it.kind.as_str(),
                    it.url,
                    it.thumbnail_url,
                    it.duration_secs,
                    it.seen,
                    it.fetched_at,
                ])?;
                if inserted == 1 {
                    new += 1;
                } else {
                    update.execute(params![
                        it.platform.as_str(),
                        it.external_id,
                        it.channel_name,
                        it.title,
                        it.description,
                        it.kind.as_str(),
                        it.thumbnail_url,
                        it.duration_secs,
                        it.fetched_at,
                        it.published_at,
                    ])?;
                }
            }
        }
        tx.commit()?;
        Ok(new)
    }

    /// Chronological feed of followed channels, newest first, paged with a keyset cursor. A removed channel's
    /// videos stay stored (local search) but leave the feed.
    pub fn get_feed(
        &self,
        platform: Platform,
        filter: &FeedFilter,
        cursor: Option<FeedCursor>,
        limit: u32,
    ) -> Result<FeedPage> {
        self.get_feed_of(&[platform], filter, cursor, limit)
    }

    /// [`Self::get_feed`] over several platforms in one timeline (the YouTube page also shows RSS channels).
    pub fn get_feed_of(
        &self,
        platforms: &[Platform],
        filter: &FeedFilter,
        cursor: Option<FeedCursor>,
        limit: u32,
    ) -> Result<FeedPage> {
        let marks = vec!["?"; platforms.len().max(1)].join(", ");
        let mut sql = format!(
            "SELECT {ITEM_COLUMNS} FROM feed_items i WHERE i.platform IN ({marks})
             AND EXISTS (SELECT 1 FROM feed_channels c WHERE c.platform = i.platform AND c.external_id = i.channel_id)"
        );
        let mut args: Vec<Value> = platforms.iter().map(|p| p.as_str().to_owned().into()).collect();
        if args.is_empty() {
            args.push(Value::Null);
        }
        if let Some(ch) = &filter.channel_id {
            sql.push_str(" AND i.channel_id = ?");
            args.push(ch.clone().into());
        }
        if filter.unseen_only {
            sql.push_str(" AND i.seen = 0");
        }
        if filter.live_only {
            sql.push_str(" AND i.kind = 'live'");
        }
        if filter.hide_shorts {
            sql.push_str(" AND i.kind <> 'short'");
        }
        if let Some(c) = cursor {
            sql.push_str(" AND (i.published_at, i.id) < (?, ?)");
            args.push(c.published_at.into());
            args.push(c.id.into());
        }
        sql.push_str(" ORDER BY i.published_at DESC, i.id DESC LIMIT ?");
        args.push(i64::from(limit).into());

        let mut stmt = self.conn.prepare_cached(&sql)?;
        let items = stmt
            .query_map(params_from_iter(args), stored_item_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let next = (items.len() == limit as usize).then(|| {
            let last = items.last().expect("limit > 0");
            FeedCursor {
                published_at: last.item.published_at,
                id: last.id,
            }
        });
        Ok(FeedPage { items, next })
    }

    /// Full-text search over title, channel and description, best match first.
    pub fn search_local(&self, query: &str, limit: u32) -> Result<Vec<StoredItem>> {
        let Some(fts) = fts_query(query) else {
            return Ok(Vec::new());
        };
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {ITEM_COLUMNS}
             FROM feed_items_fts f JOIN feed_items i ON i.id = f.rowid
             WHERE feed_items_fts MATCH ?1
             ORDER BY f.rank LIMIT ?2"
        ))?;
        let items = stmt
            .query_map(params![fts, limit], stored_item_from_row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(items)
    }

    pub fn mark_seen(&self, item_id: i64, seen: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE feed_items SET seen = ?2 WHERE id = ?1",
            params![item_id, seen],
        )?;
        Ok(())
    }

    pub fn get_item(&self, item_id: i64) -> Result<Option<StoredItem>> {
        let mut stmt = self
            .conn
            .prepare_cached(&format!("SELECT {ITEM_COLUMNS} FROM feed_items i WHERE i.id = ?1"))?;
        Ok(stmt.query_row(params![item_id], stored_item_from_row).optional()?)
    }
}

/// Poll state (handover section 8).
impl Store {
    /// Followed channels whose last check failed and that have no videos stored yet: "not loaded yet",
    /// as opposed to "nothing new".
    pub fn unloaded_channels(&self, platform: Platform) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT c.external_id FROM feed_channels c
             JOIN feed_poll_state p ON p.platform = c.platform AND p.channel_id = c.external_id
             WHERE c.platform = ?1 AND p.fail_count > 0
               AND NOT EXISTS (SELECT 1 FROM feed_items i WHERE i.platform = c.platform AND i.channel_id = c.external_id)",
        )?;
        let rows = stmt.query_map(params![platform.as_str()], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn poll_state(&self, platform: Platform, channel_id: &str) -> Result<Option<PollState>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT etag, last_modified, last_checked, fail_count, next_due
             FROM feed_poll_state WHERE platform = ?1 AND channel_id = ?2",
        )?;
        let state = stmt
            .query_row(params![platform.as_str(), channel_id], |r| {
                Ok(PollState {
                    etag: r.get(0)?,
                    last_modified: r.get(1)?,
                    last_checked: r.get(2)?,
                    fail_count: r.get(3)?,
                    next_due: r.get(4)?,
                })
            })
            .optional()?;
        Ok(state)
    }

    pub fn save_poll_state(&self, platform: Platform, channel_id: &str, s: &PollState) -> Result<()> {
        self.conn.execute(
            "INSERT INTO feed_poll_state
                 (platform, channel_id, etag, last_modified, last_checked, fail_count, next_due)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (platform, channel_id) DO UPDATE SET
                 etag = excluded.etag, last_modified = excluded.last_modified,
                 last_checked = excluded.last_checked, fail_count = excluded.fail_count,
                 next_due = excluded.next_due",
            params![
                platform.as_str(),
                channel_id,
                s.etag,
                s.last_modified,
                s.last_checked,
                s.fail_count,
                s.next_due
            ],
        )?;
        Ok(())
    }

    /// Followed channels due for a check, most overdue first. Channels never
    /// checked count as due now.
    pub fn due_channels(&self, platform: Platform, now: i64, limit: u32) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT c.external_id FROM feed_channels c
             LEFT JOIN feed_poll_state p
                    ON p.platform = c.platform AND p.channel_id = c.external_id
             WHERE c.platform = ?1 AND COALESCE(p.next_due, 0) <= ?2
             ORDER BY COALESCE(p.next_due, 0), c.id
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![platform.as_str(), now, limit], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Earliest `next_due` among followed channels, so the scheduler can sleep
    /// until then instead of polling (handover 8: idle = no spinning threads).
    pub fn next_due(&self, platform: Platform) -> Result<Option<i64>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT MIN(COALESCE(p.next_due, 0)) FROM feed_channels c
             LEFT JOIN feed_poll_state p
                    ON p.platform = c.platform AND p.channel_id = c.external_id
             WHERE c.platform = ?1",
        )?;
        Ok(stmt.query_row(params![platform.as_str()], |r| r.get(0))?)
    }

    /// Most recent check of any followed channel, for the feed's "Updated 4 min ago".
    pub fn last_checked(&self, platform: Platform) -> Result<Option<i64>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT MAX(p.last_checked) FROM feed_channels c
             JOIN feed_poll_state p ON p.platform = c.platform AND p.channel_id = c.external_id
             WHERE c.platform = ?1",
        )?;
        Ok(stmt.query_row(params![platform.as_str()], |r| r.get(0))?)
    }

    /// Newest upload time for a channel, used to pick its polling interval.
    /// Compares an imported list with the followed channels (handover 11: `preview_import_diff`).
    pub fn preview_import_diff(&self, platform: Platform, imported: &[ImportedChannel]) -> Result<ImportDiff> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT external_id, name, source = 'manual' FROM feed_channels
             WHERE platform = ?1 ORDER BY name COLLATE NOCASE",
        )?;
        let followed = stmt
            .query_map(params![platform.as_str()], |r| {
                Ok(FollowedChannel { external_id: r.get(0)?, name: r.get(1)?, manual: r.get(2)? })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let in_file: HashSet<&str> = imported.iter().map(|c| c.external_id.as_str()).collect();
        let known: HashSet<&str> = followed.iter().map(|c| c.external_id.as_str()).collect();
        let new = imported.iter().filter(|c| !known.contains(c.external_id.as_str())).cloned().collect();
        let (unchanged, removed) = followed.iter().cloned().partition(|c| in_file.contains(c.external_id.as_str()));
        Ok(ImportDiff { new, removed, unchanged })
    }

    /// Applies what the user confirmed in the preview, in one transaction: follows `add` (marked as
    /// imported) and unfollows `remove`. Channels without a name show their id until the first poll.
    pub fn apply_import(
        &self,
        platform: Platform,
        add: &[ImportedChannel],
        remove: &[String],
        now: i64,
    ) -> Result<()> {
        // Unchecked: &self, like the other writes (the app shares one Store), and nothing else is mid-transaction.
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO feed_channels (platform, external_id, name, added_at, source)
                 VALUES (?1, ?2, ?3, ?4, 'import') ON CONFLICT (platform, external_id) DO NOTHING",
            )?;
            for c in add {
                let name = if c.name.is_empty() { &c.external_id } else { &c.name };
                insert.execute(params![platform.as_str(), c.external_id, name, now])?;
            }
            let mut delete =
                tx.prepare_cached("DELETE FROM feed_channels WHERE platform = ?1 AND external_id = ?2")?;
            for id in remove {
                delete.execute(params![platform.as_str(), id])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Followed channels with how they were added: true for by hand ("Find channels"), false for an import
    /// or a follow sync.
    pub fn channel_sources(&self, platform: Platform) -> Result<Vec<(String, bool)>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT external_id, source = 'manual' FROM feed_channels WHERE platform = ?1")?;
        let rows = stmt.query_map(params![platform.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        let mut stmt = self.conn.prepare_cached("SELECT value FROM settings WHERE key = ?1")?;
        Ok(stmt.query_row(params![key], |r| r.get(0)).optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn last_upload(&self, platform: Platform, channel_id: &str) -> Result<Option<i64>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT MAX(published_at) FROM feed_items WHERE platform = ?1 AND channel_id = ?2",
        )?;
        Ok(stmt.query_row(params![platform.as_str(), channel_id], |r| r.get(0))?)
    }
}

fn migrate(conn: &mut Connection, module: &str, steps: &[&str]) -> Result<()> {
    let current: i64 = conn
        .query_row(
            "SELECT version FROM schema_versions WHERE module = ?1",
            params![module],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);
    for (i, sql) in steps.iter().enumerate().skip(current as usize) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.execute(
            "INSERT INTO schema_versions (module, version) VALUES (?1, ?2)
             ON CONFLICT (module) DO UPDATE SET version = excluded.version",
            params![module, (i + 1) as i64],
        )?;
        tx.commit()?;
    }
    Ok(())
}

/// Turns free text into a safe FTS5 query: every word must match, the last
/// one as a prefix so results appear while typing.
pub(crate) fn fts_query(input: &str) -> Option<String> {
    let words: Vec<_> = input.split_whitespace().collect();
    let last = words.len().checked_sub(1)?;
    let terms: Vec<String> = words
        .iter()
        .enumerate()
        .map(|(i, w)| {
            let quoted = format!("\"{}\"", w.replace('"', "\"\""));
            if i == last {
                quoted + "*"
            } else {
                quoted
            }
        })
        .collect();
    Some(terms.join(" "))
}

fn stored_item_from_row(r: &Row<'_>) -> rusqlite::Result<StoredItem> {
    let platform: String = r.get(1)?;
    let kind: String = r.get(8)?;
    Ok(StoredItem {
        id: r.get(0)?,
        item: Item {
            platform: Platform::parse(&platform).ok_or_else(|| bad_value(1, &platform))?,
            external_id: r.get(2)?,
            channel_id: r.get(3)?,
            channel_name: r.get(4)?,
            title: r.get(5)?,
            description: r.get(6)?,
            published_at: r.get(7)?,
            kind: ItemKind::parse(&kind).ok_or_else(|| bad_value(8, &kind))?,
            url: r.get(9)?,
            thumbnail_url: r.get(10)?,
            duration_secs: r.get(11)?,
            seen: r.get(12)?,
            fetched_at: r.get(13)?,
        },
    })
}

fn bad_value(col: usize, value: &str) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        col,
        rusqlite::types::Type::Text,
        Box::new(Error::Feed(format!("unknown value {value:?}"))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, channel: &str, title: &str, published_at: i64) -> Item {
        Item {
            platform: Platform::YouTube,
            external_id: id.into(),
            channel_id: channel.into(),
            channel_name: format!("{channel} name"),
            title: title.into(),
            description: String::new(),
            published_at,
            kind: ItemKind::Upload,
            url: format!("https://www.youtube.com/watch?v={id}"),
            thumbnail_url: None,
            duration_secs: None,
            seen: false,
            fetched_at: 0,
        }
    }

    fn channel(id: &str, name: &str) -> Channel {
        Channel {
            platform: Platform::YouTube,
            external_id: id.into(),
            name: name.into(),
        }
    }

    fn follow(s: &Store, ids: &[&str]) {
        for id in ids {
            s.upsert_channel(&channel(id, id), 0).unwrap();
        }
    }

    #[test]
    fn upsert_counts_only_new_items_and_keeps_seen() {
        let mut s = Store::open_in_memory().unwrap();
        follow(&s, &["UC1"]);
        assert_eq!(s.upsert_items(&[item("a", "UC1", "One", 10)]).unwrap(), 1);
        let id = s.get_feed(Platform::YouTube, &FeedFilter::default(), None, 10).unwrap().items[0].id;
        s.mark_seen(id, true).unwrap();

        let renamed = item("a", "UC1", "One (edited)", 10);
        assert_eq!(s.upsert_items(&[renamed, item("b", "UC1", "Two", 20)]).unwrap(), 1);

        let a = s.get_item(id).unwrap().unwrap();
        assert_eq!(a.item.title, "One (edited)");
        assert!(a.item.seen);
    }

    #[test]
    fn feed_is_newest_first_and_pages_without_gaps() {
        let mut s = Store::open_in_memory().unwrap();
        follow(&s, &["UC1"]);
        let items: Vec<_> = (0..5).map(|n| item(&format!("v{n}"), "UC1", "t", n)).collect();
        s.upsert_items(&items).unwrap();

        let f = FeedFilter::default();
        let p1 = s.get_feed(Platform::YouTube, &f, None, 2).unwrap();
        let p2 = s.get_feed(Platform::YouTube, &f, p1.next, 2).unwrap();
        let p3 = s.get_feed(Platform::YouTube, &f, p2.next, 2).unwrap();
        let ids: Vec<_> = [p1.items, p2.items, p3.items]
            .concat()
            .into_iter()
            .map(|i| i.item.external_id)
            .collect();
        assert_eq!(ids, ["v4", "v3", "v2", "v1", "v0"]);
        assert!(p3.next.is_none());
    }

    #[test]
    fn filters_apply() {
        let mut s = Store::open_in_memory().unwrap();
        follow(&s, &["UC1", "UC2"]);
        let mut short = item("s", "UC2", "Short", 30);
        short.kind = ItemKind::Short;
        s.upsert_items(&[item("a", "UC1", "A", 10), item("b", "UC2", "B", 20), short])
            .unwrap();

        let by_channel = FeedFilter { channel_id: Some("UC2".into()), hide_shorts: true, ..Default::default() };
        let page = s.get_feed(Platform::YouTube, &by_channel, None, 10).unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].item.external_id, "b");
    }

    #[test]
    fn removed_channels_leave_the_feed_but_stay_searchable() {
        let mut s = Store::open_in_memory().unwrap();
        follow(&s, &["UC1", "UC2"]);
        s.upsert_items(&[item("a", "UC1", "Kept", 10), item("b", "UC2", "Gone", 20)]).unwrap();
        assert!(s.remove_channel(Platform::YouTube, "UC2").unwrap());
        assert!(!s.remove_channel(Platform::YouTube, "UC2").unwrap());

        let page = s.get_feed(Platform::YouTube, &FeedFilter::default(), None, 10).unwrap();
        let ids: Vec<_> = page.items.iter().map(|i| i.item.external_id.as_str()).collect();
        assert_eq!(ids, ["a"]);
        assert_eq!(s.search_local("gone", 10).unwrap().len(), 1);
    }

    #[test]
    fn channel_summaries_count_unseen() {
        let mut s = Store::open_in_memory().unwrap();
        s.upsert_channel(&channel("UC1", "beta"), 0).unwrap();
        s.upsert_channel(&channel("UC2", "Alpha"), 0).unwrap();
        s.upsert_items(&[item("a", "UC1", "A", 10), item("b", "UC1", "B", 20)]).unwrap();
        let first = s.get_feed(Platform::YouTube, &FeedFilter::default(), None, 1).unwrap();
        s.mark_seen(first.items[0].id, true).unwrap();

        let list = s.list_channels(Platform::YouTube).unwrap();
        assert_eq!(list[0].channel.name, "Alpha");
        assert_eq!((list[0].unseen, list[0].last_upload), (0, None));
        assert_eq!((list[1].unseen, list[1].last_upload), (1, Some(20)));
    }

    #[test]
    fn search_matches_prefix_and_tracks_edits() {
        let mut s = Store::open_in_memory().unwrap();
        s.upsert_items(&[item("a", "UC1", "Rust async deep dive", 10), item("b", "UC1", "Cooking", 20)])
            .unwrap();
        assert_eq!(s.search_local("rust asy", 10).unwrap().len(), 1);
        assert!(s.search_local("   ", 10).unwrap().is_empty());
        assert!(s.search_local("quote\" OR", 10).unwrap().is_empty());

        s.upsert_items(&[item("a", "UC1", "Gardening", 10)]).unwrap();
        assert!(s.search_local("rust", 10).unwrap().is_empty());
        assert_eq!(s.search_local("garden", 10).unwrap().len(), 1);
    }

    #[test]
    fn last_checked_ignores_unfollowed_channels() {
        let s = Store::open_in_memory().unwrap();
        assert_eq!(s.last_checked(Platform::YouTube).unwrap(), None);
        s.upsert_channel(&channel("UC1", "a"), 0).unwrap();
        let at = |t| PollState { last_checked: Some(t), ..PollState::default() };
        s.save_poll_state(Platform::YouTube, "UC1", &at(100)).unwrap();
        s.save_poll_state(Platform::YouTube, "UC9", &at(900)).unwrap();
        assert_eq!(s.last_checked(Platform::YouTube).unwrap(), Some(100));
    }

    #[test]
    fn migrations_are_idempotent() {
        let dir = std::env::temp_dir().join(format!("mfc-test-{}.db", std::process::id()));
        drop(Store::open(&dir).unwrap());
        drop(Store::open(&dir).unwrap());
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{ext}", dir.display()));
        }
    }

    #[test]
    fn settings_round_trip() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(store.setting("renderer").unwrap(), None);
        store.set_setting("renderer", "software").unwrap();
        store.set_setting("renderer", "gpu").unwrap();
        assert_eq!(store.setting("renderer").unwrap().as_deref(), Some("gpu"));
    }

    #[test]
    fn reimport_previews_a_merge_and_keeps_hand_added_channels_marked() {
        let s = Store::open_in_memory().unwrap();
        let imp = |id: &str, name: &str| ImportedChannel { external_id: id.into(), name: name.into() };
        s.apply_import(Platform::YouTube, &[imp("UC1", "One"), imp("UC2", "")], &[], 0).unwrap();
        s.upsert_channel(&channel("UC9", "Hand added"), 0).unwrap();

        let diff = s.preview_import_diff(Platform::YouTube, &[imp("UC2", "Two"), imp("UC3", "Three")]).unwrap();
        assert_eq!(diff.new, [imp("UC3", "Three")]);
        let removed: Vec<_> = diff.removed.iter().map(|c| (c.external_id.as_str(), c.manual)).collect();
        assert_eq!(removed, [("UC9", true), ("UC1", false)]);
        // A nameless channel shows its id until the first poll renames it.
        assert_eq!(diff.unchanged[0].name, "UC2");

        let mut sources = s.channel_sources(Platform::YouTube).unwrap();
        sources.sort();
        assert_eq!(sources, [("UC1".to_string(), false), ("UC2".to_string(), false), ("UC9".to_string(), true)]);

        s.apply_import(Platform::YouTube, &diff.new, &["UC1".into()], 0).unwrap();
        let ids: Vec<_> = s.list_channels(Platform::YouTube).unwrap().into_iter().map(|c| c.channel.external_id).collect();
        assert_eq!(ids, ["UC9", "UC3", "UC2"]);
    }
}
