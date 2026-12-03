//! The module's calendar marks (core `marks` extension point): a green dot on days with sets logged,
//! a red dot on planned days that passed with nothing logged, and the planned days ahead.
//!
//! "Planned" uses today's plan for every day, since the plan's history is not kept. Days before the
//! first set ever logged are never "missed", so a new plan does not paint the past red.

use minimal_feed_core::marks::{DayMark, MarkKind, MarkSource};
use minimal_feed_core::rusqlite::OptionalExtension;
use minimal_feed_core::time::{Date, Duration};
use minimal_feed_core::{Result, Store};

use crate::{list_exercises, on_day};

pub struct Marks;

fn exercises(n: usize) -> String {
    if n == 1 { "1 exercise".into() } else { format!("{n} exercises") }
}

impl MarkSource for Marks {
    fn marks(&self, store: &Store, from: Date, to: Date, today: Date) -> Result<Vec<DayMark>> {
        let plan = list_exercises(store)?;
        let conn = store.connection();
        let mut stmt = conn.prepare_cached(
            "SELECT day, COUNT(DISTINCT exercise_id) FROM workouts_sets WHERE day BETWEEN ?1 AND ?2 GROUP BY day",
        )?;
        let trained: Vec<(String, usize)> = stmt
            .query_map([from.to_string(), to.to_string()], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as usize)))?
            .collect::<std::result::Result<_, _>>()?;
        let first: Option<String> = conn
            .query_row("SELECT MIN(day) FROM workouts_sets", [], |r| r.get(0))
            .optional()?
            .flatten();

        let mut out = Vec::new();
        let mut date = from;
        while date <= to {
            let day = date.to_string();
            let weekday = date.weekday().number_days_from_monday();
            let planned = plan.iter().filter(|e| on_day(e.days, weekday)).count();
            let (kind, detail) = if let Some((_, n)) = trained.iter().find(|(d, _)| *d == day) {
                (Some(MarkKind::WorkoutDone), exercises(*n))
            } else if planned == 0 {
                (None, String::new())
            } else if date >= today {
                (Some(MarkKind::WorkoutPlanned), exercises(planned))
            } else if first.as_ref().is_some_and(|f| *f <= day) {
                (Some(MarkKind::WorkoutMissed), exercises(planned))
            } else {
                (None, String::new())
            };
            if let Some(kind) = kind {
                out.push(DayMark { date, kind, title: "Workout".into(), detail });
            }
            date += Duration::days(1);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{add_exercise, enable, log_set, DifficultyKind, ExerciseInput, Rule};
    use minimal_feed_core::time::Month;

    fn d(day: u8) -> Date {
        Date::from_calendar_date(2026, Month::November, day).unwrap()
    }

    #[test]
    fn done_missed_and_planned() {
        let mut store = Store::open_in_memory().unwrap();
        enable(&mut store).unwrap();
        // Mondays and Thursdays.
        let input = ExerciseInput {
            name: "Push-ups".into(),
            sets: 3,
            rep_min: 6,
            rep_max: 10,
            tempo: String::new(),
            difficulty_kind: DifficultyKind::None,
            difficulty: String::new(),
            days: 0b000_1001,
            rule: Rule::default(),
        };
        let ex = add_exercise(&store, &input, 0).unwrap();
        // Logged Thu 5 Nov (planned) and Sat 7 Nov (not planned).
        log_set(&store, ex.id, "2026-11-05", 8, 0).unwrap();
        log_set(&store, ex.id, "2026-11-07", 8, 0).unwrap();

        let marks = Marks.marks(&store, d(1), d(19), d(16)).unwrap();
        let kinds: Vec<_> = marks.iter().map(|m| (m.date.day(), m.kind)).collect();
        assert_eq!(
            kinds,
            vec![
                // Mon 2 Nov is before the first set: not missed.
                (5, MarkKind::WorkoutDone),
                (7, MarkKind::WorkoutDone),
                (9, MarkKind::WorkoutMissed),
                (12, MarkKind::WorkoutMissed),
                (16, MarkKind::WorkoutPlanned),
                (19, MarkKind::WorkoutPlanned),
            ]
        );
        assert_eq!(marks[0].detail, "1 exercise");
    }
}
