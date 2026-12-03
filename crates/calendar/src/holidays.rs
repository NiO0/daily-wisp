//! National holidays for the country the user picked (onboarding or Settings · Week). They come from
//! Google Calendar's public holiday feeds (an iCalendar file per country, no key needed) and are kept in
//! `calendar_holidays`, so the calendars show them offline. Fetching is the app's job (it owns the HTTP
//! client and the threads); this module only knows the countries, parses the feed and stores the days.
//!
//! Google's feed ids are not ISO codes ("en.sa" is South Africa, Saudi Arabia is "en.saudiarabian"), so
//! every country here was checked by hand against the feed's "Holidays in <country>" line (19 Nov 2026).

use minimal_feed_core::{Result, Store};
use minimal_feed_core::marks::parse_day;
use minimal_feed_core::time::{Date, Duration, Month};

/// Settings key: the ISO 3166 code of the chosen country, or "" for no holidays.
pub const COUNTRY_KEY: &str = "calendar.country";
/// Settings key: unix seconds of the last good fetch, and the country it was for ("SA:1763560000").
const FETCHED_KEY: &str = "calendar.holidays_fetched";
/// The feeds cover several years either side; a monthly refresh picks up moved dates (lunar holidays).
pub const REFRESH_SECS: i64 = 30 * 24 * 3600;
/// A day of a multi-day entry is stored on its own, at most this many.
const MAX_SPAN_DAYS: i64 = 14;

/// (ISO code, name, Google feed id), by name.
pub const COUNTRIES: &[(&str, &str, &str)] = &[
    ("DZ", "Algeria", "dz"),
    ("AU", "Australia", "australian"),
    ("BH", "Bahrain", "bh"),
    ("CA", "Canada", "canadian"),
    ("CN", "China", "china"),
    ("EG", "Egypt", "eg"),
    ("FR", "France", "french"),
    ("DE", "Germany", "german"),
    ("IN", "India", "indian"),
    ("IR", "Iran", "ir"),
    ("IQ", "Iraq", "iq"),
    ("IT", "Italy", "italian"),
    ("JP", "Japan", "japanese"),
    ("JO", "Jordan", "jo"),
    ("KW", "Kuwait", "kw"),
    ("LB", "Lebanon", "lb"),
    ("LY", "Libya", "ly"),
    ("MA", "Morocco", "ma"),
    ("NL", "Netherlands", "dutch"),
    ("OM", "Oman", "om"),
    ("PK", "Pakistan", "pk"),
    ("QA", "Qatar", "qa"),
    ("RU", "Russia", "russian"),
    ("SA", "Saudi Arabia", "saudiarabian"),
    ("KR", "South Korea", "south_korea"),
    ("ES", "Spain", "spain"),
    ("SD", "Sudan", "sd"),
    ("SY", "Syria", "sy"),
    ("TN", "Tunisia", "tn"),
    ("TR", "Turkey", "turkish"),
    ("AE", "United Arab Emirates", "ae"),
    ("GB", "United Kingdom", "uk"),
    ("US", "United States", "usa"),
    ("YE", "Yemen", "ye"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holiday {
    pub date: Date,
    pub title: String,
}

/// The index in [`COUNTRIES`] of an ISO code, any case.
pub fn index_of(code: &str) -> Option<usize> {
    COUNTRIES.iter().position(|(c, _, _)| c.eq_ignore_ascii_case(code))
}

pub fn name_of(code: &str) -> Option<&'static str> {
    index_of(code).map(|i| COUNTRIES[i].1)
}

/// The iCalendar feed for an ISO code, if the country is supported.
pub fn feed_url(code: &str) -> Option<String> {
    let id = COUNTRIES[index_of(code)?].2;
    Some(format!("https://calendar.google.com/calendar/ical/en.{id}%23holiday%40group.v.calendar.google.com/public/basic.ics"))
}

/// The chosen country's code: `None` before anyone chose (the app then guesses from the OS region),
/// `Some("")` when holidays are switched off.
pub fn country(store: &Store) -> Result<Option<String>> {
    store.setting(COUNTRY_KEY)
}

/// Saves the choice ("" for none). A different country drops the old one's days and forces a fetch.
pub fn set_country(store: &Store, code: &str) -> Result<()> {
    let code = code.to_ascii_uppercase();
    if store.setting(COUNTRY_KEY)?.as_deref() != Some(code.as_str()) {
        store.connection().execute("DELETE FROM calendar_holidays WHERE country <> ?1", [&code])?;
        store.set_setting(FETCHED_KEY, "")?;
    }
    store.set_setting(COUNTRY_KEY, &code)
}

/// Whether the chosen country's days should be fetched now: never fetched, or the last fetch is old.
pub fn needs_fetch(store: &Store, now: i64) -> Result<Option<String>> {
    let Some(code) = country(store)?.filter(|c| index_of(c).is_some()) else { return Ok(None) };
    let fetched = store.setting(FETCHED_KEY)?.unwrap_or_default();
    let fresh = fetched
        .split_once(':')
        .filter(|(c, _)| *c == code)
        .and_then(|(_, t)| t.parse::<i64>().ok())
        .is_some_and(|t| now - t < REFRESH_SECS && t <= now);
    Ok((!fresh).then_some(code))
}

/// Replaces a country's days with a fresh feed's and records the fetch time.
pub fn store_fetched(store: &Store, code: &str, days: &[Holiday], now: i64) -> Result<()> {
    let tx = store.connection().unchecked_transaction()?;
    tx.execute("DELETE FROM calendar_holidays WHERE country = ?1", [code])?;
    {
        let mut stmt = tx.prepare("INSERT OR IGNORE INTO calendar_holidays (country, date, title) VALUES (?1, ?2, ?3)")?;
        for h in days {
            stmt.execute((code, h.date.to_string(), &h.title))?;
        }
    }
    tx.commit()?;
    store.set_setting(FETCHED_KEY, &format!("{code}:{now}"))
}

/// The chosen country's holidays in `from..=to`, by date then title.
pub fn between(store: &Store, from: Date, to: Date) -> Result<Vec<Holiday>> {
    let Some(code) = country(store)?.filter(|c| !c.is_empty()) else { return Ok(Vec::new()) };
    let mut stmt = store.connection().prepare_cached(
        "SELECT date, title FROM calendar_holidays WHERE country = ?1 AND date >= ?2 AND date <= ?3 ORDER BY date, title",
    )?;
    let rows = stmt.query_map((code, from.to_string(), to.to_string()), |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut out = Vec::new();
    for row in rows {
        let (date, title) = row?;
        if let Some(date) = parse_day(&date) {
            out.push(Holiday { date, title });
        }
    }
    Ok(out)
}


/// "20260923" -> a date.
fn parse_basic(s: &str) -> Option<Date> {
    let s = s.get(..8)?;
    let y = s[..4].parse().ok()?;
    let m = Month::try_from(s[4..6].parse::<u8>().ok()?).ok()?;
    let d = s[6..8].parse().ok()?;
    Date::from_calendar_date(y, m, d).ok()
}

/// iCalendar text escapes: "\," "\;" "\n" "\\".
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') | Some('N') => out.push(' '),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// The public holidays of an iCalendar feed. Google labels each entry "Public holiday" or "Observance"
/// in its DESCRIPTION; observances (Halloween, Daylight Saving) are left out. Some feeds (Saudi Arabia)
/// label everything "Observance", Eid included: those keep every entry. Lines folded with a leading space
/// are joined first; an entry spanning several days (DTEND is exclusive) gives one holiday per day.
pub fn parse_ics(text: &str) -> Vec<Holiday> {
    let all = parse_entries(text);
    let public = all.iter().any(|(_, public)| *public);
    let mut out: Vec<Holiday> = all.into_iter().filter(|(_, p)| *p || !public).map(|(h, _)| h).collect();
    out.sort_by(|a, b| (a.date, &a.title).cmp(&(b.date, &b.title)));
    out.dedup();
    out
}

/// Every entry, with whether it is labelled a public holiday.
fn parse_entries(text: &str) -> Vec<(Holiday, bool)> {
    let mut lines: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        match (line.strip_prefix(' ').or_else(|| line.strip_prefix('\t')), lines.last_mut()) {
            (Some(rest), Some(last)) => last.push_str(rest),
            _ => lines.push(line.to_string()),
        }
    }
    let mut out = Vec::new();
    let (mut start, mut end, mut title, mut public): (Option<Date>, Option<Date>, Option<String>, bool) =
        (None, None, None, false);
    for line in &lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        // "DTSTART;VALUE=DATE" -> "DTSTART"
        let name = name.split(';').next().unwrap_or(name);
        match name {
            "BEGIN" if value == "VEVENT" => (start, end, title, public) = (None, None, None, false),
            "DTSTART" => start = parse_basic(value),
            "DTEND" => end = parse_basic(value),
            "SUMMARY" => title = Some(unescape(value).trim().to_string()),
            "DESCRIPTION" => public = value.starts_with("Public holiday"),
            "END" if value == "VEVENT" => {
                if let (Some(s), Some(t)) = (start, title.take().filter(|t| !t.is_empty())) {
                    let days = end.map(|e| (e - s).whole_days()).unwrap_or(1).clamp(1, MAX_SPAN_DAYS);
                    for i in 0..days {
                        out.push((Holiday { date: s + Duration::days(i), title: t.clone() }, public));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u8, day: u8) -> Date {
        Date::from_calendar_date(y, Month::try_from(m).unwrap(), day).unwrap()
    }

    fn store() -> Store {
        let mut s = Store::open_in_memory().unwrap();
        crate::enable(&mut s).unwrap();
        s
    }

    const FEED: &str = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nDTSTART;VALUE=DATE:20260923\r\nDTEND;VALUE=DATE:20260924\r\nDESCRIPTION:Observance\\nTo hide observances\\, go to Google Calendar Setting\r\n s > Holidays in Saudi Arabia\r\nSUMMARY:Saudi National Day\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nDTSTART;VALUE=DATE:20260320\r\nDTEND;VALUE=DATE:20260322\r\nSUMMARY:Eid al-Fitr\\, first days\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nDTSTART;VALUE=DATE:20260101\r\nSUMMARY:\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    #[test]
    fn parses_folded_lines_spans_and_escapes() {
        let got = parse_ics(FEED);
        assert_eq!(
            got,
            vec![
                Holiday { date: d(2026, 3, 20), title: "Eid al-Fitr, first days".into() },
                Holiday { date: d(2026, 3, 21), title: "Eid al-Fitr, first days".into() },
                Holiday { date: d(2026, 9, 23), title: "Saudi National Day".into() },
            ]
        );
    }

    #[test]
    fn observances_drop_out_when_the_feed_labels_public_holidays() {
        let feed = "BEGIN:VEVENT\nDTSTART;VALUE=DATE:20261126\nDESCRIPTION:Public holiday\nSUMMARY:Thanksgiving Day\nEND:VEVENT\nBEGIN:VEVENT\nDTSTART;VALUE=DATE:20261031\nDESCRIPTION:Observance\\nTo hide observances\nSUMMARY:Halloween\nEND:VEVENT\n";
        let got = parse_ics(feed);
        assert_eq!(got, vec![Holiday { date: d(2026, 11, 26), title: "Thanksgiving Day".into() }]);
    }

    #[test]
    fn country_table_is_sorted_and_unique() {
        assert!(COUNTRIES.windows(2).all(|w| w[0].1 < w[1].1));
        assert_eq!(feed_url("sa").unwrap().matches("saudiarabian").count(), 1);
        assert!(feed_url("XX").is_none());
    }

    #[test]
    fn fetch_is_due_when_new_old_or_for_another_country() {
        let s = store();
        assert_eq!(needs_fetch(&s, 1000).unwrap(), None);
        set_country(&s, "sa").unwrap();
        assert_eq!(needs_fetch(&s, 1000).unwrap().as_deref(), Some("SA"));
        store_fetched(&s, "SA", &parse_ics(FEED), 1000).unwrap();
        assert_eq!(needs_fetch(&s, 1000 + 60).unwrap(), None);
        assert_eq!(needs_fetch(&s, 1000 + REFRESH_SECS).unwrap().as_deref(), Some("SA"));
        set_country(&s, "JO").unwrap();
        assert_eq!(needs_fetch(&s, 1000 + 60).unwrap().as_deref(), Some("JO"));
        assert!(between(&s, d(2026, 1, 1), d(2026, 12, 31)).unwrap().is_empty());
    }

    #[test]
    fn between_reads_only_the_chosen_country() {
        let s = store();
        set_country(&s, "SA").unwrap();
        store_fetched(&s, "SA", &parse_ics(FEED), 1000).unwrap();
        let got = between(&s, d(2026, 9, 1), d(2026, 9, 30)).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].title, "Saudi National Day");
        set_country(&s, "").unwrap();
        assert!(between(&s, d(2026, 9, 1), d(2026, 9, 30)).unwrap().is_empty());
    }
}
