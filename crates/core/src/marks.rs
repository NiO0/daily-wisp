//! Day marks: what a module shows on calendar days it does not own (handover 15 and 18.2). The
//! Workouts module marks training days, the Tasks module due tasks. The Calendar module asks every
//! [`MarkSource`] the app hands it, so it never queries another module's tables (18.3).

use time::Date;

use crate::{Result, Store};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkKind {
    /// Sets were logged that day (green dot).
    WorkoutDone,
    /// A planned training day in the past with nothing logged (red dot).
    WorkoutMissed,
    /// A training day from today on.
    WorkoutPlanned,
    /// An open task due that day; `work` picks the work colour over lifestyle.
    Task { work: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayMark {
    pub date: Date,
    pub kind: MarkKind,
    /// "Workout", or the task's title.
    pub title: String,
    /// "3 exercises", "Task · Work".
    pub detail: String,
}

/// Implemented by modules that put marks on calendar days.
pub trait MarkSource {
    /// Marks for `from..=to`. `today` separates missed days from planned ones.
    fn marks(&self, store: &Store, from: Date, to: Date, today: Date) -> Result<Vec<DayMark>>;
}

/// Parses a local date stored as `YYYY-MM-DD` (how modules keep days).
pub fn parse_day(s: &str) -> Option<Date> {
    let mut parts = s.splitn(3, '-').map(str::parse::<i32>);
    let (y, m, d) = (parts.next()?.ok()?, parts.next()?.ok()?, parts.next()?.ok()?);
    Date::from_calendar_date(y, time::Month::try_from(u8::try_from(m).ok()?).ok()?, u8::try_from(d).ok()?).ok()
}
