//! Tasks module (handover sections 15 and 18): the task cards on the home page.
//!
//! Owns the `tasks_` tables in the shared SQLite file and nothing else. The UI
//! shows open tasks sorted by priority, highest first.

use minimal_feed_core::rusqlite::{params, OptionalExtension, Row};
use minimal_feed_core::{Result, Store};

pub mod marks;

pub const MODULE: &str = "tasks";

const MIGRATIONS: &[&str] = &[r#"
CREATE TABLE tasks_items (
    id         INTEGER PRIMARY KEY,
    title      TEXT NOT NULL,
    body       TEXT NOT NULL DEFAULT '',
    category   TEXT NOT NULL,
    priority   INTEGER NOT NULL DEFAULT 2,
    due_date   TEXT,
    created_at INTEGER NOT NULL,
    done_at    INTEGER
);
CREATE INDEX tasks_items_open ON tasks_items (done_at, priority, id);
"#];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Work,
    Lifestyle,
    Entertainment,
}

impl Category {
    pub const ALL: [Category; 3] = [Category::Work, Category::Lifestyle, Category::Entertainment];

    pub fn as_str(self) -> &'static str {
        match self {
            Category::Work => "work",
            Category::Lifestyle => "lifestyle",
            Category::Entertainment => "entertainment",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.as_str() == s)
    }

    /// Category rank in the deck: work always first, entertainment always last.
    pub fn rank(self) -> u8 {
        match self {
            Category::Work => 0,
            Category::Lifestyle => 1,
            Category::Entertainment => 2,
        }
    }
}

/// 1 = high, 2 = medium, 3 = low.
pub type Priority = u8;

#[derive(Debug, Clone, PartialEq)]
pub struct Task {
    pub id: i64,
    pub title: String,
    pub body: String,
    pub category: Category,
    pub priority: Priority,
    /// Local date, `YYYY-MM-DD`.
    pub due_date: Option<String>,
    pub created_at: i64,
    pub done_at: Option<i64>,
}

impl Task {
    /// Deck order: category first (work, lifestyle, entertainment); the chosen priority only orders
    /// tasks within their category; ties keep the order they were added.
    pub fn deck_order(&self) -> (u8, Priority, i64) {
        (self.category.rank(), self.priority, self.id)
    }
}

#[derive(Debug, Clone)]
pub struct NewTask {
    pub title: String,
    pub body: String,
    pub category: Category,
    pub priority: Priority,
    pub due_date: Option<String>,
}

const COLUMNS: &str = "id, title, body, category, priority, due_date, created_at, done_at";

fn row_to_task(row: &Row) -> minimal_feed_core::rusqlite::Result<Task> {
    let category: String = row.get(3)?;
    Ok(Task {
        id: row.get(0)?,
        title: row.get(1)?,
        body: row.get(2)?,
        category: Category::parse(&category).unwrap_or(Category::Work),
        priority: row.get(4)?,
        due_date: row.get(5)?,
        created_at: row.get(6)?,
        done_at: row.get(7)?,
    })
}

/// Runs the module's migrations. Call once when the module is enabled.
pub fn enable(store: &mut Store) -> Result<()> {
    store.migrate_module(MODULE, MIGRATIONS)
}

/// Open tasks in deck order (see [`Task::deck_order`]).
pub fn list_open(store: &Store) -> Result<Vec<Task>> {
    let mut stmt = store
        .connection()
        .prepare_cached(&format!("SELECT {COLUMNS} FROM tasks_items WHERE done_at IS NULL"))?;
    let rows = stmt.query_map([], row_to_task)?;
    let mut open: Vec<Task> = rows.collect::<std::result::Result<_, _>>()?;
    open.sort_by_key(Task::deck_order);
    Ok(open)
}

pub fn add(store: &Store, task: &NewTask, now: i64) -> Result<Task> {
    let conn = store.connection();
    conn.execute(
        "INSERT INTO tasks_items (title, body, category, priority, due_date, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            task.title,
            task.body,
            task.category.as_str(),
            task.priority.clamp(1, 3),
            task.due_date,
            now
        ],
    )?;
    Ok(get(store, conn.last_insert_rowid())?.expect("row just inserted"))
}

pub fn get(store: &Store, id: i64) -> Result<Option<Task>> {
    Ok(store
        .connection()
        .query_row(&format!("SELECT {COLUMNS} FROM tasks_items WHERE id = ?1"), [id], row_to_task)
        .optional()?)
}

/// Marks a task done (or open again). Returns false if the id does not exist.
pub fn set_done(store: &Store, id: i64, done: bool, now: i64) -> Result<bool> {
    let n = store.connection().execute(
        "UPDATE tasks_items SET done_at = ?2 WHERE id = ?1",
        params![id, done.then_some(now)],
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

    fn new(title: &str, priority: Priority) -> NewTask {
        NewTask { title: title.into(), body: String::new(), category: Category::Work, priority, due_date: None }
    }

    #[test]
    fn open_tasks_sorted_by_priority_then_insertion() {
        let s = store();
        add(&s, &new("low", 3), 1).unwrap();
        add(&s, &new("high a", 1), 2).unwrap();
        add(&s, &new("mid", 2), 3).unwrap();
        add(&s, &new("high b", 1), 4).unwrap();
        let titles: Vec<_> = list_open(&s).unwrap().into_iter().map(|t| t.title).collect();
        assert_eq!(titles, ["high a", "high b", "mid", "low"]);
    }

    #[test]
    fn category_beats_priority() {
        let s = store();
        let task = |title: &str, category, priority| NewTask { category, ..new(title, priority) };
        add(&s, &task("fun high", Category::Entertainment, 1), 1).unwrap();
        add(&s, &task("life low", Category::Lifestyle, 3), 2).unwrap();
        add(&s, &task("work low", Category::Work, 3), 3).unwrap();
        add(&s, &task("life high", Category::Lifestyle, 1), 4).unwrap();
        add(&s, &task("work high", Category::Work, 1), 5).unwrap();
        let titles: Vec<_> = list_open(&s).unwrap().into_iter().map(|t| t.title).collect();
        assert_eq!(titles, ["work high", "work low", "life high", "life low", "fun high"]);
    }

    #[test]
    fn done_tasks_leave_the_open_list_and_can_come_back() {
        let s = store();
        let t = add(&s, &new("a", 2), 1).unwrap();
        assert!(set_done(&s, t.id, true, 5).unwrap());
        assert!(list_open(&s).unwrap().is_empty());
        assert_eq!(get(&s, t.id).unwrap().unwrap().done_at, Some(5));
        set_done(&s, t.id, false, 6).unwrap();
        assert_eq!(list_open(&s).unwrap().len(), 1);
        assert!(!set_done(&s, 999, true, 7).unwrap());
    }

    #[test]
    fn priority_is_clamped_and_category_round_trips() {
        let s = store();
        let t = add(&s, &NewTask { category: Category::Entertainment, ..new("x", 9) }, 1).unwrap();
        assert_eq!(t.priority, 3);
        assert_eq!(t.category, Category::Entertainment);
    }

    #[test]
    fn enable_is_idempotent() {
        let mut s = store();
        enable(&mut s).unwrap();
    }
}
