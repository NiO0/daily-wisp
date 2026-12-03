//! Progress numbers (handover 19.1): best set per session, personal records, and reps per period.
//!
//! For bodyweight work the best set (most reps in one set) matters more than volume, and it only
//! compares within one difficulty: 6 archer push-ups are not worse than 10 diamond ones. So a
//! record is the best set so far **at the same difficulty**, using the copy each set keeps.

use minimal_feed_core::rusqlite::params;
use minimal_feed_core::{Result, Store};

use crate::DifficultyKind;

#[derive(Debug, Clone, PartialEq)]
pub struct SessionBest {
    /// Local date, `YYYY-MM-DD`.
    pub day: String,
    /// Most reps in one set that day.
    pub best: u32,
    pub difficulty_kind: DifficultyKind,
    pub difficulty: String,
    /// More than every earlier session at the same difficulty (the first session at a level is not
    /// a record: there is nothing to beat yet).
    pub record: bool,
}

impl SessionBest {
    /// Whether two sessions were done at the same difficulty, so their reps compare.
    pub fn same_level(&self, other: &SessionBest) -> bool {
        self.difficulty_kind == other.difficulty_kind && self.difficulty == other.difficulty
    }
}

/// The exercise's best set per session from `from` (inclusive) on, oldest first. Records are judged
/// against the whole history, not only the shown range.
pub fn session_bests(store: &Store, exercise_id: i64, from: &str) -> Result<Vec<SessionBest>> {
    // A day with sets at two difficulties (changed mid-session) counts the one of its best set.
    let mut stmt = store.connection().prepare_cached(
        "SELECT day, reps, difficulty_kind, difficulty FROM workouts_sets
         WHERE exercise_id = ?1 ORDER BY day, reps DESC, set_no",
    )?;
    let rows = stmt.query_map([exercise_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
    })?;
    let mut all: Vec<SessionBest> = Vec::new();
    for row in rows {
        let (day, reps, kind, difficulty) = row?;
        if all.last().is_some_and(|b| b.day == day) {
            continue; // rows come best first within a day
        }
        all.push(SessionBest {
            day,
            best: reps,
            difficulty_kind: DifficultyKind::parse(&kind).unwrap_or(DifficultyKind::Other),
            difficulty,
            record: false,
        });
    }
    for i in 0..all.len() {
        let earlier: Vec<u32> = all[..i].iter().filter(|b| b.same_level(&all[i])).map(|b| b.best).collect();
        all[i].record = earlier.iter().max().is_some_and(|max| all[i].best > *max);
    }
    Ok(all.into_iter().filter(|b| b.day.as_str() >= from).collect())
}

/// Total reps logged on days `from..=to` (all exercises).
pub fn reps_between(store: &Store, from: &str, to: &str) -> Result<u32> {
    Ok(store.connection().query_row(
        "SELECT COALESCE(SUM(reps), 0) FROM workouts_sets WHERE day BETWEEN ?1 AND ?2",
        params![from, to],
        |r| r.get(0),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{add_exercise, enable, log_set, update_exercise, ExerciseInput, Rule, EVERY_DAY};

    fn store() -> Store {
        let mut s = Store::open_in_memory().unwrap();
        enable(&mut s).unwrap();
        s
    }

    fn input(difficulty: &str) -> ExerciseInput {
        ExerciseInput {
            name: "Push-ups".into(),
            sets: 3,
            rep_min: 6,
            rep_max: 10,
            tempo: String::new(),
            difficulty_kind: DifficultyKind::Variation,
            difficulty: difficulty.into(),
            days: EVERY_DAY,
            rule: Rule::default(),
        }
    }

    #[test]
    fn best_set_per_day_with_records_per_level() {
        let s = store();
        let ex = add_exercise(&s, &input("Diamond"), 1).unwrap();
        for (day, reps) in [("2026-11-02", [8, 7, 7]), ("2026-11-05", [9, 8, 8]), ("2026-11-09", [9, 9, 9])] {
            for r in reps {
                log_set(&s, ex.id, day, r, 2).unwrap();
            }
        }
        update_exercise(&s, ex.id, &input("Archer"), 3, "2026-11-10").unwrap();
        for (day, reps) in [("2026-11-12", [5, 4]), ("2026-11-14", [6, 5])] {
            for r in reps {
                log_set(&s, ex.id, day, r, 4).unwrap();
            }
        }
        let bests = session_bests(&s, ex.id, "2026-01-01").unwrap();
        let summary: Vec<_> = bests.iter().map(|b| (b.day.as_str(), b.best, b.difficulty.as_str(), b.record)).collect();
        assert_eq!(
            summary,
            [
                ("2026-11-02", 8, "Diamond", false),
                ("2026-11-05", 9, "Diamond", true),
                ("2026-11-09", 9, "Diamond", false),
                // A new level starts its own records.
                ("2026-11-12", 5, "Archer", false),
                ("2026-11-14", 6, "Archer", true),
            ]
        );
        // The range cuts what is shown, not what records are judged against.
        let recent = session_bests(&s, ex.id, "2026-11-09").unwrap();
        assert_eq!(recent.len(), 3);
        assert!(!recent[0].record && recent[2].record);
    }

    #[test]
    fn reps_are_summed_over_the_range() {
        let s = store();
        let ex = add_exercise(&s, &input("Diamond"), 1).unwrap();
        log_set(&s, ex.id, "2026-11-08", 10, 2).unwrap();
        log_set(&s, ex.id, "2026-11-09", 10, 2).unwrap();
        log_set(&s, ex.id, "2026-11-15", 7, 2).unwrap();
        log_set(&s, ex.id, "2026-11-16", 3, 2).unwrap();
        assert_eq!(reps_between(&s, "2026-11-09", "2026-11-15").unwrap(), 17);
        assert_eq!(reps_between(&s, "2027-01-01", "2027-01-07").unwrap(), 0);
    }
}
