//! Focus timer module (handover sections 15 and 18.6, Figma "Focus Timer"): a work/break timer
//! with a daily streak.
//!
//! [`Timer`] is pure state: remaining time is derived from the wall clock, so the UI can redraw
//! once a second (only while running and visible) and a late tick never drifts. A finished work
//! phase starts the break on its own; a finished break stops at a fresh work phase. Each phase that
//! starts is a row in `focus_sessions`, marked completed when it runs out (not when skipped or
//! reset). Owns the `focus_` tables and nothing else.

use minimal_feed_core::rusqlite::params;
use minimal_feed_core::{Result, Store};

pub const MODULE: &str = "focus";

/// Settings keys for the split, in minutes (handover 15: 30 / 5 by default).
pub const WORK_SETTING: &str = "focus.work_min";
pub const BREAK_SETTING: &str = "focus.break_min";
pub const DEFAULT_WORK_MIN: u32 = 30;
pub const DEFAULT_BREAK_MIN: u32 = 5;
/// What clicking the split cycles through.
/// The dial's shortcuts for each phase.
pub const WORK_CHOICES: [u32; 3] = [20, 30, 45];
pub const BREAK_CHOICES: [u32; 3] = [5, 10, 15];
/// The dial goes round once in an hour, so it sets 1 to 60 minutes.
pub const DIAL_MAX: u32 = 60;

const MIGRATIONS: &[&str] = &[r#"
CREATE TABLE focus_sessions (
    id          INTEGER PRIMARY KEY,
    kind        TEXT NOT NULL,
    planned_min INTEGER NOT NULL,
    started_at  INTEGER NOT NULL,
    day         TEXT NOT NULL,
    ended_at    INTEGER,
    completed   INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX focus_sessions_done ON focus_sessions (kind, completed, day);
"#];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Work,
    Break,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Work => "work",
            Phase::Break => "break",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Phase::Work => "Focus",
            Phase::Break => "Break",
        }
    }
}

/// What happened on a call that moved the timer on. The caller records it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// A phase began running from its full length: start a session row.
    Started(Phase),
    /// The running phase ran out: complete its row. The break may start right after (`Started`).
    Finished(Phase),
    /// The phase was skipped or reset before it ran out: end its row, not completed.
    Abandoned(Phase),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Timer {
    pub phase: Phase,
    pub work_ms: i64,
    pub break_ms: i64,
    /// Set while running: when the phase runs out (wall clock, ms).
    ends_at: Option<i64>,
    /// Time left while paused.
    left_ms: i64,
    /// Whether the phase has started (a row exists), even if paused now.
    begun: bool,
}

impl Timer {
    pub fn new(work_min: u32, break_min: u32) -> Self {
        let work_ms = work_min.max(1) as i64 * 60_000;
        Timer { phase: Phase::Work, work_ms, break_ms: break_min.max(1) as i64 * 60_000, ends_at: None, left_ms: work_ms, begun: false }
    }

    fn full(&self, phase: Phase) -> i64 {
        match phase {
            Phase::Work => self.work_ms,
            Phase::Break => self.break_ms,
        }
    }

    pub fn running(&self) -> bool {
        self.ends_at.is_some()
    }

    /// The phase has started (running or paused): its length and the phase are fixed until it ends.
    pub fn begun(&self) -> bool {
        self.begun
    }

    /// When the running phase runs out (wall clock, ms).
    pub fn ends_at(&self) -> Option<i64> {
        self.ends_at
    }

    /// Picks the phase to run next, full length. Only before it has begun; returns whether it changed.
    pub fn set_phase(&mut self, phase: Phase) -> bool {
        if self.begun || self.phase == phase {
            return false;
        }
        self.enter(phase);
        true
    }

    pub fn remaining_ms(&self, now: i64) -> i64 {
        self.ends_at.map_or(self.left_ms, |end| (end - now).max(0))
    }

    /// Share of the phase still left, 1 → 0 (the dial).
    pub fn left_fraction(&self, now: i64) -> f32 {
        self.remaining_ms(now) as f32 / self.full(self.phase) as f32
    }

    /// "25:00", rounded up so the last second shows "00:01" rather than "00:00".
    pub fn clock(&self, now: i64) -> String {
        let secs = (self.remaining_ms(now) + 999) / 1000;
        format!("{:02}:{:02}", secs / 60, secs % 60)
    }

    /// Starts or resumes.
    pub fn start(&mut self, now: i64) -> Vec<Event> {
        if self.running() {
            return Vec::new();
        }
        self.ends_at = Some(now + self.left_ms);
        if self.begun {
            Vec::new()
        } else {
            self.begun = true;
            vec![Event::Started(self.phase)]
        }
    }

    pub fn pause(&mut self, now: i64) {
        if self.running() {
            self.left_ms = self.remaining_ms(now);
            self.ends_at = None;
        }
    }

    fn enter(&mut self, phase: Phase) {
        self.phase = phase;
        self.left_ms = self.full(phase);
        self.ends_at = None;
        self.begun = false;
    }

    /// Call on each tick and when the phase-end timer fires. A finished work phase starts the break
    /// at the moment work ended; a finished break stops at a fresh work phase.
    pub fn tick(&mut self, now: i64) -> Vec<Event> {
        let Some(end) = self.ends_at.filter(|end| now >= *end) else { return Vec::new() };
        let done = self.phase;
        let mut events = vec![Event::Finished(done)];
        match done {
            Phase::Work => {
                self.enter(Phase::Break);
                events.extend(self.start(end));
            }
            Phase::Break => self.enter(Phase::Work),
        }
        events
    }

    /// Ends this phase early and moves to the next one, stopped.
    pub fn skip(&mut self) -> Vec<Event> {
        let events = if self.begun { vec![Event::Abandoned(self.phase)] } else { Vec::new() };
        self.enter(match self.phase {
            Phase::Work => Phase::Break,
            Phase::Break => Phase::Work,
        });
        events
    }

    /// Back to a full work phase, stopped.
    pub fn reset(&mut self) -> Vec<Event> {
        let events = if self.begun { vec![Event::Abandoned(self.phase)] } else { Vec::new() };
        self.enter(Phase::Work);
        events
    }

    /// New split; applies to the current phase only while it has not begun.
    pub fn set_split(&mut self, work_min: u32, break_min: u32) {
        self.work_ms = work_min.max(1) as i64 * 60_000;
        self.break_ms = break_min.max(1) as i64 * 60_000;
        if !self.begun {
            self.left_ms = self.full(self.phase);
        }
    }
}

/// Runs the module's migrations. Call once when the module is enabled.
pub fn enable(store: &mut Store) -> Result<()> {
    store.migrate_module(MODULE, MIGRATIONS)
}

fn minutes(store: &Store, key: &str, default: u32) -> u32 {
    store.setting(key).ok().flatten().and_then(|v| v.parse().ok()).filter(|m| (1..=180).contains(m)).unwrap_or(default)
}

/// (work, break) minutes.
pub fn split(store: &Store) -> (u32, u32) {
    (minutes(store, WORK_SETTING, DEFAULT_WORK_MIN), minutes(store, BREAK_SETTING, DEFAULT_BREAK_MIN))
}

pub fn set_split(store: &Store, work_min: u32, break_min: u32) -> Result<()> {
    store.set_setting(WORK_SETTING, &work_min.clamp(1, 180).to_string())?;
    store.set_setting(BREAK_SETTING, &break_min.clamp(1, 180).to_string())
}

/// The next value after `current` in `choices`, wrapping (an unknown value goes to the first).
pub fn next_choice(choices: &[u32], current: u32) -> u32 {
    choices.iter().position(|c| *c == current).map_or(choices[0], |i| choices[(i + 1) % choices.len()])
}

/// Starts a session row. `day` is the local date (`YYYY-MM-DD`) it counts for.
pub fn start_session(store: &Store, phase: Phase, planned_min: u32, started_at: i64, day: &str) -> Result<i64> {
    store.connection().execute(
        "INSERT INTO focus_sessions (kind, planned_min, started_at, day) VALUES (?1, ?2, ?3, ?4)",
        params![phase.as_str(), planned_min, started_at, day],
    )?;
    Ok(store.connection().last_insert_rowid())
}

pub fn end_session(store: &Store, id: i64, completed: bool, ended_at: i64) -> Result<()> {
    store.connection().execute(
        "UPDATE focus_sessions SET ended_at = ?2, completed = ?3 WHERE id = ?1 AND ended_at IS NULL",
        params![id, ended_at, completed],
    )?;
    Ok(())
}

/// Days with at least one completed work session, newest first.
pub fn focus_days(store: &Store) -> Result<Vec<String>> {
    let mut stmt = store.connection().prepare_cached(
        "SELECT DISTINCT day FROM focus_sessions WHERE kind = 'work' AND completed = 1 ORDER BY day DESC",
    )?;
    let rows = stmt.query_map([], |r| r.get(0))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Completed work sessions on `day`.
pub fn done_on(store: &Store, day: &str) -> Result<u32> {
    Ok(store.connection().query_row(
        "SELECT COUNT(*) FROM focus_sessions WHERE kind = 'work' AND completed = 1 AND day = ?1",
        [day],
        |r| r.get(0),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60_000;

    #[test]
    fn a_new_timer_shows_the_full_work_phase() {
        let t = Timer::new(30, 5);
        assert_eq!((t.phase, t.running(), t.clock(0)), (Phase::Work, false, "30:00".into()));
        assert_eq!(t.left_fraction(0), 1.0);
    }

    #[test]
    fn start_pause_resume_keeps_the_time_left() {
        let mut t = Timer::new(30, 5);
        assert_eq!(t.start(0), [Event::Started(Phase::Work)]);
        // 19:59.5 left shows as 20:00 (rounded up).
        assert_eq!(t.clock(10 * MIN + 500), "20:00");
        t.pause(10 * MIN);
        assert_eq!(t.clock(99 * MIN), "20:00");
        // Resuming is not a new session.
        assert!(t.start(50 * MIN).is_empty());
        assert_eq!(t.clock(55 * MIN), "15:00");
        assert_eq!(t.clock(70 * MIN - 1), "00:01");
    }

    #[test]
    fn work_runs_into_the_break_which_stops_at_work() {
        let mut t = Timer::new(30, 5);
        t.start(0);
        assert!(t.tick(29 * MIN).is_empty());
        // A late tick: the break started when work ended, not when the tick came.
        assert_eq!(t.tick(31 * MIN), [Event::Finished(Phase::Work), Event::Started(Phase::Break)]);
        assert_eq!((t.phase, t.running(), t.clock(31 * MIN)), (Phase::Break, true, "04:00".into()));
        assert_eq!(t.tick(35 * MIN), [Event::Finished(Phase::Break)]);
        assert_eq!((t.phase, t.running(), t.clock(40 * MIN)), (Phase::Work, false, "30:00".into()));
    }

    #[test]
    fn skip_and_reset_abandon_only_begun_phases() {
        let mut t = Timer::new(30, 5);
        assert!(t.skip().is_empty());
        assert_eq!(t.phase, Phase::Break);
        assert!(t.skip().is_empty());
        t.start(0);
        assert_eq!(t.skip(), [Event::Abandoned(Phase::Work)]);
        assert_eq!((t.phase, t.running()), (Phase::Break, false));
        t.start(MIN);
        t.pause(2 * MIN);
        assert_eq!(t.reset(), [Event::Abandoned(Phase::Break)]);
        assert_eq!((t.phase, t.clock(0)), (Phase::Work, "30:00".into()));
    }

    #[test]
    fn a_new_split_waits_for_the_next_phase_once_begun() {
        let mut t = Timer::new(30, 5);
        t.set_split(25, 5);
        assert_eq!(t.clock(0), "25:00");
        t.start(0);
        t.set_split(50, 10);
        assert_eq!(t.clock(MIN), "24:00");
        t.skip();
        assert_eq!(t.clock(0), "10:00");
        assert_eq!(next_choice(&WORK_CHOICES, 30), 45);
        assert_eq!(next_choice(&WORK_CHOICES, 45), 20);
        assert_eq!(next_choice(&BREAK_CHOICES, 7), 5);
    }

    #[test]
    fn sessions_and_days_are_recorded() {
        let mut s = Store::open_in_memory().unwrap();
        enable(&mut s).unwrap();
        assert_eq!(split(&s), (30, 5));
        set_split(&s, 25, 10).unwrap();
        assert_eq!(split(&s), (25, 10));
        let a = start_session(&s, Phase::Work, 25, 1, "2026-11-14").unwrap();
        end_session(&s, a, true, 2).unwrap();
        let b = start_session(&s, Phase::Work, 25, 3, "2026-11-16").unwrap();
        end_session(&s, b, false, 4).unwrap();
        let c = start_session(&s, Phase::Break, 10, 5, "2026-11-16").unwrap();
        end_session(&s, c, true, 6).unwrap();
        let d = start_session(&s, Phase::Work, 25, 7, "2026-11-16").unwrap();
        end_session(&s, d, true, 8).unwrap();
        // Ending twice changes nothing.
        end_session(&s, d, false, 9).unwrap();
        assert_eq!(focus_days(&s).unwrap(), ["2026-11-16", "2026-11-14"]);
        assert_eq!(done_on(&s, "2026-11-16").unwrap(), 1);
    }

    #[test]
    fn phase_changes_only_before_it_begins() {
        let mut t = Timer::new(30, 5);
        assert!(t.set_phase(Phase::Break));
        assert_eq!((t.phase, t.remaining_ms(0)), (Phase::Break, 5 * 60_000));
        assert!(!t.set_phase(Phase::Break));
        t.start(0);
        assert!(t.begun() && t.ends_at() == Some(5 * 60_000));
        assert!(!t.set_phase(Phase::Work));
        t.pause(1000);
        assert!(!t.set_phase(Phase::Work) && t.begun());
    }
}
