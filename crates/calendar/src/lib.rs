//! Calendar module (handover sections 15 and 22): deadlines and occasions, each on a date with an
//! optional time, a repeat rule and a note. Owns the `calendar_` tables and nothing else; marks from
//! other modules (workout dots, due tasks) come in through the core's `marks::MarkSource`.
//!
//! Repeats are expanded when asked for a range, never stored per occurrence. A monthly event on the
//! 31st falls on the last day of shorter months, and a yearly 29 February on the 28th in other years.

use minimal_feed_core::marks::parse_day;
use minimal_feed_core::rusqlite::{params, OptionalExtension, Row};
use minimal_feed_core::time::{Date, Duration, Month};
use minimal_feed_core::{Result, Store};

pub mod holidays;
pub mod reminders;

pub const MODULE: &str = "calendar";
/// "Coming up" looks this far ahead (handover 22).
pub const UPCOMING_DAYS: i64 = 30;

const MIGRATIONS: &[&str] = &[r#"
CREATE TABLE calendar_events (
    id         INTEGER PRIMARY KEY,
    kind       TEXT NOT NULL,
    title      TEXT NOT NULL,
    date       TEXT NOT NULL,
    time       TEXT,
    repeats    TEXT NOT NULL DEFAULT 'never',
    note       TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    removed_at INTEGER
);
CREATE INDEX calendar_events_by_date ON calendar_events (removed_at, date);
"#, r#"
-- Reminders: minutes before the start (all-day events start at 09:00).
CREATE TABLE calendar_reminders (
    event_id   INTEGER NOT NULL REFERENCES calendar_events(id),
    offset_min INTEGER NOT NULL,
    PRIMARY KEY (event_id, offset_min)
);
-- What happened to a reminder of one occurrence. Times are local minutes (see reminders.rs).
CREATE TABLE calendar_alerts (
    event_id     INTEGER NOT NULL REFERENCES calendar_events(id),
    date         TEXT NOT NULL,
    offset_min   INTEGER NOT NULL,
    dismissed_at INTEGER,
    snooze_until INTEGER,
    PRIMARY KEY (event_id, date, offset_min)
);
"#, r#"
-- National holidays of the chosen country (holidays.rs), replaced whole on each fetch.
CREATE TABLE calendar_holidays (
    country TEXT NOT NULL,
    date    TEXT NOT NULL,
    title   TEXT NOT NULL,
    PRIMARY KEY (country, date, title)
);
"#];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Something due: the date turns blue.
    Deadline,
    /// A birthday, trip or event: a star on the date.
    Occasion,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Deadline => "deadline",
            Kind::Occasion => "occasion",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Deadline => "Deadline",
            Kind::Occasion => "Occasion",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Repeats {
    Never,
    Weekly,
    Monthly,
    Yearly,
}

impl Repeats {
    pub const ALL: [Repeats; 4] = [Repeats::Never, Repeats::Weekly, Repeats::Monthly, Repeats::Yearly];

    pub fn as_str(self) -> &'static str {
        match self {
            Repeats::Never => "never",
            Repeats::Weekly => "weekly",
            Repeats::Monthly => "monthly",
            Repeats::Yearly => "yearly",
        }
    }

    pub fn parse(s: &str) -> Self {
        Self::ALL.into_iter().find(|r| r.as_str() == s).unwrap_or(Repeats::Never)
    }

    pub fn label(self) -> &'static str {
        match self {
            Repeats::Never => "Never",
            Repeats::Weekly => "Every week",
            Repeats::Monthly => "Every month",
            Repeats::Yearly => "Every year",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub id: i64,
    pub kind: Kind,
    pub title: String,
    /// The first (or only) date.
    pub date: Date,
    /// "09:30", or None for all day.
    pub time: Option<String>,
    pub repeats: Repeats,
    pub note: String,
}

/// One day an event falls on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Occurrence {
    pub date: Date,
    pub event: Event,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventInput {
    pub kind: Kind,
    pub title: String,
    pub date: Date,
    /// Empty for all day; "9:30" and "09:30" both work.
    pub time: String,
    pub repeats: Repeats,
    pub note: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputError {
    NoTitle,
    BadTime,
}

impl InputError {
    pub fn message(self) -> &'static str {
        match self {
            InputError::NoTitle => "Give it a title.",
            InputError::BadTime => "Use a time like 09:30, or leave it empty for all day.",
        }
    }
}

/// "9:30" -> "09:30"; empty -> None. 24-hour clock.
pub fn parse_time(s: &str) -> std::result::Result<Option<String>, InputError> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(None);
    }
    let (h, m) = s.split_once(':').ok_or(InputError::BadTime)?;
    let h: u8 = h.trim().parse().map_err(|_| InputError::BadTime)?;
    let m: u8 = m.trim().parse().map_err(|_| InputError::BadTime)?;
    if h > 23 || m > 59 {
        return Err(InputError::BadTime);
    }
    Ok(Some(format!("{h:02}:{m:02}")))
}

impl EventInput {
    /// Trims the text and normalises the time.
    pub fn validate(mut self) -> std::result::Result<(Self, Option<String>), InputError> {
        self.title = self.title.trim().to_string();
        self.note = self.note.trim().to_string();
        if self.title.is_empty() {
            return Err(InputError::NoTitle);
        }
        let time = parse_time(&self.time)?;
        Ok((self, time))
    }
}

const COLUMNS: &str = "id, kind, title, date, time, repeats, note";

fn row_to_event(row: &Row) -> minimal_feed_core::rusqlite::Result<Event> {
    let kind: String = row.get(1)?;
    let date: String = row.get(3)?;
    let repeats: String = row.get(5)?;
    Ok(Event {
        id: row.get(0)?,
        kind: if kind == "occasion" { Kind::Occasion } else { Kind::Deadline },
        title: row.get(2)?,
        date: parse_day(&date).unwrap_or(Date::MIN),
        time: row.get(4)?,
        repeats: Repeats::parse(&repeats),
        note: row.get(6)?,
    })
}

/// Runs the module's migrations. Call once when the module is enabled.
pub fn enable(store: &mut Store) -> Result<()> {
    store.migrate_module(MODULE, MIGRATIONS)
}

/// Adds an event. The input must have passed [`EventInput::validate`].
pub fn add_event(store: &Store, input: &EventInput, time: Option<&str>, now: i64) -> Result<Event> {
    let conn = store.connection();
    conn.execute(
        "INSERT INTO calendar_events (kind, title, date, time, repeats, note, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            input.kind.as_str(),
            input.title,
            input.date.to_string(),
            time,
            input.repeats.as_str(),
            input.note,
            now
        ],
    )?;
    Ok(get_event(store, conn.last_insert_rowid())?.expect("row just inserted"))
}

pub fn update_event(store: &Store, id: i64, input: &EventInput, time: Option<&str>) -> Result<bool> {
    let n = store.connection().execute(
        "UPDATE calendar_events SET kind = ?2, title = ?3, date = ?4, time = ?5, repeats = ?6, note = ?7
         WHERE id = ?1 AND removed_at IS NULL",
        params![
            id,
            input.kind.as_str(),
            input.title,
            input.date.to_string(),
            time,
            input.repeats.as_str(),
            input.note
        ],
    )?;
    Ok(n > 0)
}

pub fn get_event(store: &Store, id: i64) -> Result<Option<Event>> {
    Ok(store
        .connection()
        .query_row(
            &format!("SELECT {COLUMNS} FROM calendar_events WHERE id = ?1 AND removed_at IS NULL"),
            [id],
            row_to_event,
        )
        .optional()?)
}

/// Hides the event; [`restore_event`] brings it back (Undo).
pub fn remove_event(store: &Store, id: i64, now: i64) -> Result<bool> {
    let n = store.connection().execute(
        "UPDATE calendar_events SET removed_at = ?2 WHERE id = ?1 AND removed_at IS NULL",
        params![id, now],
    )?;
    Ok(n > 0)
}

pub fn restore_event(store: &Store, id: i64) -> Result<bool> {
    let n = store
        .connection()
        .execute("UPDATE calendar_events SET removed_at = NULL WHERE id = ?1", [id])?;
    Ok(n > 0)
}

/// Whether any event exists (the page's first-use state).
pub fn is_empty(store: &Store) -> Result<bool> {
    let n: i64 = store
        .connection()
        .query_row("SELECT COUNT(*) FROM calendar_events WHERE removed_at IS NULL", [], |r| r.get(0))?;
    Ok(n == 0)
}

/// The same day in another month, or that month's last day.
fn clamp_day(year: i32, month: Month, day: u8) -> Date {
    let day = day.min(month.length(year));
    Date::from_calendar_date(year, month, day).expect("day clamped to the month")
}

fn add_months(year: i32, month: Month, n: i32) -> (i32, Month) {
    let index = year * 12 + month as i32 - 1 + n;
    let m = Month::try_from((index.rem_euclid(12) + 1) as u8).expect("1..=12");
    (index.div_euclid(12), m)
}

/// The days in `from..=to` the event falls on, in order.
pub fn dates_between(event: &Event, from: Date, to: Date) -> Vec<Date> {
    let start = event.date;
    if to < start || to < from {
        return Vec::new();
    }
    let mut out = Vec::new();
    match event.repeats {
        Repeats::Never => {
            if start >= from {
                out.push(start);
            }
        }
        Repeats::Weekly => {
            let mut d = if start >= from {
                start
            } else {
                let behind = (from - start).whole_days();
                start + Duration::days((behind + 6) / 7 * 7)
            };
            while d <= to {
                out.push(d);
                d += Duration::weeks(1);
            }
        }
        Repeats::Monthly | Repeats::Yearly => {
            let step = if event.repeats == Repeats::Monthly { 1 } else { 12 };
            // Start near `from` instead of walking from the first date.
            let months = (from.year() - start.year()) * 12 + from.month() as i32 - start.month() as i32;
            let mut n = (months.max(0) / step - 1).max(0) * step;
            loop {
                let (y, m) = add_months(start.year(), start.month(), n);
                let d = clamp_day(y, m, start.day());
                if d > to {
                    break;
                }
                if d >= from {
                    out.push(d);
                }
                n += step;
            }
        }
    }
    out
}

/// Every occurrence in `from..=to`: by date, all-day ones first, then by time.
pub fn occurrences(store: &Store, from: Date, to: Date) -> Result<Vec<Occurrence>> {
    let mut stmt = store.connection().prepare_cached(&format!(
        "SELECT {COLUMNS} FROM calendar_events
         WHERE removed_at IS NULL AND date <= ?1 AND (repeats <> 'never' OR date >= ?2)"
    ))?;
    let events = stmt
        .query_map([to.to_string(), from.to_string()], row_to_event)?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut out: Vec<Occurrence> = events
        .into_iter()
        .flat_map(|e| dates_between(&e, from, to).into_iter().map(move |date| Occurrence { date, event: e.clone() }))
        .collect();
    out.sort_by(|a, b| {
        (a.date, a.event.time.is_some(), &a.event.time, a.event.id).cmp(&(b.date, b.event.time.is_some(), &b.event.time, b.event.id))
    });
    Ok(out)
}

/// "Coming up": occurrences from `today` through the next [`UPCOMING_DAYS`].
pub fn upcoming(store: &Store, today: Date) -> Result<Vec<Occurrence>> {
    occurrences(store, today, today + Duration::days(UPCOMING_DAYS))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        let mut s = Store::open_in_memory().unwrap();
        enable(&mut s).unwrap();
        s
    }

    fn d(y: i32, m: u8, day: u8) -> Date {
        Date::from_calendar_date(y, Month::try_from(m).unwrap(), day).unwrap()
    }

    fn input(title: &str, date: Date, repeats: Repeats) -> EventInput {
        EventInput { kind: Kind::Deadline, title: title.into(), date, time: String::new(), repeats, note: String::new() }
    }

    fn add(s: &Store, title: &str, date: Date, repeats: Repeats) -> Event {
        let (i, t) = input(title, date, repeats).validate().unwrap();
        add_event(s, &i, t.as_deref(), 0).unwrap()
    }

    fn event(date: Date, repeats: Repeats) -> Event {
        Event { id: 1, kind: Kind::Deadline, title: "x".into(), date, time: None, repeats, note: String::new() }
    }

    #[test]
    fn weekly_starts_at_the_first_match_in_range() {
        let e = event(d(2026, 11, 2), Repeats::Weekly);
        let got = dates_between(&e, d(2026, 11, 10), d(2026, 11, 30));
        assert_eq!(got, [d(2026, 11, 16), d(2026, 11, 23), d(2026, 11, 30)]);
        assert!(dates_between(&e, d(2026, 10, 1), d(2026, 11, 1)).is_empty());
    }

    #[test]
    fn monthly_on_the_31st_uses_the_last_day() {
        let e = event(d(2026, 1, 31), Repeats::Monthly);
        let got = dates_between(&e, d(2026, 1, 1), d(2026, 5, 1));
        assert_eq!(got, [d(2026, 1, 31), d(2026, 2, 28), d(2026, 3, 31), d(2026, 4, 30)]);
        // Far from the start, the walk still lands on the right month.
        assert_eq!(dates_between(&e, d(2030, 6, 1), d(2030, 6, 30)), [d(2030, 6, 30)]);
    }

    #[test]
    fn yearly_on_29_february() {
        let e = event(d(2024, 2, 29), Repeats::Yearly);
        assert_eq!(dates_between(&e, d(2026, 1, 1), d(2026, 12, 31)), [d(2026, 2, 28)]);
        assert_eq!(dates_between(&e, d(2028, 1, 1), d(2028, 12, 31)), [d(2028, 2, 29)]);
    }

    #[test]
    fn never_only_on_its_date() {
        let e = event(d(2026, 11, 26), Repeats::Never);
        assert_eq!(dates_between(&e, d(2026, 11, 1), d(2026, 11, 30)), [d(2026, 11, 26)]);
        assert!(dates_between(&e, d(2026, 12, 1), d(2026, 12, 31)).is_empty());
    }

    #[test]
    fn time_and_title_are_checked() {
        assert_eq!(parse_time("9:30"), Ok(Some("09:30".into())));
        assert_eq!(parse_time(" "), Ok(None));
        assert_eq!(parse_time("24:00"), Err(InputError::BadTime));
        assert_eq!(parse_time("noon"), Err(InputError::BadTime));
        let blank = input("  ", d(2026, 11, 1), Repeats::Never);
        assert_eq!(blank.validate().unwrap_err(), InputError::NoTitle);
    }

    #[test]
    fn occurrences_sorted_and_removable() {
        let s = store();
        let birthday = add(&s, "Dad's birthday", d(1960, 11, 26), Repeats::Yearly);
        let (mut i, _) = input("Permit", d(2026, 11, 26), Repeats::Never).validate().unwrap();
        i.time = "09:30".into();
        let (i, t) = i.validate().unwrap();
        add_event(&s, &i, t.as_deref(), 0).unwrap();
        add(&s, "Bill", d(2026, 11, 5), Repeats::Monthly);

        let got: Vec<_> = occurrences(&s, d(2026, 11, 1), d(2026, 12, 31))
            .unwrap()
            .into_iter()
            .map(|o| (o.date, o.event.title))
            .collect();
        assert_eq!(
            got,
            [
                (d(2026, 11, 5), "Bill".to_string()),
                (d(2026, 11, 26), "Dad's birthday".to_string()),
                (d(2026, 11, 26), "Permit".to_string()),
                (d(2026, 12, 5), "Bill".to_string()),
            ]
        );

        assert!(remove_event(&s, birthday.id, 1).unwrap());
        assert_eq!(occurrences(&s, d(2026, 11, 26), d(2026, 11, 26)).unwrap().len(), 1);
        assert!(restore_event(&s, birthday.id).unwrap());
        assert_eq!(upcoming(&s, d(2026, 11, 16)).unwrap().len(), 3);
        assert!(!is_empty(&s).unwrap());
    }
}
