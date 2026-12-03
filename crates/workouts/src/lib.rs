//! Workouts module (handover sections 15, 18 and 19): the exercises of the plan and the sets logged
//! against them.
//!
//! Every exercise has a set count, a rep range, a tempo and one difficulty setting. The difficulty is
//! whatever makes the movement harder without changing the exercise: a weight, an angle, a harder
//! variation, or doing it one side at a time. Owns the `workouts_` tables in the shared SQLite file
//! and nothing else.
//!
//! Each logged set keeps a copy of the tempo and difficulty that applied when it was done, so editing
//! the exercise later never rewrites history (handover 19.3).

use minimal_feed_core::rusqlite::{params, OptionalExtension, Row};
use minimal_feed_core::{Result, Store};

pub mod marks;
pub mod progression;
pub mod stats;
pub use progression::{Proposal, Rule, StepKind, Target};

pub const MODULE: &str = "workouts";

const MIGRATIONS: &[&str] = &[r#"
CREATE TABLE workouts_exercises (
    id         INTEGER PRIMARY KEY,
    name       TEXT NOT NULL,
    sets       INTEGER NOT NULL,
    rep_min    INTEGER NOT NULL,
    rep_max    INTEGER NOT NULL,
    tempo      TEXT NOT NULL DEFAULT '',
    difficulty_kind TEXT NOT NULL DEFAULT 'none',
    difficulty TEXT NOT NULL DEFAULT '',
    position   INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    removed_at INTEGER
);
CREATE TABLE workouts_sets (
    id          INTEGER PRIMARY KEY,
    exercise_id INTEGER NOT NULL REFERENCES workouts_exercises(id),
    day         TEXT NOT NULL,
    set_no      INTEGER NOT NULL,
    reps        INTEGER NOT NULL,
    tempo       TEXT NOT NULL,
    difficulty_kind TEXT NOT NULL,
    difficulty  TEXT NOT NULL,
    logged_at   INTEGER NOT NULL
);
CREATE INDEX workouts_sets_by_exercise ON workouts_sets (exercise_id, day, set_no);
CREATE INDEX workouts_sets_by_day ON workouts_sets (day);
"#, r#"
-- Training days, one bit per weekday (bit 0 Monday). Existing exercises keep every day.
ALTER TABLE workouts_exercises ADD COLUMN days INTEGER NOT NULL DEFAULT 127;
"#, r#"
-- Progression rule (progression.rs) and the log of every target change.
ALTER TABLE workouts_exercises ADD COLUMN step_kind TEXT NOT NULL DEFAULT 'reps';
ALTER TABLE workouts_exercises ADD COLUMN step_sessions INTEGER NOT NULL DEFAULT 2;
ALTER TABLE workouts_exercises ADD COLUMN weight_step REAL NOT NULL DEFAULT 2.5;
ALTER TABLE workouts_exercises ADD COLUMN levels TEXT NOT NULL DEFAULT '';
CREATE TABLE workouts_events (
    id           INTEGER PRIMARY KEY,
    exercise_id  INTEGER NOT NULL REFERENCES workouts_exercises(id),
    at           INTEGER NOT NULL,
    day          TEXT NOT NULL,
    kind         TEXT NOT NULL,
    reason       TEXT NOT NULL,
    b_sets INTEGER NOT NULL, b_rep_min INTEGER NOT NULL, b_rep_max INTEGER NOT NULL,
    b_kind TEXT NOT NULL, b_difficulty TEXT NOT NULL, b_levels TEXT NOT NULL,
    a_sets INTEGER NOT NULL, a_rep_min INTEGER NOT NULL, a_rep_max INTEGER NOT NULL,
    a_kind TEXT NOT NULL, a_difficulty TEXT NOT NULL, a_levels TEXT NOT NULL,
    undone_at    INTEGER
);
CREATE INDEX workouts_events_by_exercise ON workouts_events (exercise_id, at);
"#];

pub const MAX_SETS: u32 = 10;
pub const MAX_REPS: u32 = 200;

/// Training days as bits, bit 0 Monday to bit 6 Sunday.
pub type Days = u8;
pub const EVERY_DAY: Days = 0b111_1111;

/// Whether `days` includes the weekday (0 Monday .. 6 Sunday).
pub fn on_day(days: Days, weekday: u8) -> bool {
    weekday < 7 && days & (1 << weekday) != 0
}

/// What makes the exercise harder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DifficultyKind {
    /// Plain movement, nothing added.
    None,
    /// Added load, e.g. "10" (kg) or "10 kg dumbbell".
    Weight,
    /// Body or bench angle, e.g. "30" (degrees) or "feet elevated".
    Angle,
    /// A harder version of the movement, e.g. "Diamond" or "Archer".
    Variation,
    /// One arm or one leg at a time, e.g. "One arm".
    OneSide,
    /// Anything else, e.g. "weighted vest" or "on rings".
    Other,
}

impl DifficultyKind {
    /// In the order the UI lists them.
    pub const ALL: [DifficultyKind; 6] = [
        DifficultyKind::None,
        DifficultyKind::Weight,
        DifficultyKind::Angle,
        DifficultyKind::Variation,
        DifficultyKind::OneSide,
        DifficultyKind::Other,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            DifficultyKind::None => "none",
            DifficultyKind::Weight => "weight",
            DifficultyKind::Angle => "angle",
            DifficultyKind::Variation => "variation",
            DifficultyKind::OneSide => "one_side",
            DifficultyKind::Other => "other",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|k| *k == self).unwrap_or(0)
    }

    pub fn from_index(i: usize) -> Self {
        Self::ALL.get(i).copied().unwrap_or(DifficultyKind::None)
    }
}

/// The short tag shown next to the exercise name. A bare number gets its unit: "10" with Weight is
/// "10 kg", "30" with Angle is "30°". An empty one-side value reads "One side".
pub fn difficulty_label(kind: DifficultyKind, value: &str) -> String {
    let value = value.trim();
    let number = value.replace(',', ".").parse::<f64>().is_ok();
    match kind {
        DifficultyKind::None => String::new(),
        DifficultyKind::Weight if number => format!("{value} kg"),
        DifficultyKind::Angle if number => format!("{value}°"),
        DifficultyKind::OneSide if value.is_empty() => "One side".into(),
        _ => value.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Exercise {
    pub id: i64,
    pub name: String,
    pub sets: u32,
    pub rep_min: u32,
    pub rep_max: u32,
    /// Free text, usually seconds down-pause-up-pause: "3-1-1" or "3-1-1-0".
    pub tempo: String,
    pub difficulty_kind: DifficultyKind,
    pub difficulty: String,
    pub days: Days,
    pub rule: Rule,
}

impl Exercise {
    pub fn difficulty_label(&self) -> String {
        difficulty_label(self.difficulty_kind, &self.difficulty)
    }

    /// "3 × 6–10", or "3 × 8" when the range is one number.
    pub fn target_label(&self) -> String {
        if self.rep_min == self.rep_max {
            format!("{} × {}", self.sets, self.rep_min)
        } else {
            format!("{} × {}–{}", self.sets, self.rep_min, self.rep_max)
        }
    }
}

/// What the add / edit form sends. [`ExerciseInput::validate`] cleans it up.
#[derive(Debug, Clone, PartialEq)]
pub struct ExerciseInput {
    pub name: String,
    pub sets: u32,
    pub rep_min: u32,
    pub rep_max: u32,
    pub tempo: String,
    pub difficulty_kind: DifficultyKind,
    pub difficulty: String,
    pub days: Days,
    pub rule: Rule,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputError {
    NoName,
    /// Weight, angle, variation and other need a value; none and one-side do not.
    NoDifficulty,
    NoDays,
    /// A weight step needs the difficulty to be a weight given as a number.
    WeightNotNumber,
    BadWeightStep,
}

impl std::fmt::Display for InputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            InputError::NoName => "Give the exercise a name.",
            InputError::NoDifficulty => "Fill in the difficulty, or pick None.",
            InputError::NoDays => "Pick at least one training day.",
            InputError::WeightNotNumber => "To add weight, set the difficulty to Weight with a number, like 10.",
            InputError::BadWeightStep => "The weight step must be a number above 0.",
        })
    }
}

impl ExerciseInput {
    /// Trims the text, keeps sets in 1..=10 and reps in 1..=200, and swaps a reversed rep range.
    pub fn validate(mut self) -> std::result::Result<Self, InputError> {
        self.name = self.name.trim().to_string();
        self.tempo = self.tempo.trim().to_string();
        self.difficulty = self.difficulty.trim().to_string();
        if self.name.is_empty() {
            return Err(InputError::NoName);
        }
        let needs_value = !matches!(self.difficulty_kind, DifficultyKind::None | DifficultyKind::OneSide);
        if needs_value && self.difficulty.is_empty() {
            return Err(InputError::NoDifficulty);
        }
        self.days &= EVERY_DAY;
        if self.days == 0 {
            return Err(InputError::NoDays);
        }
        if self.difficulty_kind == DifficultyKind::None {
            self.difficulty.clear();
        }
        self.sets = self.sets.clamp(1, MAX_SETS);
        self.rep_min = self.rep_min.clamp(1, MAX_REPS);
        self.rep_max = self.rep_max.clamp(1, MAX_REPS);
        if self.rep_min > self.rep_max {
            std::mem::swap(&mut self.rep_min, &mut self.rep_max);
        }
        self.rule.sessions = self.rule.sessions.clamp(1, progression::MAX_SESSIONS);
        self.rule.levels = self.rule.levels.iter().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        if self.rule.step == StepKind::Weight {
            if self.difficulty_kind != DifficultyKind::Weight || progression::parse_number(&self.difficulty).is_none() {
                return Err(InputError::WeightNotNumber);
            }
            if !(self.rule.weight_step > 0.0 && self.rule.weight_step <= 100.0) {
                return Err(InputError::BadWeightStep);
            }
        }
        Ok(self)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LoggedSet {
    pub id: i64,
    pub exercise_id: i64,
    /// Local date, `YYYY-MM-DD`.
    pub day: String,
    /// 1-based.
    pub set_no: u32,
    pub reps: u32,
    /// The exercise's tempo and difficulty when the set was logged.
    pub tempo: String,
    pub difficulty_kind: DifficultyKind,
    pub difficulty: String,
    pub logged_at: i64,
}

const EXERCISE_COLUMNS: &str = "id, name, sets, rep_min, rep_max, tempo, difficulty_kind, difficulty, days,
    step_kind, step_sessions, weight_step, levels";
const SET_COLUMNS: &str = "id, exercise_id, day, set_no, reps, tempo, difficulty_kind, difficulty, logged_at";

fn row_to_exercise(row: &Row) -> minimal_feed_core::rusqlite::Result<Exercise> {
    let kind: String = row.get(6)?;
    Ok(Exercise {
        id: row.get(0)?,
        name: row.get(1)?,
        sets: row.get(2)?,
        rep_min: row.get(3)?,
        rep_max: row.get(4)?,
        tempo: row.get(5)?,
        difficulty_kind: DifficultyKind::parse(&kind).unwrap_or(DifficultyKind::Other),
        difficulty: row.get(7)?,
        days: row.get(8)?,
        rule: Rule {
            step: StepKind::parse(&row.get::<_, String>(9)?).unwrap_or(StepKind::Reps),
            sessions: row.get(10)?,
            weight_step: row.get(11)?,
            levels: progression::levels_from_db(&row.get::<_, String>(12)?),
        },
    })
}

fn row_to_set(row: &Row) -> minimal_feed_core::rusqlite::Result<LoggedSet> {
    let kind: String = row.get(6)?;
    Ok(LoggedSet {
        id: row.get(0)?,
        exercise_id: row.get(1)?,
        day: row.get(2)?,
        set_no: row.get(3)?,
        reps: row.get(4)?,
        tempo: row.get(5)?,
        difficulty_kind: DifficultyKind::parse(&kind).unwrap_or(DifficultyKind::Other),
        difficulty: row.get(7)?,
        logged_at: row.get(8)?,
    })
}

/// Runs the module's migrations. Call once when the module is enabled.
pub fn enable(store: &mut Store) -> Result<()> {
    store.migrate_module(MODULE, MIGRATIONS)
}

/// The exercises in the plan, in the order they were added.
pub fn list_exercises(store: &Store) -> Result<Vec<Exercise>> {
    let mut stmt = store.connection().prepare_cached(&format!(
        "SELECT {EXERCISE_COLUMNS} FROM workouts_exercises WHERE removed_at IS NULL ORDER BY position, id"
    ))?;
    let rows = stmt.query_map([], row_to_exercise)?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Also finds removed exercises, so old logs keep their name.
pub fn get_exercise(store: &Store, id: i64) -> Result<Option<Exercise>> {
    Ok(store
        .connection()
        .query_row(&format!("SELECT {EXERCISE_COLUMNS} FROM workouts_exercises WHERE id = ?1"), [id], row_to_exercise)
        .optional()?)
}

/// Adds an exercise at the end of the plan. Pass input through [`ExerciseInput::validate`] first.
pub fn add_exercise(store: &Store, input: &ExerciseInput, now: i64) -> Result<Exercise> {
    let conn = store.connection();
    conn.execute(
        "INSERT INTO workouts_exercises
             (name, sets, rep_min, rep_max, tempo, difficulty_kind, difficulty, days,
              step_kind, step_sessions, weight_step, levels, position, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
                 (SELECT COALESCE(MAX(position), 0) + 1 FROM workouts_exercises), ?13)",
        params![
            input.name,
            input.sets,
            input.rep_min,
            input.rep_max,
            input.tempo,
            input.difficulty_kind.as_str(),
            input.difficulty,
            input.days,
            input.rule.step.as_str(),
            input.rule.sessions,
            input.rule.weight_step,
            progression::levels_to_db(&input.rule.levels),
            now
        ],
    )?;
    Ok(get_exercise(store, conn.last_insert_rowid())?.expect("row just inserted"))
}

/// Changes the exercise from now on; sets already logged keep what applied then. A changed target
/// (sets, rep range or difficulty) is logged as an "edited" change on `day`, so later sessions are
/// judged against the new one. Returns false if the id does not exist or was removed.
pub fn update_exercise(store: &Store, id: i64, input: &ExerciseInput, now: i64, day: &str) -> Result<bool> {
    let Some(old) = get_exercise(store, id)?.filter(|_| is_active(store, id).unwrap_or(false)) else {
        return Ok(false);
    };
    let tx = store.connection().unchecked_transaction()?;
    store.connection().execute(
        "UPDATE workouts_exercises
         SET name = ?2, sets = ?3, rep_min = ?4, rep_max = ?5, tempo = ?6, difficulty_kind = ?7, difficulty = ?8,
             days = ?9, step_kind = ?10, step_sessions = ?11, weight_step = ?12, levels = ?13
         WHERE id = ?1",
        params![
            id,
            input.name,
            input.sets,
            input.rep_min,
            input.rep_max,
            input.tempo,
            input.difficulty_kind.as_str(),
            input.difficulty,
            input.days,
            input.rule.step.as_str(),
            input.rule.sessions,
            input.rule.weight_step,
            progression::levels_to_db(&input.rule.levels)
        ],
    )?;
    let before = Target::of(&old);
    let after = Target {
        sets: input.sets,
        rep_min: input.rep_min,
        rep_max: input.rep_max,
        difficulty_kind: input.difficulty_kind,
        difficulty: input.difficulty.clone(),
        levels: input.rule.levels.clone(),
    };
    // Only the target counts; a new list of levels alone changes nothing about past sessions.
    let without_levels = |t: &Target| Target { levels: Vec::new(), ..t.clone() };
    if without_levels(&before) != without_levels(&after) {
        let change = progression::Change {
            kind: progression::EventKind::Edited,
            reason: "Changed by hand",
            before: &before,
            after: &after,
        };
        progression::record(store, id, change, now, day)?;
    }
    tx.commit()?;
    Ok(true)
}

fn is_active(store: &Store, id: i64) -> Result<bool> {
    Ok(store
        .connection()
        .query_row("SELECT removed_at IS NULL FROM workouts_exercises WHERE id = ?1", [id], |r| r.get(0))
        .optional()?
        .unwrap_or(false))
}

/// Takes the exercise out of the plan. Its logged sets stay.
pub fn remove_exercise(store: &Store, id: i64, now: i64) -> Result<bool> {
    let n = store.connection().execute(
        "UPDATE workouts_exercises SET removed_at = ?2 WHERE id = ?1 AND removed_at IS NULL",
        params![id, now],
    )?;
    Ok(n > 0)
}

/// The exercises of the session on `day` (weekday 0 Monday .. 6 Sunday), in plan order: the ones
/// planned for that weekday, plus any with a set logged that day (a session done on another day).
/// `also` adds the exercises planned for another weekday ("train anyway" on a rest day).
pub fn session(store: &Store, day: &str, weekday: u8, also: Option<u8>) -> Result<Vec<Exercise>> {
    let mut stmt = store.connection().prepare_cached(&format!(
        "SELECT {EXERCISE_COLUMNS} FROM workouts_exercises e
         WHERE removed_at IS NULL
           AND (days & ?2 != 0 OR days & ?3 != 0
                OR EXISTS (SELECT 1 FROM workouts_sets s WHERE s.exercise_id = e.id AND s.day = ?1))
         ORDER BY position, id"
    ))?;
    let bit = |w: Option<u8>| w.filter(|w| *w < 7).map_or(0, |w| 1i64 << w);
    let rows = stmt.query_map(params![day, bit(Some(weekday)), bit(also)], row_to_exercise)?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// The days in `from..=to` (`YYYY-MM-DD`) with at least one set logged, in order.
pub fn trained_days(store: &Store, from: &str, to: &str) -> Result<Vec<String>> {
    let mut stmt = store
        .connection()
        .prepare_cached("SELECT DISTINCT day FROM workouts_sets WHERE day BETWEEN ?1 AND ?2 ORDER BY day")?;
    let rows = stmt.query_map([from, to], |r| r.get(0))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Every set logged on `day`, by exercise then set number.
pub fn sets_on(store: &Store, day: &str) -> Result<Vec<LoggedSet>> {
    let mut stmt = store.connection().prepare_cached(&format!(
        "SELECT {SET_COLUMNS} FROM workouts_sets WHERE day = ?1 ORDER BY exercise_id, set_no"
    ))?;
    let rows = stmt.query_map([day], row_to_set)?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Reps of each set from the last day before `day` the exercise was done ("Last time: 10, 10, 9").
/// Empty when the target changed since, because those reps were at another level.
pub fn last_time(store: &Store, exercise_id: i64, day: &str) -> Result<Vec<u32>> {
    let since = progression::last_change_at(store, exercise_id)?;
    let mut stmt = store.connection().prepare_cached(
        "SELECT reps FROM workouts_sets
         WHERE exercise_id = ?1 AND logged_at > ?3 AND day = (
             SELECT MAX(day) FROM workouts_sets WHERE exercise_id = ?1 AND day < ?2)
         ORDER BY set_no",
    )?;
    let rows = stmt.query_map(params![exercise_id, day, since], |r| r.get(0))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Logs the next set of the exercise on `day` with the exercise's current tempo and difficulty.
/// Sets past the planned count are allowed (an extra set). Returns None if the exercise is gone.
pub fn log_set(store: &Store, exercise_id: i64, day: &str, reps: u32, now: i64) -> Result<Option<LoggedSet>> {
    let Some(ex) = get_exercise(store, exercise_id)? else { return Ok(None) };
    let conn = store.connection();
    conn.execute(
        "INSERT INTO workouts_sets (exercise_id, day, set_no, reps, tempo, difficulty_kind, difficulty, logged_at)
         VALUES (?1, ?2,
                 (SELECT COALESCE(MAX(set_no), 0) + 1 FROM workouts_sets WHERE exercise_id = ?1 AND day = ?2),
                 ?3, ?4, ?5, ?6, ?7)",
        params![
            exercise_id,
            day,
            reps.min(MAX_REPS),
            ex.tempo,
            ex.difficulty_kind.as_str(),
            ex.difficulty,
            now
        ],
    )?;
    let id = conn.last_insert_rowid();
    Ok(conn
        .query_row(&format!("SELECT {SET_COLUMNS} FROM workouts_sets WHERE id = ?1"), [id], row_to_set)
        .optional()?)
}

/// Removes the last set logged for the exercise on `day` (undo). Returns false if there was none.
pub fn unlog_last_set(store: &Store, exercise_id: i64, day: &str) -> Result<bool> {
    let n = store.connection().execute(
        "DELETE FROM workouts_sets WHERE id = (
             SELECT id FROM workouts_sets WHERE exercise_id = ?1 AND day = ?2 ORDER BY set_no DESC LIMIT 1)",
        params![exercise_id, day],
    )?;
    Ok(n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        let mut s = Store::open_in_memory().unwrap();
        enable(&mut s).unwrap();
        s
    }

    fn input(name: &str) -> ExerciseInput {
        ExerciseInput {
            name: name.into(),
            sets: 3,
            rep_min: 6,
            rep_max: 10,
            tempo: "3-1-1".into(),
            difficulty_kind: DifficultyKind::Variation,
            difficulty: "Diamond".into(),
            days: EVERY_DAY,
            rule: Rule::default(),
        }
    }

    #[test]
    fn session_is_the_weekday_plan_plus_what_was_logged_that_day() {
        let s = store();
        let mon_thu = add_exercise(&s, &ExerciseInput { days: 0b000_1001, ..input("Push-ups") }, 1).unwrap();
        let tue = add_exercise(&s, &ExerciseInput { days: 0b000_0010, ..input("Squat") }, 2).unwrap();
        let names = |v: Vec<Exercise>| v.into_iter().map(|e| e.name).collect::<Vec<_>>();
        assert_eq!(names(session(&s, "2026-11-16", 0, None).unwrap()), ["Push-ups"]);
        assert_eq!(names(session(&s, "2026-11-19", 3, None).unwrap()), ["Push-ups"]);
        assert!(session(&s, "2026-11-15", 6, None).unwrap().is_empty());
        // Training anyway on Sunday with Tuesday's plan, then a set logged keeps it in the session.
        assert_eq!(names(session(&s, "2026-11-15", 6, Some(1)).unwrap()), ["Squat"]);
        log_set(&s, tue.id, "2026-11-15", 8, 3).unwrap();
        assert_eq!(names(session(&s, "2026-11-15", 6, None).unwrap()), ["Squat"]);
        // Removed exercises leave the session even with sets that day.
        log_set(&s, mon_thu.id, "2026-11-16", 8, 4).unwrap();
        remove_exercise(&s, mon_thu.id, 5).unwrap();
        assert!(session(&s, "2026-11-16", 0, None).unwrap().is_empty());
        assert!(on_day(0b000_1001, 3) && !on_day(0b000_1001, 1) && !on_day(EVERY_DAY, 7));
    }

    #[test]
    fn trained_days_lists_each_day_once() {
        let s = store();
        let ex = add_exercise(&s, &input("Rows"), 1).unwrap();
        for day in ["2026-11-08", "2026-11-10", "2026-11-10", "2026-11-12", "2026-11-17"] {
            log_set(&s, ex.id, day, 8, 1).unwrap();
        }
        assert_eq!(trained_days(&s, "2026-11-09", "2026-11-15").unwrap(), ["2026-11-10", "2026-11-12"]);
    }

    #[test]
    fn labels_add_units_to_bare_numbers() {
        assert_eq!(difficulty_label(DifficultyKind::Weight, "10"), "10 kg");
        assert_eq!(difficulty_label(DifficultyKind::Weight, "12,5"), "12,5 kg");
        assert_eq!(difficulty_label(DifficultyKind::Weight, "10 kg dumbbell"), "10 kg dumbbell");
        assert_eq!(difficulty_label(DifficultyKind::Angle, "30"), "30°");
        assert_eq!(difficulty_label(DifficultyKind::Angle, "Feet elevated"), "Feet elevated");
        assert_eq!(difficulty_label(DifficultyKind::OneSide, ""), "One side");
        assert_eq!(difficulty_label(DifficultyKind::OneSide, "One leg"), "One leg");
        assert_eq!(difficulty_label(DifficultyKind::None, "ignored"), "");
    }

    #[test]
    fn target_label_collapses_a_single_number() {
        let s = store();
        let ex = add_exercise(&s, &input("Push-ups"), 1).unwrap();
        assert_eq!(ex.target_label(), "3 × 6–10");
        let fixed = ExerciseInput { rep_min: 8, rep_max: 8, ..input("Rows") };
        assert_eq!(add_exercise(&s, &fixed, 2).unwrap().target_label(), "3 × 8");
    }

    #[test]
    fn validate_cleans_and_refuses() {
        let v = ExerciseInput { name: "  Squat ".into(), sets: 40, rep_min: 12, rep_max: 0, ..input("") }
            .validate()
            .unwrap();
        assert_eq!((v.name.as_str(), v.sets, v.rep_min, v.rep_max), ("Squat", MAX_SETS, 1, 12));
        assert_eq!(input(" ").validate(), Err(InputError::NoName));
        let blank = ExerciseInput { difficulty_kind: DifficultyKind::Weight, difficulty: " ".into(), ..input("x") };
        assert_eq!(blank.validate(), Err(InputError::NoDifficulty));
        let one_side = ExerciseInput { difficulty_kind: DifficultyKind::OneSide, difficulty: "".into(), ..input("x") };
        assert!(one_side.validate().is_ok());
        let none = ExerciseInput { difficulty_kind: DifficultyKind::None, ..input("x") }.validate().unwrap();
        assert_eq!(none.difficulty, "");
        assert_eq!(ExerciseInput { days: 0b1000_0000, ..input("x") }.validate(), Err(InputError::NoDays));
    }

    #[test]
    fn exercises_round_trip_in_order_and_removed_ones_leave_the_plan() {
        let s = store();
        let a = add_exercise(&s, &input("Pull-ups"), 1).unwrap();
        let b = add_exercise(&s, &ExerciseInput { difficulty_kind: DifficultyKind::Angle, difficulty: "30".into(), ..input("Rows") }, 2).unwrap();
        assert_eq!(b.difficulty_kind, DifficultyKind::Angle);
        assert_eq!(list_exercises(&s).unwrap(), [a.clone(), b.clone()]);
        assert!(remove_exercise(&s, a.id, 3).unwrap());
        assert_eq!(list_exercises(&s).unwrap(), [b]);
        assert_eq!(get_exercise(&s, a.id).unwrap().unwrap().name, "Pull-ups");
        assert!(!update_exercise(&s, a.id, &input("again"), 4, "2026-11-15").unwrap());
    }

    #[test]
    fn sets_number_themselves_and_keep_the_difficulty_they_were_done_at() {
        let s = store();
        let ex = add_exercise(&s, &input("Push-ups"), 1).unwrap();
        log_set(&s, ex.id, "2026-11-14", 10, 1).unwrap();
        log_set(&s, ex.id, "2026-11-14", 9, 2).unwrap();
        let harder = ExerciseInput { difficulty: "Archer".into(), tempo: "4-1-1".into(), ..input("Push-ups") };
        update_exercise(&s, ex.id, &harder, 2, "2026-11-14").unwrap();
        let first = log_set(&s, ex.id, "2026-11-15", 6, 3).unwrap().unwrap();
        assert_eq!((first.set_no, first.difficulty.as_str(), first.tempo.as_str()), (1, "Archer", "4-1-1"));

        let old = sets_on(&s, "2026-11-14").unwrap();
        assert_eq!(old.iter().map(|x| (x.set_no, x.reps)).collect::<Vec<_>>(), [(1, 10), (2, 9)]);
        assert!(old.iter().all(|x| x.difficulty == "Diamond" && x.tempo == "3-1-1"));
        // The level changed after those sets, so they no longer count as "last time".
        assert!(last_time(&s, ex.id, "2026-11-15").unwrap().is_empty());
        assert!(last_time(&s, ex.id, "2026-11-14").unwrap().is_empty());
    }

    #[test]
    fn last_time_survives_edits_that_keep_the_target() {
        let s = store();
        let ex = add_exercise(&s, &input("Push-ups"), 1).unwrap();
        log_set(&s, ex.id, "2026-11-14", 10, 2).unwrap();
        log_set(&s, ex.id, "2026-11-14", 9, 3).unwrap();
        let renamed = ExerciseInput { name: "Diamond push-ups".into(), tempo: "4-1-1".into(), ..input("") };
        update_exercise(&s, ex.id, &renamed, 4, "2026-11-14").unwrap();
        assert_eq!(last_time(&s, ex.id, "2026-11-15").unwrap(), [10, 9]);
        assert!(progression::events(&s, ex.id).unwrap().is_empty());
    }

    #[test]
    fn unlog_removes_only_the_last_set_of_that_day() {
        let s = store();
        let ex = add_exercise(&s, &input("Squat"), 1).unwrap();
        log_set(&s, ex.id, "2026-11-14", 8, 1).unwrap();
        log_set(&s, ex.id, "2026-11-15", 8, 2).unwrap();
        log_set(&s, ex.id, "2026-11-15", 7, 3).unwrap();
        assert!(unlog_last_set(&s, ex.id, "2026-11-15").unwrap());
        assert_eq!(sets_on(&s, "2026-11-15").unwrap().len(), 1);
        assert_eq!(sets_on(&s, "2026-11-14").unwrap().len(), 1);
        let again = log_set(&s, ex.id, "2026-11-15", 9, 4).unwrap().unwrap();
        assert_eq!(again.set_no, 2);
        assert!(log_set(&s, 999, "2026-11-15", 9, 5).unwrap().is_none());
    }

    #[test]
    fn enable_is_idempotent() {
        let mut s = store();
        enable(&mut s).unwrap();
    }
}
