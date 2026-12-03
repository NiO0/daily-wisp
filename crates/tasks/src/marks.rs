//! The module's calendar marks (core `marks` extension point): each open task on its due date.

use minimal_feed_core::marks::{parse_day, DayMark, MarkKind, MarkSource};
use minimal_feed_core::time::Date;
use minimal_feed_core::{Result, Store};

use crate::{row_to_task, Category, Task, COLUMNS};

pub struct Marks;

fn label(c: Category) -> &'static str {
    match c {
        Category::Work => "Task · Work",
        Category::Lifestyle => "Task · Lifestyle",
        Category::Entertainment => "Task · Fun",
    }
}

impl MarkSource for Marks {
    fn marks(&self, store: &Store, from: Date, to: Date, _today: Date) -> Result<Vec<DayMark>> {
        let mut stmt = store.connection().prepare_cached(&format!(
            "SELECT {COLUMNS} FROM tasks_items WHERE done_at IS NULL AND due_date BETWEEN ?1 AND ?2"
        ))?;
        let rows = stmt.query_map([from.to_string(), to.to_string()], row_to_task)?;
        let mut tasks: Vec<Task> = rows.collect::<std::result::Result<_, _>>()?;
        tasks.sort_by(|a, b| a.due_date.cmp(&b.due_date).then(a.deck_order().cmp(&b.deck_order())));
        Ok(tasks
            .into_iter()
            .filter_map(|t| {
                let date = parse_day(t.due_date.as_deref()?)?;
                Some(DayMark {
                    date,
                    kind: MarkKind::Task { work: t.category == Category::Work },
                    detail: label(t.category).into(),
                    title: t.title,
                })
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{add, enable, set_done, NewTask};
    use minimal_feed_core::time::Month;

    #[test]
    fn open_tasks_on_their_due_date() {
        let mut s = Store::open_in_memory().unwrap();
        enable(&mut s).unwrap();
        let task = |title: &str, category, due: Option<&str>| NewTask {
            title: title.into(),
            body: String::new(),
            category,
            priority: 2,
            due_date: due.map(str::to_string),
        };
        add(&s, &task("deck", Category::Work, Some("2026-11-16")), 1).unwrap();
        add(&s, &task("dentist", Category::Lifestyle, Some("2026-11-14")), 2).unwrap();
        add(&s, &task("no date", Category::Work, None), 3).unwrap();
        add(&s, &task("later", Category::Work, Some("2026-12-01")), 4).unwrap();
        let done = add(&s, &task("done", Category::Work, Some("2026-11-15")), 5).unwrap();
        set_done(&s, done.id, true, 6).unwrap();

        let d = |day| Date::from_calendar_date(2026, Month::November, day).unwrap();
        let marks = Marks.marks(&s, d(1), d(30), d(16)).unwrap();
        let got: Vec<_> = marks.iter().map(|m| (m.date.day(), m.title.as_str(), m.kind)).collect();
        assert_eq!(
            got,
            [(14, "dentist", MarkKind::Task { work: false }), (16, "deck", MarkKind::Task { work: true })]
        );
        assert_eq!(marks[0].detail, "Task · Lifestyle");
    }
}
