//! Groceries module (handover sections 15, 18 and 22.1): the to-buy list, grouped by aisle so a trip
//! goes through the shop in one pass, and shown on the home page on grocery day.
//!
//! Owns the `groceries_` tables in the shared SQLite file and nothing else. Clearing checked items
//! hides them instead of deleting them: Undo brings them back, and the history later powers
//! suggestions and past trips. The grocery day lives in the core settings table under
//! [`DAY_SETTING`].

use minimal_feed_core::rusqlite::{params, OptionalExtension, Row};
use minimal_feed_core::{Result, Store};

pub const MODULE: &str = "groceries";

/// Settings key for the grocery day, a weekday number (0 Monday .. 6 Sunday).
pub const DAY_SETTING: &str = "groceries.day";
/// Saturday, as in the mockups.
pub const DEFAULT_DAY: u8 = 5;

/// Aisles in shop order. Items whose aisle is unknown go to "Other", listed last.
pub const AISLES: [&str; 9] =
    ["Produce", "Bakery", "Dairy & eggs", "Meat & fish", "Pantry", "Frozen", "Drinks", "Household", "Other"];
pub const OTHER: &str = "Other";

const MIGRATIONS: &[&str] = &[r#"
CREATE TABLE groceries_items (
    id         INTEGER PRIMARY KEY,
    name       TEXT NOT NULL,
    qty        TEXT NOT NULL DEFAULT '',
    aisle      TEXT NOT NULL,
    note       TEXT NOT NULL DEFAULT '',
    added_at   INTEGER NOT NULL,
    checked_at INTEGER,
    cleared_at INTEGER
);
CREATE INDEX groceries_items_open ON groceries_items (cleared_at, aisle);
CREATE INDEX groceries_items_name ON groceries_items (name COLLATE NOCASE, added_at);
"#, r#"
-- Staples come back on the list on grocery day once their interval has passed since they were
-- last checked off (handover 22.1).
CREATE TABLE groceries_staples (
    id             INTEGER PRIMARY KEY,
    name           TEXT NOT NULL UNIQUE COLLATE NOCASE,
    qty            TEXT NOT NULL DEFAULT '',
    aisle          TEXT NOT NULL,
    interval_days  INTEGER NOT NULL,
    enabled        INTEGER NOT NULL DEFAULT 1,
    last_bought_at INTEGER
);
CREATE INDEX groceries_items_cleared ON groceries_items (cleared_at);
"#];

/// Settings key: the grocery day staples were last put back on (`YYYY-MM-DD`), so it happens once.
pub const REFILLED_SETTING: &str = "groceries.refilled_on";
/// Past trips and suggestions use this much history; older cleared items are deleted.
pub const HISTORY_DAYS: i64 = 56;
const DAY: i64 = 86_400;

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub id: i64,
    pub name: String,
    /// Free text: "12", "1 kg", "2 L". Empty when not given.
    pub qty: String,
    pub aisle: String,
    pub note: String,
    pub added_at: i64,
    pub checked_at: Option<i64>,
}

impl Item {
    pub fn checked(&self) -> bool {
        self.checked_at.is_some()
    }
}

/// The aisle's place in shop order; unknown aisles sort with "Other".
pub fn aisle_rank(aisle: &str) -> usize {
    AISLES.iter().position(|a| *a == aisle).unwrap_or(AISLES.len() - 1)
}

/// Splits what was typed into a name and a quantity: "eggs 12" → ("Eggs", "12"),
/// "rice 2 kg" → ("Rice", "2 kg"), "olive oil 1L" → ("Olive oil", "1L"). The quantity is the tail
/// that starts with a number, at most two words ("2 kg"); "7up" alone stays a name. The name gets
/// a capital first letter.
pub fn parse_entry(text: &str) -> (String, String) {
    let words: Vec<&str> = text.split_whitespace().collect();
    let starts_qty = |w: &str| w.chars().next().is_some_and(|c| c.is_ascii_digit());
    let split = (1..words.len()).find(|&i| starts_qty(words[i]) && words.len() - i <= 2);
    let (name, qty) = match split {
        Some(i) => (words[..i].join(" "), words[i..].join(" ")),
        None => (words.join(" "), String::new()),
    };
    let mut chars = name.chars();
    let name = chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default();
    (name, qty)
}

const COLUMNS: &str = "id, name, qty, aisle, note, added_at, checked_at";

fn row_to_item(row: &Row) -> minimal_feed_core::rusqlite::Result<Item> {
    Ok(Item {
        id: row.get(0)?,
        name: row.get(1)?,
        qty: row.get(2)?,
        aisle: row.get(3)?,
        note: row.get(4)?,
        added_at: row.get(5)?,
        checked_at: row.get(6)?,
    })
}

/// Runs the module's migrations. Call once when the module is enabled.
pub fn enable(store: &mut Store) -> Result<()> {
    store.migrate_module(MODULE, MIGRATIONS)
}

/// The grocery day (0 Monday .. 6 Sunday).
pub fn grocery_day(store: &Store) -> u8 {
    store.setting(DAY_SETTING).ok().flatten().and_then(|d| d.parse().ok()).filter(|d| *d < 7).unwrap_or(DEFAULT_DAY)
}

pub fn set_grocery_day(store: &Store, weekday: u8) -> Result<()> {
    store.set_setting(DAY_SETTING, &weekday.min(6).to_string())
}

/// The list: everything not cleared, in shop order (aisle, then the order added).
pub fn list(store: &Store) -> Result<Vec<Item>> {
    let mut stmt = store
        .connection()
        .prepare_cached(&format!("SELECT {COLUMNS} FROM groceries_items WHERE cleared_at IS NULL ORDER BY id"))?;
    let rows = stmt.query_map([], row_to_item)?;
    let mut items: Vec<Item> = rows.collect::<std::result::Result<_, _>>()?;
    items.sort_by_key(|i| (aisle_rank(&i.aisle), i.id));
    Ok(items)
}

pub fn get(store: &Store, id: i64) -> Result<Option<Item>> {
    Ok(store
        .connection()
        .query_row(&format!("SELECT {COLUMNS} FROM groceries_items WHERE id = ?1"), [id], row_to_item)
        .optional()?)
}

/// The aisle this name was last filed under, if it was ever on the list.
pub fn remembered_aisle(store: &Store, name: &str) -> Result<Option<String>> {
    Ok(store
        .connection()
        .query_row(
            "SELECT aisle FROM groceries_items WHERE name = ?1 COLLATE NOCASE ORDER BY added_at DESC, id DESC LIMIT 1",
            [name],
            |r| r.get(0),
        )
        .optional()?)
}

#[derive(Debug, Clone, PartialEq)]
pub enum Added {
    New(Item),
    /// Already on the list and not checked: its quantity was updated when one was typed.
    Merged(Item),
}

/// Adds what was typed (see [`parse_entry`]). `aisle` None files it where it went last time, else
/// under "Other". Returns None for empty text.
pub fn add(store: &Store, text: &str, aisle: Option<&str>, now: i64) -> Result<Option<Added>> {
    let (name, qty) = parse_entry(text);
    if name.is_empty() {
        return Ok(None);
    }
    let conn = store.connection();
    let open: Option<i64> = conn
        .query_row(
            "SELECT id FROM groceries_items
             WHERE name = ?1 COLLATE NOCASE AND cleared_at IS NULL AND checked_at IS NULL",
            [&name],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = open {
        if !qty.is_empty() {
            conn.execute("UPDATE groceries_items SET qty = ?2 WHERE id = ?1", params![id, qty])?;
        }
        return Ok(get(store, id)?.map(Added::Merged));
    }
    let aisle = match aisle {
        Some(a) => a.to_string(),
        None => remembered_aisle(store, &name)?.unwrap_or_else(|| OTHER.to_string()),
    };
    conn.execute(
        "INSERT INTO groceries_items (name, qty, aisle, added_at) VALUES (?1, ?2, ?3, ?4)",
        params![name, qty, aisle, now],
    )?;
    Ok(get(store, conn.last_insert_rowid())?.map(Added::New))
}

/// Checks an item off (or puts it back). Checking a staple off counts as buying it, which starts
/// its interval again. Returns false if the id does not exist.
pub fn set_checked(store: &Store, id: i64, checked: bool, now: i64) -> Result<bool> {
    let conn = store.connection();
    let n = conn.execute("UPDATE groceries_items SET checked_at = ?2 WHERE id = ?1", params![id, checked.then_some(now)])?;
    if n > 0 && checked {
        conn.execute(
            "UPDATE groceries_staples SET last_bought_at = ?2
             WHERE name = (SELECT name FROM groceries_items WHERE id = ?1) COLLATE NOCASE",
            params![id, now],
        )?;
    }
    Ok(n > 0)
}

pub fn set_aisle(store: &Store, id: i64, aisle: &str) -> Result<bool> {
    let n = store.connection().execute("UPDATE groceries_items SET aisle = ?2 WHERE id = ?1", params![id, aisle])?;
    Ok(n > 0)
}

/// A short note shown next to the name ("for the salad").
pub fn set_note(store: &Store, id: i64, note: &str) -> Result<bool> {
    let n = store.connection().execute("UPDATE groceries_items SET note = ?2 WHERE id = ?1", params![id, note.trim()])?;
    Ok(n > 0)
}

/// Takes an item off the list for good (added by mistake).
pub fn remove(store: &Store, id: i64) -> Result<bool> {
    Ok(store.connection().execute("DELETE FROM groceries_items WHERE id = ?1", [id])? > 0)
}

/// Clears every checked item from the list and returns their ids, for [`restore`].
pub fn clear_checked(store: &Store, now: i64) -> Result<Vec<i64>> {
    let ids: Vec<i64> = {
        let mut stmt = store
            .connection()
            .prepare_cached("SELECT id FROM groceries_items WHERE checked_at IS NOT NULL AND cleared_at IS NULL")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        rows.collect::<std::result::Result<_, _>>()?
    };
    store.connection().execute(
        "UPDATE groceries_items SET cleared_at = ?1 WHERE checked_at IS NOT NULL AND cleared_at IS NULL",
        [now],
    )?;
    Ok(ids)
}

/// Undoes [`clear_checked`]: the items come back, still checked.
pub fn restore(store: &Store, ids: &[i64]) -> Result<()> {
    let tx = store.connection().unchecked_transaction()?;
    for id in ids {
        store.connection().execute("UPDATE groceries_items SET cleared_at = NULL WHERE id = ?1", [id])?;
    }
    tx.commit()?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub struct Staple {
    pub id: i64,
    pub name: String,
    pub qty: String,
    pub aisle: String,
    /// 7, 14 or 30 in the UI; any number of days works.
    pub interval_days: i64,
    pub enabled: bool,
    pub last_bought_at: Option<i64>,
}

impl Staple {
    /// Whether it should be back on the list at `at`: never bought, or its interval has passed.
    /// One day of slack, so a weekly staple bought a day late still comes back the next week.
    pub fn due(&self, at: i64) -> bool {
        self.enabled && self.last_bought_at.is_none_or(|t| at - t >= (self.interval_days - 1).max(0) * DAY)
    }
}

const STAPLE_COLUMNS: &str = "id, name, qty, aisle, interval_days, enabled, last_bought_at";

fn row_to_staple(row: &Row) -> minimal_feed_core::rusqlite::Result<Staple> {
    Ok(Staple {
        id: row.get(0)?,
        name: row.get(1)?,
        qty: row.get(2)?,
        aisle: row.get(3)?,
        interval_days: row.get(4)?,
        enabled: row.get(5)?,
        last_bought_at: row.get(6)?,
    })
}

/// "every week", "every 2 weeks", "every month", "every 10 days".
pub fn interval_label(days: i64) -> String {
    match days {
        7 => "every week".into(),
        d if d % 7 == 0 => format!("every {} weeks", d / 7),
        30 => "every month".into(),
        1 => "every day".into(),
        d => format!("every {d} days"),
    }
}

pub fn staples(store: &Store) -> Result<Vec<Staple>> {
    let mut stmt =
        store.connection().prepare_cached(&format!("SELECT {STAPLE_COLUMNS} FROM groceries_staples ORDER BY id"))?;
    let rows = stmt.query_map([], row_to_staple)?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Adds a staple from what was typed ("eggs 12"), filed where the item went last time. A name that
/// is already a staple is returned as it is. None for empty text.
pub fn add_staple(store: &Store, text: &str, interval_days: i64) -> Result<Option<Staple>> {
    let (name, qty) = parse_entry(text);
    if name.is_empty() {
        return Ok(None);
    }
    let aisle = remembered_aisle(store, &name)?.unwrap_or_else(|| OTHER.to_string());
    store.connection().execute(
        "INSERT INTO groceries_staples (name, qty, aisle, interval_days) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (name) DO NOTHING",
        params![name, qty, aisle, interval_days.max(1)],
    )?;
    Ok(store
        .connection()
        .query_row(
            &format!("SELECT {STAPLE_COLUMNS} FROM groceries_staples WHERE name = ?1 COLLATE NOCASE"),
            [&name],
            row_to_staple,
        )
        .optional()?)
}

pub fn set_staple_enabled(store: &Store, id: i64, enabled: bool) -> Result<bool> {
    let n = store.connection().execute("UPDATE groceries_staples SET enabled = ?2 WHERE id = ?1", params![id, enabled])?;
    Ok(n > 0)
}

pub fn set_staple_interval(store: &Store, id: i64, days: i64) -> Result<bool> {
    let n = store
        .connection()
        .execute("UPDATE groceries_staples SET interval_days = ?2 WHERE id = ?1", params![id, days.max(1)])?;
    Ok(n > 0)
}

pub fn remove_staple(store: &Store, id: i64) -> Result<bool> {
    Ok(store.connection().execute("DELETE FROM groceries_staples WHERE id = ?1", [id])? > 0)
}

fn on_list_unchecked(store: &Store, name: &str) -> Result<bool> {
    Ok(store.connection().query_row(
        "SELECT EXISTS (SELECT 1 FROM groceries_items
                        WHERE name = ?1 COLLATE NOCASE AND cleared_at IS NULL AND checked_at IS NULL)",
        [name],
        |r| r.get(0),
    )?)
}

/// Staples that will be due at `at` and are not on the list yet ("3 staples will come back").
pub fn due_staples(store: &Store, at: i64) -> Result<Vec<Staple>> {
    let mut due = Vec::new();
    for s in staples(store)? {
        if s.due(at) && !on_list_unchecked(store, &s.name)? {
            due.push(s);
        }
    }
    Ok(due)
}

/// Puts due staples back on the list, once per grocery day `day` (`YYYY-MM-DD`): removing one by
/// hand afterwards keeps it off until the next grocery day. Returns the names added.
pub fn refill_staples(store: &Store, day: &str, now: i64) -> Result<Vec<String>> {
    if store.setting(REFILLED_SETTING)?.as_deref() == Some(day) {
        return Ok(Vec::new());
    }
    let tx = store.connection().unchecked_transaction()?;
    let mut added = Vec::new();
    for s in due_staples(store, now)? {
        store.connection().execute(
            "INSERT INTO groceries_items (name, qty, aisle, added_at) VALUES (?1, ?2, ?3, ?4)",
            params![s.name, s.qty, s.aisle, now],
        )?;
        added.push(s.name);
    }
    store.set_setting(REFILLED_SETTING, day)?;
    tx.commit()?;
    Ok(added)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Suggestion {
    pub name: String,
    pub aisle: String,
    /// Times it was on the list in the kept history.
    pub times: u32,
}

/// Past items whose name starts with (or has a word starting with) `text`, most bought first,
/// leaving out what is on the list unchecked right now. Uses the kept history (8 weeks).
pub fn suggest(store: &Store, text: &str, now: i64, limit: usize) -> Result<Vec<Suggestion>> {
    let (name, _) = parse_entry(text);
    if name.is_empty() {
        return Ok(Vec::new());
    }
    let escaped = name.to_lowercase().replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
    let mut stmt = store.connection().prepare_cached(
        "SELECT name, aisle, COUNT(*) AS times, MAX(added_at) AS last FROM groceries_items
         WHERE added_at >= ?3
           AND (lower(name) LIKE ?1 || '%' ESCAPE '\\' OR lower(name) LIKE '% ' || ?1 || '%' ESCAPE '\\')
           AND lower(name) NOT IN (SELECT lower(name) FROM groceries_items
                                   WHERE cleared_at IS NULL AND checked_at IS NULL)
         GROUP BY lower(name)
         ORDER BY times DESC, last DESC
         LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![escaped, limit as i64, now - HISTORY_DAYS * DAY], |r| {
        Ok(Suggestion { name: r.get(0)?, aisle: r.get(1)?, times: r.get(2)? })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Trip {
    /// When the basket was cleared (unix seconds).
    pub at: i64,
    pub items: u32,
}

/// Past trips, newest first: each "Clear checked" or "Done shopping" is one.
pub fn trips(store: &Store) -> Result<Vec<Trip>> {
    let mut stmt = store.connection().prepare_cached(
        "SELECT cleared_at, COUNT(*) FROM groceries_items WHERE cleared_at IS NOT NULL
         GROUP BY cleared_at ORDER BY cleared_at DESC",
    )?;
    let rows = stmt.query_map([], |r| Ok(Trip { at: r.get(0)?, items: r.get(1)? }))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Deletes cleared items older than the kept history. Returns how many went.
pub fn trim_history(store: &Store, now: i64) -> Result<usize> {
    Ok(store
        .connection()
        .execute("DELETE FROM groceries_items WHERE cleared_at IS NOT NULL AND cleared_at < ?1", [now - HISTORY_DAYS * DAY])?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        let mut s = Store::open_in_memory().unwrap();
        enable(&mut s).unwrap();
        s
    }

    fn added(a: Option<Added>) -> Item {
        match a.unwrap() {
            Added::New(i) | Added::Merged(i) => i,
        }
    }

    #[test]
    fn entries_split_into_name_and_quantity() {
        let p = |s: &str| parse_entry(s);
        assert_eq!(p("eggs 12"), ("Eggs".into(), "12".into()));
        assert_eq!(p("  rice 2 kg "), ("Rice".into(), "2 kg".into()));
        assert_eq!(p("olive oil 1L"), ("Olive oil".into(), "1L".into()));
        assert_eq!(p("7up"), ("7up".into(), String::new()));
        assert_eq!(p("chicken thighs"), ("Chicken thighs".into(), String::new()));
        // A number in the middle of a long name is part of the name.
        assert_eq!(p("vitamin b12 tablets extra strong"), ("Vitamin b12 tablets extra strong".into(), String::new()));
        assert_eq!(p("ägg 6"), ("Ägg".into(), "6".into()));
        assert_eq!(p("   "), (String::new(), String::new()));
    }

    #[test]
    fn list_is_in_shop_order_and_aisles_are_remembered() {
        let s = store();
        add(&s, "olive oil 1 L", Some("Pantry"), 1).unwrap();
        add(&s, "eggs 12", Some("Dairy & eggs"), 2).unwrap();
        add(&s, "lemons 4", Some("Produce"), 3).unwrap();
        add(&s, "batteries", None, 4).unwrap();
        let names: Vec<_> = list(&s).unwrap().into_iter().map(|i| (i.name, i.aisle)).collect();
        assert_eq!(
            names,
            [
                ("Lemons".to_string(), "Produce".to_string()),
                ("Eggs".into(), "Dairy & eggs".into()),
                ("Olive oil".into(), "Pantry".into()),
                ("Batteries".into(), "Other".into()),
            ]
        );
        // Next time eggs go to the same aisle on their own.
        let eggs = list(&s).unwrap().into_iter().find(|i| i.name == "Eggs").unwrap();
        set_checked(&s, eggs.id, true, 5).unwrap();
        clear_checked(&s, 6).unwrap();
        assert_eq!(added(add(&s, "EGGS", None, 7).unwrap()).aisle, "Dairy & eggs");
    }

    #[test]
    fn adding_what_is_already_on_the_list_updates_it() {
        let s = store();
        let first = added(add(&s, "eggs 6", None, 1).unwrap());
        let Some(Added::Merged(again)) = add(&s, "Eggs 12", None, 2).unwrap() else { panic!("expected a merge") };
        assert_eq!((again.id, again.qty.as_str()), (first.id, "12"));
        // No quantity typed: the old one stays.
        assert_eq!(added(add(&s, "eggs", None, 3).unwrap()).qty, "12");
        // A checked item is in the basket already, so typing it again is a new item.
        set_checked(&s, first.id, true, 4).unwrap();
        assert!(matches!(add(&s, "eggs", None, 5).unwrap(), Some(Added::New(_))));
        assert!(add(&s, "  ", None, 6).unwrap().is_none());
    }

    #[test]
    fn clearing_checked_hides_them_and_undo_brings_them_back() {
        let s = store();
        let a = added(add(&s, "milk", None, 1).unwrap());
        let b = added(add(&s, "bread", None, 2).unwrap());
        added(add(&s, "tea", None, 3).unwrap());
        set_checked(&s, a.id, true, 4).unwrap();
        set_checked(&s, b.id, true, 4).unwrap();
        let cleared = clear_checked(&s, 5).unwrap();
        assert_eq!(cleared.len(), 2);
        assert_eq!(list(&s).unwrap().len(), 1);
        restore(&s, &cleared).unwrap();
        let back = list(&s).unwrap();
        assert_eq!(back.len(), 3);
        assert!(back.iter().filter(|i| i.name != "Tea").all(Item::checked));
        assert!(remove(&s, a.id).unwrap());
        assert_eq!(list(&s).unwrap().len(), 2);
    }

    #[test]
    fn grocery_day_defaults_to_saturday() {
        let s = store();
        assert_eq!(grocery_day(&s), DEFAULT_DAY);
        set_grocery_day(&s, 2).unwrap();
        assert_eq!(grocery_day(&s), 2);
        set_grocery_day(&s, 9).unwrap();
        assert_eq!(grocery_day(&s), 6);
    }

    const D: i64 = DAY;

    #[test]
    fn staples_come_back_once_per_grocery_day_after_their_interval() {
        let s = store();
        add(&s, "eggs", Some("Dairy & eggs"), 0).unwrap();
        let eggs = add_staple(&s, "eggs 12", 7).unwrap().unwrap();
        assert_eq!((eggs.aisle.as_str(), eggs.qty.as_str()), ("Dairy & eggs", "12"));
        // Already on the list: not added twice.
        assert!(refill_staples(&s, "2026-11-07", 10 * D).unwrap().is_empty());
        // Bought on day 10, cleared.
        let item = list(&s).unwrap()[0].clone();
        set_checked(&s, item.id, true, 10 * D).unwrap();
        clear_checked(&s, 10 * D).unwrap();
        // Five days later: not due. Next week (6 days, with a day of slack): back, with its quantity.
        assert!(due_staples(&s, 15 * D).unwrap().is_empty());
        assert_eq!(refill_staples(&s, "2026-11-14", 16 * D).unwrap(), ["Eggs"]);
        assert_eq!(list(&s).unwrap()[0].qty, "12");
        // Removed by hand: stays off for the rest of that grocery day.
        remove(&s, list(&s).unwrap()[0].id).unwrap();
        assert!(refill_staples(&s, "2026-11-14", 16 * D + 60).unwrap().is_empty());
        // A disabled staple never comes back.
        set_staple_enabled(&s, eggs.id, false).unwrap();
        assert!(refill_staples(&s, "2026-11-21", 23 * D).unwrap().is_empty());
        assert_eq!(staples(&s).unwrap().len(), 1);
        assert!(remove_staple(&s, eggs.id).unwrap());
    }

    #[test]
    fn intervals_read_naturally() {
        assert_eq!(interval_label(7), "every week");
        assert_eq!(interval_label(14), "every 2 weeks");
        assert_eq!(interval_label(30), "every month");
        assert_eq!(interval_label(10), "every 10 days");
    }

    #[test]
    fn suggestions_come_from_recent_history_most_bought_first() {
        let s = store();
        for (text, at) in [("oat milk", 1), ("oats", 2), ("oat milk", 3), ("goat cheese", 4), ("oat milk", 5)] {
            let item = match add(&s, text, Some("Dairy & eggs"), at * D).unwrap().unwrap() {
                Added::New(i) | Added::Merged(i) => i,
            };
            set_checked(&s, item.id, true, at * D).unwrap();
            clear_checked(&s, at * D).unwrap();
        }
        let names = |v: Vec<Suggestion>| v.into_iter().map(|x| (x.name, x.times)).collect::<Vec<_>>();
        assert_eq!(names(suggest(&s, "oa", 6 * D, 5).unwrap()), [("Oat milk".into(), 3), ("Oats".into(), 1)]);
        // A word inside the name matches too ("cheese"), and so does the start of any word.
        assert_eq!(names(suggest(&s, "chee", 6 * D, 5).unwrap()), [("Goat cheese".into(), 1)]);
        // What is on the list now is not suggested.
        add(&s, "oats", None, 6 * D).unwrap();
        assert_eq!(names(suggest(&s, "oa", 6 * D, 5).unwrap()), [("Oat milk".into(), 3)]);
        // Past the kept history: nothing.
        assert!(suggest(&s, "oa", 100 * D, 5).unwrap().is_empty());
        assert!(suggest(&s, "%", 6 * D, 5).unwrap().is_empty());
    }

    #[test]
    fn trips_group_by_clearing_and_old_ones_are_trimmed() {
        let s = store();
        for (names, at) in [(&["a", "b"][..], 1), (&["c"][..], 30), (&["d", "e", "f"][..], 60)] {
            for n in names {
                let item = match add(&s, n, None, at * D).unwrap().unwrap() {
                    Added::New(i) | Added::Merged(i) => i,
                };
                set_checked(&s, item.id, true, at * D).unwrap();
            }
            clear_checked(&s, at * D).unwrap();
        }
        let summary = |t: Vec<Trip>| t.into_iter().map(|t| (t.at / D, t.items)).collect::<Vec<_>>();
        assert_eq!(summary(trips(&s).unwrap()), [(60, 3), (30, 1), (1, 2)]);
        assert_eq!(trim_history(&s, 60 * D).unwrap(), 2);
        assert_eq!(summary(trips(&s).unwrap()), [(60, 3), (30, 1)]);
    }

    #[test]
    fn enable_is_idempotent() {
        let mut s = store();
        enable(&mut s).unwrap();
    }
}
