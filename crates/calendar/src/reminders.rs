//! Reminders (handover 15 and 22): each event can remind at its start or some time before, on every
//! occurrence. All-day events "start" at [`ALL_DAY_AT`]. Nothing polls: the app asks [`next_fire`]
//! for the one moment it has to wake, and [`due`] for what to show then.
//!
//! Times are local wall-clock times (`PrimitiveDateTime`); the app converts. Stored times are "local
//! minutes": days since the Julian epoch × 1440 + minute of the day, so they compare as integers.

use minimal_feed_core::rusqlite::{params, OptionalExtension};
use minimal_feed_core::time::{Date, Duration, PrimitiveDateTime, Time};
use minimal_feed_core::{Result, Store};

use crate::{occurrences, Event};

/// What the dialog offers, in minutes before the start.
pub const CHOICES: [(i64, &str); 4] =
    [(0, "At the time"), (60, "1 hour before"), (1440, "1 day before"), (10_080, "1 week before")];
/// What a new event gets.
pub const DEFAULT: &[i64] = &[1440];
/// The start of an all-day event, for its reminders.
pub const ALL_DAY_AT: Time = match Time::from_hms(9, 0, 0) {
    Ok(t) => t,
    Err(_) => panic!("valid time"),
};
/// The longest choice, so the look-ahead window covers it.
const MAX_OFFSET_DAYS: i64 = 7;

/// One reminder of one occurrence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    pub event: Event,
    /// The occurrence's date.
    pub date: Date,
    pub offset_min: i64,
    pub starts: PrimitiveDateTime,
    /// When it shows: the reminder time, or the end of a snooze.
    pub fires: PrimitiveDateTime,
}

fn stamp(t: PrimitiveDateTime) -> i64 {
    i64::from(t.date().to_julian_day()) * 1440 + i64::from(t.hour()) * 60 + i64::from(t.minute())
}

fn from_stamp(s: i64) -> Option<PrimitiveDateTime> {
    let date = Date::from_julian_day(s.div_euclid(1440) as i32).ok()?;
    let m = s.rem_euclid(1440);
    Some(PrimitiveDateTime::new(date, Time::from_hms((m / 60) as u8, (m % 60) as u8, 0).ok()?))
}

/// When the occurrence starts: its time, or [`ALL_DAY_AT`].
pub fn starts(event: &Event, date: Date) -> PrimitiveDateTime {
    let time = event
        .time
        .as_deref()
        .and_then(|t| t.split_once(':'))
        .and_then(|(h, m)| Time::from_hms(h.parse().ok()?, m.parse().ok()?, 0).ok())
        .unwrap_or(ALL_DAY_AT);
    PrimitiveDateTime::new(date, time)
}

/// "1 day before, at the time"
pub fn label(offsets: &[i64]) -> String {
    let mut sorted = offsets.to_vec();
    sorted.sort_unstable_by(|a, b| b.cmp(a));
    let names: Vec<&str> = sorted
        .iter()
        .filter_map(|o| CHOICES.iter().find(|(m, _)| m == o).map(|(_, n)| *n))
        .collect();
    if names.is_empty() { "No reminder".into() } else { names.join(", ") }
}

pub fn reminders(store: &Store, event_id: i64) -> Result<Vec<i64>> {
    let mut stmt = store
        .connection()
        .prepare_cached("SELECT offset_min FROM calendar_reminders WHERE event_id = ?1 ORDER BY offset_min DESC")?;
    let rows = stmt.query_map([event_id], |r| r.get(0))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

pub fn set_reminders(store: &Store, event_id: i64, offsets: &[i64]) -> Result<()> {
    let conn = store.connection();
    conn.execute("DELETE FROM calendar_reminders WHERE event_id = ?1", [event_id])?;
    for o in offsets {
        conn.execute(
            "INSERT OR IGNORE INTO calendar_reminders (event_id, offset_min) VALUES (?1, ?2)",
            params![event_id, o],
        )?;
    }
    Ok(())
}

/// Every reminder of the occurrences that have not ended by `now` and whose reminder falls within
/// the look-ahead window, with dismissed ones left out.
fn alerts(store: &Store, now: PrimitiveDateTime) -> Result<Vec<Alert>> {
    let today = now.date();
    let mut out = Vec::new();
    let conn = store.connection();
    let mut state = conn.prepare_cached(
        "SELECT dismissed_at, snooze_until FROM calendar_alerts WHERE event_id = ?1 AND date = ?2 AND offset_min = ?3",
    )?;
    for o in occurrences(store, today, today + Duration::days(MAX_OFFSET_DAYS + 1))? {
        for offset in reminders(store, o.event.id)? {
            let start = starts(&o.event, o.date);
            let (dismissed, snooze): (Option<i64>, Option<i64>) = state
                .query_row(params![o.event.id, o.date.to_string(), offset], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?
                .unwrap_or((None, None));
            if dismissed.is_some() {
                continue;
            }
            let fires = snooze.and_then(from_stamp).unwrap_or(start - Duration::minutes(offset));
            out.push(Alert { event: o.event.clone(), date: o.date, offset_min: offset, starts: start, fires });
        }
    }
    out.sort_by_key(|a| (a.fires, a.event.id, a.offset_min));
    Ok(out)
}

/// Reminders to show now, oldest first.
pub fn due(store: &Store, now: PrimitiveDateTime) -> Result<Vec<Alert>> {
    Ok(alerts(store, now)?.into_iter().filter(|a| a.fires <= now).collect())
}

/// The next moment a reminder shows, if one does within the look-ahead window. A later one is found
/// by asking again (the app does at midnight).
pub fn next_fire(store: &Store, now: PrimitiveDateTime) -> Result<Option<PrimitiveDateTime>> {
    Ok(alerts(store, now)?.into_iter().map(|a| a.fires).find(|f| *f > now))
}

pub fn dismiss(store: &Store, alert: &Alert, at_unix: i64) -> Result<()> {
    store.connection().execute(
        "INSERT INTO calendar_alerts (event_id, date, offset_min, dismissed_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (event_id, date, offset_min) DO UPDATE SET dismissed_at = excluded.dismissed_at",
        params![alert.event.id, alert.date.to_string(), alert.offset_min, at_unix],
    )?;
    Ok(())
}

pub fn snooze(store: &Store, alert: &Alert, until: PrimitiveDateTime) -> Result<()> {
    store.connection().execute(
        "INSERT INTO calendar_alerts (event_id, date, offset_min, snooze_until) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (event_id, date, offset_min) DO UPDATE SET snooze_until = excluded.snooze_until",
        params![alert.event.id, alert.date.to_string(), alert.offset_min, stamp(until)],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{add_event, enable, EventInput, Kind, Repeats};
    use minimal_feed_core::time::Month;

    fn at(day: u8, h: u8, m: u8) -> PrimitiveDateTime {
        let date = Date::from_calendar_date(2026, Month::November, day).unwrap();
        PrimitiveDateTime::new(date, Time::from_hms(h, m, 0).unwrap())
    }

    fn setup() -> (Store, Event, Event) {
        let mut s = Store::open_in_memory().unwrap();
        enable(&mut s).unwrap();
        let add = |title: &str, day: u8, time: &str| {
            let input = EventInput {
                kind: Kind::Deadline,
                title: title.into(),
                date: Date::from_calendar_date(2026, Month::November, day).unwrap(),
                time: time.into(),
                repeats: Repeats::Never,
                note: String::new(),
            };
            let (input, time) = input.validate().unwrap();
            add_event(&s, &input, time.as_deref(), 0).unwrap()
        };
        let deck = add("Deck", 18, "09:30");
        let visa = add("Visa", 21, "");
        set_reminders(&s, deck.id, &[1440, 0]).unwrap();
        set_reminders(&s, visa.id, &[60]).unwrap();
        (s, deck, visa)
    }

    #[test]
    fn next_fire_and_due() {
        let (s, deck, _) = setup();
        let now = at(16, 12, 0);
        assert_eq!(next_fire(&s, now).unwrap(), Some(at(17, 9, 30)));
        assert!(due(&s, now).unwrap().is_empty());
        let later = at(17, 9, 30);
        let d = due(&s, later).unwrap();
        assert_eq!(d.len(), 1);
        assert_eq!((d[0].event.id, d[0].offset_min), (deck.id, 1440));
        // The all-day event starts at 09:00, so 1 hour before is 08:00.
        assert_eq!(next_fire(&s, at(20, 12, 0)).unwrap(), Some(at(21, 8, 0)));
    }

    #[test]
    fn snooze_and_dismiss() {
        let (s, deck, _) = setup();
        let now = at(17, 10, 0);
        let alert = due(&s, now).unwrap().remove(0);
        snooze(&s, &alert, at(17, 11, 0)).unwrap();
        assert!(due(&s, now).unwrap().is_empty());
        assert_eq!(next_fire(&s, now).unwrap(), Some(at(17, 11, 0)));
        assert_eq!(due(&s, at(17, 11, 0)).unwrap().len(), 1);
        dismiss(&s, &alert, 1).unwrap();
        assert!(due(&s, at(17, 12, 0)).unwrap().is_empty());
        // The other reminder of the same event still comes.
        assert_eq!(next_fire(&s, at(17, 12, 0)).unwrap(), Some(at(18, 9, 30)));
        assert_eq!(reminders(&s, deck.id).unwrap(), [1440, 0]);
        assert_eq!(label(&[0, 1440]), "1 day before, At the time");
    }

    #[test]
    fn past_occurrences_do_not_fire() {
        let (s, _, _) = setup();
        assert!(due(&s, at(19, 8, 0)).unwrap().iter().all(|a| a.event.title != "Deck"));
        assert_eq!(from_stamp(stamp(at(16, 23, 59))), Some(at(16, 23, 59)));
    }
}
