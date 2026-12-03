//! Module switches and home-widget schedule rules (handover 15 and 18.3), kept in the settings table
//! as `module.<id>.enabled` and `module.<id>.rule`. A module that is off is not loaded at start-up.
//!
//! Rules: always, a set of weekdays, or every N days counted from a start date. ("Specific dates"
//! from the handover is not offered yet.)

use time::{Date, Duration};

use crate::week::Week;
use crate::{Result, Store};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    Always,
    /// One bit per weekday, bit 0 Monday.
    Weekdays(u8),
    /// Every `n` days, on `from` and every n-th day before or after it.
    EveryNDays { n: u32, from: Date },
}

pub const WEEKDAYS: u8 = 0b001_1111;

impl Rule {
    pub fn active(&self, date: Date) -> bool {
        match *self {
            Rule::Always => true,
            Rule::Weekdays(mask) => mask & (1 << date.weekday().number_days_from_monday()) != 0,
            Rule::EveryNDays { n, from } => (date - from).whole_days().rem_euclid(i64::from(n.max(1))) == 0,
        }
    }

    /// The next `count` days from `from` (inclusive) on which the rule is active, within a year.
    pub fn next_dates(&self, from: Date, count: usize) -> Vec<Date> {
        (0..366).map(|i| from + Duration::days(i)).filter(|d| self.active(*d)).take(count).collect()
    }

    /// "Mon, Tue, Thu" (in the week's order), "Weekdays" (its working days), "Every 2 days", "Always".
    pub fn summary(&self, week: Week) -> String {
        const NAMES: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
        match *self {
            Rule::Always => "Every day".into(),
            Rule::Weekdays(0b111_1111) => "Every day".into(),
            Rule::Weekdays(0) => "Never".into(),
            Rule::Weekdays(mask) if mask == week.workdays() => "Weekdays".into(),
            Rule::Weekdays(mask) if mask == week.off_mask() && mask.count_ones() > 1 => "Weekends".into(),
            Rule::Weekdays(mask) => week
                .days()
                .map(|d| d.number_days_from_monday())
                .filter(|i| mask & (1 << i) != 0)
                .map(|i| NAMES[i as usize])
                .collect::<Vec<_>>()
                .join(", "),
            Rule::EveryNDays { n: 1, .. } => "Every day".into(),
            Rule::EveryNDays { n, .. } => format!("Every {n} days"),
        }
    }

    fn encode(&self) -> String {
        match *self {
            Rule::Always => "always".into(),
            Rule::Weekdays(mask) => format!("weekdays:{mask}"),
            Rule::EveryNDays { n, from } => format!("every:{n}:{from}"),
        }
    }

    fn decode(s: &str) -> Option<Rule> {
        let mut parts = s.split(':');
        match parts.next()? {
            "always" => Some(Rule::Always),
            "weekdays" => Some(Rule::Weekdays(parts.next()?.parse::<u8>().ok()? & 0b111_1111)),
            "every" => {
                let n = parts.next()?.parse().ok().filter(|n| *n >= 1)?;
                Some(Rule::EveryNDays { n, from: crate::marks::parse_day(parts.next()?)? })
            }
            _ => None,
        }
    }
}

fn enabled_key(id: &str) -> String {
    format!("module.{id}.enabled")
}

fn rule_key(id: &str) -> String {
    format!("module.{id}.rule")
}

/// Modules are on unless turned off.
pub fn enabled(store: &Store, id: &str) -> bool {
    store.setting(&enabled_key(id)).ok().flatten().as_deref() != Some("0")
}

pub fn set_enabled(store: &Store, id: &str, on: bool) -> Result<()> {
    store.set_setting(&enabled_key(id), if on { "1" } else { "0" })
}

/// The saved rule, or `default`.
pub fn rule(store: &Store, id: &str, default: Rule) -> Rule {
    store.setting(&rule_key(id)).ok().flatten().and_then(|s| Rule::decode(&s)).unwrap_or(default)
}

pub fn set_rule(store: &Store, id: &str, rule: Rule) -> Result<()> {
    store.set_setting(&rule_key(id), &rule.encode())
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::Month;

    fn d(day: u8) -> Date {
        Date::from_calendar_date(2026, Month::November, day).unwrap()
    }

    #[test]
    fn rules_and_summaries() {
        // 16 Nov 2026 is a Monday.
        assert!(Rule::Weekdays(WEEKDAYS).active(d(16)));
        assert!(!Rule::Weekdays(WEEKDAYS).active(d(21)));
        let every2 = Rule::EveryNDays { n: 2, from: d(16) };
        assert_eq!(every2.next_dates(d(13), 3), [d(14), d(16), d(18)]);
        assert_eq!(Rule::Weekdays(0b000_1011).summary(Week::Western), "Mon, Tue, Thu");
        assert_eq!(every2.summary(Week::Western), "Every 2 days");
        // Saturday first; its working days are Saturday to Thursday.
        assert_eq!(Rule::Weekdays(0b010_0011).summary(Week::MiddleEast), "Sat, Mon, Tue");
        assert_eq!(Rule::Weekdays(Week::MiddleEast.workdays()).summary(Week::MiddleEast), "Weekdays");
        assert_eq!(Rule::Weekdays(WEEKDAYS).summary(Week::Western), "Weekdays");
        assert_eq!(Rule::Weekdays(0b110_0000).summary(Week::Western), "Weekends");
    }

    #[test]
    fn stored_per_module() {
        let s = Store::open_in_memory().unwrap();
        assert!(enabled(&s, "focus"));
        set_enabled(&s, "focus", false).unwrap();
        assert!(!enabled(&s, "focus"));
        assert!(enabled(&s, "workouts"));
        assert_eq!(rule(&s, "focus", Rule::Always), Rule::Always);
        let r = Rule::EveryNDays { n: 3, from: d(2) };
        set_rule(&s, "focus", r).unwrap();
        assert_eq!(rule(&s, "focus", Rule::Always), r);
        set_rule(&s, "focus", Rule::Weekdays(5)).unwrap();
        assert_eq!(rule(&s, "focus", Rule::Always), Rule::Weekdays(5));
    }
}
