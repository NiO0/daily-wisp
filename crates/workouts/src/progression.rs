//! Progressive overload (handover 19.2 and 19.3): each exercise carries a rule, stored as data, for
//! what "harder" means, and the app proposes the step instead of applying it.
//!
//! - **Success:** every planned set at the top of the rep range in the last N sessions → propose the
//!   rule's step (more reps, an extra set, the next level, or more weight).
//! - **Failure:** two sessions in a row below the bottom of the range (or short of sets) → propose
//!   going back to the target before the last step. One miss just holds.
//! - Sessions only count after the last change, so they are judged against the target that applied.
//!   A session still in progress today does not count until all its sets are logged.
//!
//! Every change is an event in `workouts_events` with its reason and the target before and after:
//! applied or eased (undoable while no set has been logged since), held, or edited by hand.

use minimal_feed_core::rusqlite::{params, OptionalExtension, Row};
use minimal_feed_core::{Result, Store};

use crate::{difficulty_label, get_exercise, DifficultyKind, Exercise, MAX_REPS, MAX_SETS};

pub const MAX_SESSIONS: u32 = 4;
/// How far "Add reps" moves the range: 6–10 becomes 8–12.
pub const REP_STEP: u32 = 2;

/// What happens when every set reaches the top of the range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    /// Move the rep range up by [`REP_STEP`].
    Reps,
    /// Add a set.
    Set,
    /// The next level from the exercise's list (a harder variation, angle, tempo…).
    Level,
    /// Add the rule's weight step to a numeric weight.
    Weight,
}

impl StepKind {
    pub const ALL: [StepKind; 4] = [StepKind::Reps, StepKind::Set, StepKind::Level, StepKind::Weight];

    pub fn as_str(self) -> &'static str {
        match self {
            StepKind::Reps => "reps",
            StepKind::Set => "set",
            StepKind::Level => "level",
            StepKind::Weight => "weight",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|k| *k == self).unwrap_or(0)
    }

    pub fn from_index(i: usize) -> Self {
        Self::ALL.get(i).copied().unwrap_or(StepKind::Reps)
    }

    /// A sensible step for a kind of difficulty: weight adds weight, a variation moves to the next one.
    pub fn default_for(kind: DifficultyKind) -> Self {
        match kind {
            DifficultyKind::Weight => StepKind::Weight,
            DifficultyKind::Variation | DifficultyKind::Angle | DifficultyKind::OneSide => StepKind::Level,
            DifficultyKind::None | DifficultyKind::Other => StepKind::Reps,
        }
    }
}

/// The progression rule of one exercise.
#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    pub step: StepKind,
    /// Sessions in a row at the top before the step is proposed (1..=4).
    pub sessions: u32,
    /// Kilograms added by a weight step.
    pub weight_step: f64,
    /// The next levels, easiest first. A level step moves to the first and drops it from the list.
    pub levels: Vec<String>,
}

impl Default for Rule {
    fn default() -> Self {
        Rule { step: StepKind::Reps, sessions: 2, weight_step: 2.5, levels: Vec::new() }
    }
}

impl Rule {
    /// "Next level after 2 sessions at the top"
    pub fn describe(&self) -> String {
        let step = match self.step {
            StepKind::Reps => format!("+{REP_STEP} reps"),
            StepKind::Set => "a set".into(),
            StepKind::Level => "next level".into(),
            StepKind::Weight => format!("+{} kg", format_number(self.weight_step)),
        };
        let n = self.sessions;
        format!("Rule: {step} after {n} session{} at the top", if n == 1 { "" } else { "s" })
    }
}

/// Levels typed as one line, separated by `;` or new lines.
pub fn parse_levels(text: &str) -> Vec<String> {
    text.split([';', '\n']).map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect()
}

pub(crate) fn levels_to_db(levels: &[String]) -> String {
    levels.join("\n")
}

pub(crate) fn levels_from_db(s: &str) -> Vec<String> {
    s.lines().filter(|l| !l.is_empty()).map(String::from).collect()
}

/// "12", "12.5": no trailing zeros.
pub fn format_number(n: f64) -> String {
    let s = format!("{:.2}", n);
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

pub(crate) fn parse_number(s: &str) -> Option<f64> {
    s.trim().replace(',', ".").parse::<f64>().ok().filter(|n| n.is_finite())
}

/// The part of an exercise that progression changes.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub sets: u32,
    pub rep_min: u32,
    pub rep_max: u32,
    pub difficulty_kind: DifficultyKind,
    pub difficulty: String,
    pub levels: Vec<String>,
}

impl Target {
    pub fn of(ex: &Exercise) -> Self {
        Target {
            sets: ex.sets,
            rep_min: ex.rep_min,
            rep_max: ex.rep_max,
            difficulty_kind: ex.difficulty_kind,
            difficulty: ex.difficulty.clone(),
            levels: ex.rule.levels.clone(),
        }
    }

    /// "Diamond, 3 × 6–10", or "3 × 6–10" with no difficulty.
    pub fn label(&self) -> String {
        let reps = if self.rep_min == self.rep_max {
            format!("{} × {}", self.sets, self.rep_min)
        } else {
            format!("{} × {}–{}", self.sets, self.rep_min, self.rep_max)
        };
        match difficulty_label(self.difficulty_kind, &self.difficulty) {
            d if d.is_empty() => reps,
            d => format!("{d}, {reps}"),
        }
    }

    /// The target after one step of the rule, or None when the rule cannot go further (no level
    /// left, at the set or rep cap, or a weight that is not a number).
    pub fn step(&self, rule: &Rule) -> Option<Target> {
        let mut next = self.clone();
        match rule.step {
            StepKind::Reps => {
                if self.rep_max + REP_STEP > MAX_REPS {
                    return None;
                }
                next.rep_min += REP_STEP;
                next.rep_max += REP_STEP;
            }
            StepKind::Set => {
                if self.sets >= MAX_SETS {
                    return None;
                }
                next.sets += 1;
            }
            StepKind::Level => {
                let (first, rest) = self.levels.split_first()?;
                next.difficulty = first.clone();
                next.levels = rest.to_vec();
                if next.difficulty_kind == DifficultyKind::None {
                    next.difficulty_kind = DifficultyKind::Variation;
                }
            }
            StepKind::Weight => {
                let w = parse_number(&self.difficulty)?;
                next.difficulty = format_number(w + rule.weight_step);
                next.difficulty_kind = DifficultyKind::Weight;
            }
        }
        Some(next)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    /// A proposed step, applied.
    Applied,
    /// Went back to the target before the last step after two misses.
    Eased,
    /// Kept the target when a step was proposed.
    Held,
    /// Changed by hand in the form.
    Edited,
}

impl EventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EventKind::Applied => "applied",
            EventKind::Eased => "eased",
            EventKind::Held => "held",
            EventKind::Edited => "edited",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "applied" => EventKind::Applied,
            "eased" => EventKind::Eased,
            "held" => EventKind::Held,
            _ => EventKind::Edited,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub id: i64,
    pub exercise_id: i64,
    pub at: i64,
    /// Local date, `YYYY-MM-DD`.
    pub day: String,
    pub kind: EventKind,
    pub reason: String,
    pub before: Target,
    pub after: Target,
    pub undone_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Proposal {
    /// Every set at the top for enough sessions: move to `to`.
    Step { from: Target, to: Target, reason: String },
    /// At the top, but the rule has nowhere to go (no next level, or the weight is not a number).
    Stuck { reason: String },
    /// Missed twice: go back to the target before the last step.
    EaseBack { from: Target, to: Target, reason: String },
}

const EVENT_COLUMNS: &str = "id, exercise_id, at, day, kind, reason,
    b_sets, b_rep_min, b_rep_max, b_kind, b_difficulty, b_levels,
    a_sets, a_rep_min, a_rep_max, a_kind, a_difficulty, a_levels, undone_at";

fn target_at(row: &Row, i: usize) -> minimal_feed_core::rusqlite::Result<Target> {
    let kind: String = row.get(i + 3)?;
    let levels: String = row.get(i + 5)?;
    Ok(Target {
        sets: row.get(i)?,
        rep_min: row.get(i + 1)?,
        rep_max: row.get(i + 2)?,
        difficulty_kind: DifficultyKind::parse(&kind).unwrap_or(DifficultyKind::Other),
        difficulty: row.get(i + 4)?,
        levels: levels_from_db(&levels),
    })
}

fn row_to_event(row: &Row) -> minimal_feed_core::rusqlite::Result<Event> {
    let kind: String = row.get(4)?;
    Ok(Event {
        id: row.get(0)?,
        exercise_id: row.get(1)?,
        at: row.get(2)?,
        day: row.get(3)?,
        kind: EventKind::parse(&kind),
        reason: row.get(5)?,
        before: target_at(row, 6)?,
        after: target_at(row, 12)?,
        undone_at: row.get(18)?,
    })
}

/// One change to record: what kind, why, and the target before and after.
pub(crate) struct Change<'a> {
    pub kind: EventKind,
    pub reason: &'a str,
    pub before: &'a Target,
    pub after: &'a Target,
}

pub(crate) fn record(store: &Store, exercise_id: i64, change: Change, now: i64, day: &str) -> Result<()> {
    let Change { kind, reason, before, after } = change;
    store.connection().execute(
        "INSERT INTO workouts_events (exercise_id, at, day, kind, reason,
             b_sets, b_rep_min, b_rep_max, b_kind, b_difficulty, b_levels,
             a_sets, a_rep_min, a_rep_max, a_kind, a_difficulty, a_levels)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
        params![
            exercise_id,
            now,
            day,
            kind.as_str(),
            reason,
            before.sets,
            before.rep_min,
            before.rep_max,
            before.difficulty_kind.as_str(),
            before.difficulty,
            levels_to_db(&before.levels),
            after.sets,
            after.rep_min,
            after.rep_max,
            after.difficulty_kind.as_str(),
            after.difficulty,
            levels_to_db(&after.levels)
        ],
    )?;
    Ok(())
}

/// The exercise's changes, newest first (the "Changes" list).
pub fn events(store: &Store, exercise_id: i64) -> Result<Vec<Event>> {
    let mut stmt = store.connection().prepare_cached(&format!(
        "SELECT {EVENT_COLUMNS} FROM workouts_events WHERE exercise_id = ?1 ORDER BY at DESC, id DESC"
    ))?;
    let rows = stmt.query_map([exercise_id], row_to_event)?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

fn latest_event(store: &Store, exercise_id: i64, kinds: &[EventKind]) -> Result<Option<Event>> {
    Ok(events(store, exercise_id)?.into_iter().find(|e| e.undone_at.is_none() && kinds.contains(&e.kind)))
}

/// When the target last changed (applied, eased or edited), or 0. Sessions before it were done
/// against another target.
pub fn last_change_at(store: &Store, exercise_id: i64) -> Result<i64> {
    let kinds = [EventKind::Applied, EventKind::Eased, EventKind::Edited];
    Ok(latest_event(store, exercise_id, &kinds)?.map_or(0, |e| e.at))
}

/// Reps per session since `since` (logged_at), oldest day first.
fn sessions_since(store: &Store, exercise_id: i64, since: i64) -> Result<Vec<(String, Vec<u32>)>> {
    let mut stmt = store.connection().prepare_cached(
        "SELECT day, reps FROM workouts_sets WHERE exercise_id = ?1 AND logged_at > ?2 ORDER BY day, set_no",
    )?;
    let rows = stmt.query_map(params![exercise_id, since], |r| Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?)))?;
    let mut out: Vec<(String, Vec<u32>)> = Vec::new();
    for row in rows {
        let (day, reps) = row?;
        match out.last_mut() {
            Some((d, list)) if *d == day => list.push(reps),
            _ => out.push((day, vec![reps])),
        }
    }
    Ok(out)
}

/// What the rule suggests for the exercise now, judged on sessions up to and including `today`.
pub fn propose(store: &Store, ex: &Exercise, today: &str) -> Result<Option<Proposal>> {
    // Holds also restart the count, so a held step is asked again only after new sessions.
    let since = latest_event(store, ex.id, &[EventKind::Applied, EventKind::Eased, EventKind::Edited, EventKind::Held])?
        .map_or(0, |e| e.at);
    let planned = ex.sets as usize;
    // Today's session counts once all its planned sets are in.
    let sessions: Vec<Vec<u32>> = sessions_since(store, ex.id, since)?
        .into_iter()
        .filter(|(day, reps)| day.as_str() < today || (day == today && reps.len() >= planned))
        .map(|(_, reps)| reps)
        .collect();
    let top = |reps: &Vec<u32>| reps.len() >= planned && reps[..planned].iter().all(|r| *r >= ex.rep_max);
    let missed = |reps: &Vec<u32>| reps.len() < planned || reps[..planned].iter().any(|r| *r < ex.rep_min);

    let need = ex.rule.sessions.clamp(1, MAX_SESSIONS) as usize;
    if sessions.len() >= need && sessions[sessions.len() - need..].iter().all(top) {
        let n = need;
        let reason = format!(
            "All sets at {} for {n} session{}",
            ex.rep_max,
            if n == 1 { "" } else { "s" }
        );
        let from = Target::of(ex);
        return Ok(Some(match from.step(&ex.rule) {
            Some(to) => Proposal::Step { from, to, reason },
            None => Proposal::Stuck {
                reason: match ex.rule.step {
                    StepKind::Level => format!("{reason}. Add the next level to keep going."),
                    StepKind::Weight => format!("{reason}. Set the weight as a number to add weight."),
                    _ => format!("{reason}. The rule is at its limit; pick another step."),
                },
            },
        }));
    }
    if sessions.len() >= 2 && sessions[sessions.len() - 2..].iter().all(missed) {
        // Only an applied step can be eased back, and only if it is the latest change.
        let kinds = [EventKind::Applied, EventKind::Eased, EventKind::Edited];
        if let Some(last) = latest_event(store, ex.id, &kinds)?.filter(|e| e.kind == EventKind::Applied) {
            return Ok(Some(Proposal::EaseBack {
                from: Target::of(ex),
                to: last.before,
                reason: "Missed the target twice".into(),
            }));
        }
    }
    Ok(None)
}

fn write_target(store: &Store, exercise_id: i64, t: &Target) -> Result<()> {
    store.connection().execute(
        "UPDATE workouts_exercises SET sets = ?2, rep_min = ?3, rep_max = ?4, difficulty_kind = ?5,
             difficulty = ?6, levels = ?7
         WHERE id = ?1",
        params![
            exercise_id,
            t.sets,
            t.rep_min,
            t.rep_max,
            t.difficulty_kind.as_str(),
            t.difficulty,
            levels_to_db(&t.levels)
        ],
    )?;
    Ok(())
}

/// Applies the current proposal (a step or easing back), recomputed so a stale button cannot apply
/// an old one. Returns the new target, or None if nothing is proposed now.
pub fn apply(store: &Store, exercise_id: i64, today: &str, now: i64) -> Result<Option<Target>> {
    let Some(ex) = get_exercise(store, exercise_id)? else { return Ok(None) };
    let (kind, from, to, reason) = match propose(store, &ex, today)? {
        Some(Proposal::Step { from, to, reason }) => (EventKind::Applied, from, to, reason),
        Some(Proposal::EaseBack { from, to, reason }) => (EventKind::Eased, from, to, reason),
        _ => return Ok(None),
    };
    let tx = store.connection().unchecked_transaction()?;
    write_target(store, exercise_id, &to)?;
    record(store, exercise_id, Change { kind, reason: &reason, before: &from, after: &to }, now, today)?;
    tx.commit()?;
    Ok(Some(to))
}

/// Keeps the target for now; the proposal comes back after the next sessions.
pub fn hold(store: &Store, exercise_id: i64, today: &str, now: i64) -> Result<bool> {
    let Some(ex) = get_exercise(store, exercise_id)? else { return Ok(false) };
    let reason = match propose(store, &ex, today)? {
        Some(Proposal::Step { reason, .. } | Proposal::Stuck { reason } | Proposal::EaseBack { reason, .. }) => reason,
        None => return Ok(false),
    };
    let t = Target::of(&ex);
    record(store, exercise_id, Change { kind: EventKind::Held, reason: &reason, before: &t, after: &t }, now, today)?;
    Ok(true)
}

/// The latest applied or eased change, if it can still be undone: nothing logged since.
pub fn undoable(store: &Store, exercise_id: i64) -> Result<Option<Event>> {
    let kinds = [EventKind::Applied, EventKind::Eased, EventKind::Edited, EventKind::Held];
    let Some(last) = latest_event(store, exercise_id, &kinds)? else { return Ok(None) };
    if !matches!(last.kind, EventKind::Applied | EventKind::Eased) {
        return Ok(None);
    }
    let logged_since: bool = store
        .connection()
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM workouts_sets WHERE exercise_id = ?1 AND logged_at > ?2)",
            params![exercise_id, last.at],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(false);
    Ok((!logged_since).then_some(last))
}

/// Undoes the latest applied or eased change (see [`undoable`]). Returns the restored target.
pub fn undo(store: &Store, exercise_id: i64, now: i64) -> Result<Option<Target>> {
    let Some(last) = undoable(store, exercise_id)? else { return Ok(None) };
    let tx = store.connection().unchecked_transaction()?;
    write_target(store, exercise_id, &last.before)?;
    store.connection().execute("UPDATE workouts_events SET undone_at = ?2 WHERE id = ?1", params![last.id, now])?;
    tx.commit()?;
    Ok(Some(last.before))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{add_exercise, enable, log_set, update_exercise, ExerciseInput, EVERY_DAY};

    fn store() -> Store {
        let mut s = Store::open_in_memory().unwrap();
        enable(&mut s).unwrap();
        s
    }

    fn push_ups(s: &Store, rule: Rule) -> Exercise {
        let input = ExerciseInput {
            name: "Push-ups".into(),
            sets: 3,
            rep_min: 6,
            rep_max: 10,
            tempo: String::new(),
            difficulty_kind: DifficultyKind::Variation,
            difficulty: "Diamond".into(),
            days: EVERY_DAY,
            rule,
        };
        add_exercise(s, &input, 1).unwrap()
    }

    fn session(s: &Store, id: i64, day: &str, reps: &[u32], at: i64) {
        for (i, r) in reps.iter().enumerate() {
            log_set(s, id, day, *r, at + i as i64).unwrap();
        }
    }

    fn fresh(s: &Store, id: i64) -> Exercise {
        get_exercise(s, id).unwrap().unwrap()
    }

    fn level_rule() -> Rule {
        Rule { step: StepKind::Level, levels: vec!["Archer".into(), "One-arm".into()], ..Rule::default() }
    }

    #[test]
    fn steps_follow_the_rule() {
        let base = Target {
            sets: 3,
            rep_min: 6,
            rep_max: 10,
            difficulty_kind: DifficultyKind::Weight,
            difficulty: "10".into(),
            levels: vec!["Deficit".into()],
        };
        let rule = |step| Rule { step, ..Rule::default() };
        assert_eq!(base.step(&rule(StepKind::Reps)).unwrap().label(), "10 kg, 3 × 8–12");
        assert_eq!(base.step(&rule(StepKind::Set)).unwrap().label(), "10 kg, 4 × 6–10");
        assert_eq!(base.step(&rule(StepKind::Weight)).unwrap().label(), "12.5 kg, 3 × 6–10");
        let level = base.step(&rule(StepKind::Level)).unwrap();
        assert_eq!((level.difficulty.as_str(), level.levels.len()), ("Deficit", 0));
        assert!(level.step(&rule(StepKind::Level)).is_none());
        let words = Target { difficulty: "heavy".into(), ..base.clone() };
        assert!(words.step(&rule(StepKind::Weight)).is_none());
        assert!(Target { sets: MAX_SETS, ..base }.step(&rule(StepKind::Set)).is_none());
        assert_eq!(format_number(12.0), "12");
        assert_eq!(parse_levels(" Archer ; One-arm\n\n"), ["Archer", "One-arm"]);
    }

    #[test]
    fn top_of_the_range_for_enough_sessions_proposes_the_step() {
        let s = store();
        let ex = push_ups(&s, level_rule());
        session(&s, ex.id, "2026-11-10", &[10, 10, 10], 10);
        // One session at the top is not enough for a 2-session rule.
        assert_eq!(propose(&s, &fresh(&s, ex.id), "2026-11-11").unwrap(), None);
        // Today's session counts only once complete.
        session(&s, ex.id, "2026-11-12", &[10, 10], 20);
        assert_eq!(propose(&s, &fresh(&s, ex.id), "2026-11-12").unwrap(), None);
        session(&s, ex.id, "2026-11-12", &[11], 30);
        let Some(Proposal::Step { from, to, reason }) = propose(&s, &fresh(&s, ex.id), "2026-11-12").unwrap() else {
            panic!("expected a step");
        };
        assert_eq!((from.difficulty.as_str(), to.difficulty.as_str()), ("Diamond", "Archer"));
        assert_eq!(reason, "All sets at 10 for 2 sessions");
    }

    #[test]
    fn a_session_below_the_top_resets_the_count() {
        let s = store();
        let ex = push_ups(&s, level_rule());
        session(&s, ex.id, "2026-11-10", &[10, 10, 10], 10);
        session(&s, ex.id, "2026-11-12", &[10, 10, 9], 20);
        assert_eq!(propose(&s, &ex, "2026-11-13").unwrap(), None);
        session(&s, ex.id, "2026-11-14", &[10, 10, 10], 30);
        assert_eq!(propose(&s, &ex, "2026-11-15").unwrap(), None);
    }

    #[test]
    fn apply_changes_the_target_logs_it_and_can_be_undone_until_the_next_set() {
        let s = store();
        let ex = push_ups(&s, level_rule());
        session(&s, ex.id, "2026-11-10", &[10, 10, 10], 10);
        session(&s, ex.id, "2026-11-12", &[10, 10, 10], 20);
        let to = apply(&s, ex.id, "2026-11-13", 40).unwrap().unwrap();
        assert_eq!(to.difficulty, "Archer");
        let now = fresh(&s, ex.id);
        assert_eq!((now.difficulty.as_str(), now.rule.levels.clone()), ("Archer", vec!["One-arm".to_string()]));
        // Sessions before the change no longer count, and nothing is proposed twice.
        assert_eq!(propose(&s, &now, "2026-11-13").unwrap(), None);
        assert!(apply(&s, ex.id, "2026-11-13", 41).unwrap().is_none());
        let log = events(&s, ex.id).unwrap();
        assert_eq!((log[0].kind, log[0].before.difficulty.as_str()), (EventKind::Applied, "Diamond"));

        assert_eq!(undo(&s, ex.id, 50).unwrap().unwrap().difficulty, "Diamond");
        let back = fresh(&s, ex.id);
        assert_eq!(back.rule.levels, ["Archer", "One-arm"]);
        // Undone: the step is proposed again.
        assert!(matches!(propose(&s, &back, "2026-11-13").unwrap(), Some(Proposal::Step { .. })));

        apply(&s, ex.id, "2026-11-13", 60).unwrap().unwrap();
        session(&s, ex.id, "2026-11-14", &[6], 70);
        assert!(undoable(&s, ex.id).unwrap().is_none());
        assert!(undo(&s, ex.id, 80).unwrap().is_none());
    }

    #[test]
    fn hold_waits_for_new_sessions() {
        let s = store();
        let ex = push_ups(&s, Rule { sessions: 1, ..level_rule() });
        session(&s, ex.id, "2026-11-10", &[10, 10, 10], 10);
        assert!(hold(&s, ex.id, "2026-11-11", 20).unwrap());
        assert_eq!(propose(&s, &ex, "2026-11-11").unwrap(), None);
        assert!(!hold(&s, ex.id, "2026-11-11", 21).unwrap());
        session(&s, ex.id, "2026-11-12", &[10, 10, 10], 30);
        assert!(matches!(propose(&s, &ex, "2026-11-12").unwrap(), Some(Proposal::Step { .. })));
    }

    #[test]
    fn no_level_left_is_reported_instead_of_a_step() {
        let s = store();
        let ex = push_ups(&s, Rule { step: StepKind::Level, sessions: 1, ..Rule::default() });
        session(&s, ex.id, "2026-11-10", &[10, 10, 10], 10);
        let Some(Proposal::Stuck { reason }) = propose(&s, &ex, "2026-11-11").unwrap() else { panic!() };
        assert!(reason.contains("next level"));
        assert!(apply(&s, ex.id, "2026-11-11", 20).unwrap().is_none());
    }

    #[test]
    fn two_misses_after_a_step_propose_going_back() {
        let s = store();
        let ex = push_ups(&s, Rule { sessions: 1, ..level_rule() });
        session(&s, ex.id, "2026-11-10", &[10, 10, 10], 10);
        apply(&s, ex.id, "2026-11-11", 20).unwrap().unwrap();
        session(&s, ex.id, "2026-11-12", &[6, 5, 4], 30);
        // One miss holds.
        assert_eq!(propose(&s, &fresh(&s, ex.id), "2026-11-13").unwrap(), None);
        session(&s, ex.id, "2026-11-14", &[5, 5], 40);
        let Some(Proposal::EaseBack { to, .. }) = propose(&s, &fresh(&s, ex.id), "2026-11-15").unwrap() else {
            panic!("expected ease back");
        };
        assert_eq!(to.difficulty, "Diamond");
        assert_eq!(apply(&s, ex.id, "2026-11-15", 50).unwrap().unwrap().difficulty, "Diamond");
        assert_eq!(events(&s, ex.id).unwrap()[0].kind, EventKind::Eased);
    }

    #[test]
    fn misses_without_a_step_before_them_just_hold() {
        let s = store();
        let ex = push_ups(&s, level_rule());
        session(&s, ex.id, "2026-11-10", &[5, 5, 5], 10);
        session(&s, ex.id, "2026-11-12", &[5, 5, 5], 20);
        assert_eq!(propose(&s, &ex, "2026-11-13").unwrap(), None);
    }

    #[test]
    fn edits_to_the_target_are_logged_and_restart_the_count() {
        let s = store();
        let ex = push_ups(&s, Rule { sessions: 1, ..level_rule() });
        session(&s, ex.id, "2026-11-10", &[10, 10, 10], 10);
        let input = ExerciseInput {
            name: ex.name.clone(),
            sets: 4,
            rep_min: ex.rep_min,
            rep_max: ex.rep_max,
            tempo: String::new(),
            difficulty_kind: ex.difficulty_kind,
            difficulty: ex.difficulty.clone(),
            days: EVERY_DAY,
            rule: ex.rule.clone(),
        };
        update_exercise(&s, ex.id, &input, 20, "2026-11-11").unwrap();
        let log = events(&s, ex.id).unwrap();
        assert_eq!((log[0].kind, log[0].before.sets, log[0].after.sets), (EventKind::Edited, 3, 4));
        assert_eq!(propose(&s, &fresh(&s, ex.id), "2026-11-11").unwrap(), None);
        // A hand edit is not something Undo reverts.
        assert!(undoable(&s, ex.id).unwrap().is_none());
    }

    #[test]
    fn default_steps_fit_the_difficulty() {
        assert_eq!(StepKind::default_for(DifficultyKind::Weight), StepKind::Weight);
        assert_eq!(StepKind::default_for(DifficultyKind::Variation), StepKind::Level);
        assert_eq!(StepKind::default_for(DifficultyKind::None), StepKind::Reps);
        let rule = Rule { step: StepKind::Weight, ..Rule::default() };
        assert_eq!(rule.describe(), "Rule: +2.5 kg after 2 sessions at the top");
    }
}
