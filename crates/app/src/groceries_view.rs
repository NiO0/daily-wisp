//! The Groceries page and its home widget (ui/groceries.slint) over the groceries module.
//!
//! The list is grouped by aisle in shop order and split into two balanced columns; checked items
//! get their own section until "Clear checked", which Undo reverses. Typing suggests past items.
//! On grocery day the home widget shows and due staples go back on the list (once that day).
//! Shopping mode lists the open items in one column; "Done shopping" clears the basket into a trip.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use minimal_feed_core::Store;
use minimal_feed_groceries::{self as groceries, Item, Suggestion, AISLES};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use time::{Date, Duration, OffsetDateTime, UtcOffset};

use crate::day::Today;
use crate::{GroceryRow, Groceries, MainWindow, StapleData, SuggestionData, TripData};

/// Rows the home widget shows before "+N more".
const WIDGET_ROWS: usize = 7;
const SUGGESTIONS: usize = 5;
/// Staple intervals the interval label cycles through.
const INTERVALS: [i64; 3] = [7, 14, 30];

struct View {
    store: Rc<Store>,
    today: Cell<Date>,
    /// Ids cleared by the last "Clear checked" or "Done shopping", for Undo.
    cleared: RefCell<Vec<i64>>,
    /// What the suggestion rows show, so a pick knows its aisle.
    suggestions: RefCell<Vec<Suggestion>>,
}

/// "Sat 7 Nov"
fn short_date(d: Date) -> String {
    format!("{:.3} {} {:.3}", d.weekday().to_string(), d.day(), d.month().to_string())
}

fn local_date(unix: i64) -> Option<Date> {
    let offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
    OffsetDateTime::from_unix_timestamp(unix).ok().map(|t| t.to_offset(offset).date())
}

/// "eggs, greek yogurt and lemons": names read mid-sentence, so their first letter is lowered
/// (the capital is only the one the list adds).
fn and_list(names: &[String]) -> String {
    let lower: Vec<String> = names
        .iter()
        .map(|n| {
            let mut c = n.chars();
            c.next().map(|f| f.to_lowercase().chain(c).collect()).unwrap_or_default()
        })
        .collect();
    match lower.as_slice() {
        [] => String::new(),
        [one] => one.clone(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
}

fn item_row(i: &Item) -> GroceryRow {
    GroceryRow {
        kind: 1,
        id: i.id as i32,
        name: i.name.as_str().into(),
        qty: i.qty.as_str().into(),
        note: i.note.as_str().into(),
        checked: i.checked(),
        count: 0,
    }
}

/// Aisle groups in shop order: a heading row (with its item count) and the items.
fn groups(open: &[Item]) -> Vec<Vec<GroceryRow>> {
    let mut groups: Vec<Vec<GroceryRow>> = Vec::new();
    for item in open {
        let new_aisle = groups.last().is_none_or(|g| g[0].name != item.aisle.as_str());
        if new_aisle {
            let heading = GroceryRow { kind: 0, name: item.aisle.as_str().into(), ..item_row(item) };
            groups.push(vec![heading]);
        }
        let group = groups.last_mut().expect("pushed above");
        group.push(item_row(item));
        group[0].count += 1;
    }
    groups
}

/// Aisle groups split into two columns: groups go left in shop order until the left column holds
/// about half the rows, the rest go right.
fn columns(open: &[Item]) -> (Vec<GroceryRow>, Vec<GroceryRow>) {
    let groups = groups(open);
    let total: usize = groups.iter().map(Vec::len).sum();
    let (mut left, mut right) = (Vec::new(), Vec::new());
    for group in groups {
        if left.len() * 2 < total {
            left.extend(group);
        } else {
            right.extend(group);
        }
    }
    (left, right)
}

impl View {
    fn refresh(&self, ui: &MainWindow) {
        let g = ui.global::<Groceries>();
        let day = groceries::grocery_day(&self.store);
        let wd = self.today.get().weekday().number_days_from_monday();
        let ahead = (day as i64 - wd as i64).rem_euclid(7);
        if ahead == 0 {
            // Once per grocery day; a no-op after the first call.
            let _ = groceries::refill_staples(&self.store, &self.today.get().to_string(), crate::deck_view::unix_now());
        }

        let items = groceries::list(&self.store).unwrap_or_default();
        let (open, checked): (Vec<Item>, Vec<Item>) = items.into_iter().partition(|i| !i.checked());
        g.set_shop(ModelRc::new(VecModel::from(groups(&open).concat())));
        let (left, right) = columns(&open);
        g.set_left(ModelRc::new(VecModel::from(left)));
        g.set_right(ModelRc::new(VecModel::from(right)));
        g.set_checked(ModelRc::new(VecModel::from(checked.iter().map(item_row).collect::<Vec<_>>())));
        g.set_open_count(open.len() as i32);

        let widget: Vec<GroceryRow> = open.iter().chain(checked.iter()).take(WIDGET_ROWS).map(item_row).collect();
        g.set_widget_more((open.len() + checked.len()).saturating_sub(widget.len()) as i32);
        g.set_widget(ModelRc::new(VecModel::from(widget)));

        g.set_day(day as i32);
        g.set_is_today(ahead == 0);
        let next = self.today.get() + Duration::days(ahead);
        g.set_day_label(if ahead == 0 {
            "Grocery day · today".into()
        } else {
            format!("Next grocery day · {}", short_date(next)).into()
        });

        // Which staples the next grocery day will bring back (for the empty list). On grocery day
        // today's refill has happened, so that is next week's.
        let days_to_next = if ahead == 0 { 7 } else { ahead };
        let next_at = crate::deck_view::unix_now() + days_to_next * 86_400;
        let due: Vec<String> =
            groceries::due_staples(&self.store, next_at).unwrap_or_default().into_iter().map(|s| s.name).collect();
        let when = if ahead == 0 { "next week".to_string() } else { format!("on {}", next.weekday()) };
        g.set_empty_hint(match due.len() {
            0 => "Add things as you run out. Aisles are remembered for next time.".into(),
            1 => format!("Add things as you run out. One staple comes back {when}: {}.", and_list(&due)).into(),
            n => format!("Add things as you run out. {n} staples will come back {when}: {}.", and_list(&due)).into(),
        });

        let staples: Vec<StapleData> = groceries::staples(&self.store)
            .unwrap_or_default()
            .into_iter()
            .map(|s| StapleData {
                id: s.id as i32,
                name: s.name.into(),
                interval: groceries::interval_label(s.interval_days).into(),
                enabled: s.enabled,
            })
            .collect();
        g.set_staples(ModelRc::new(VecModel::from(staples)));
        let trips: Vec<TripData> = groceries::trips(&self.store)
            .unwrap_or_default()
            .into_iter()
            .map(|t| TripData {
                date: local_date(t.at).map(short_date).unwrap_or_default().into(),
                items: format!("{} item{}", t.items, if t.items == 1 { "" } else { "s" }).into(),
            })
            .collect();
        g.set_trips(ModelRc::new(VecModel::from(trips)));
    }

    fn set_suggestions(&self, ui: &MainWindow, list: Vec<Suggestion>) {
        let rows: Vec<SuggestionData> = list
            .iter()
            .map(|s| SuggestionData {
                name: s.name.as_str().into(),
                info: format!("bought {}× · {}", s.times, s.aisle).into(),
            })
            .collect();
        *self.suggestions.borrow_mut() = list;
        ui.global::<Groceries>().set_suggestions(ModelRc::new(VecModel::from(rows)));
    }

    /// Clears the basket into a trip, with Undo.
    fn clear_basket(&self, ui: &MainWindow) {
        let Ok(ids) = groceries::clear_checked(&self.store, crate::deck_view::unix_now()) else { return };
        if ids.is_empty() {
            return;
        }
        let n = ids.len();
        *self.cleared.borrow_mut() = ids;
        let text = format!("Cleared {n} checked item{}", if n == 1 { "" } else { "s" });
        ui.global::<Groceries>().set_undo_text(text.into());
        self.refresh(ui);
    }

    fn clear_undo(&self, ui: &MainWindow) {
        self.cleared.borrow_mut().clear();
        ui.global::<Groceries>().set_undo_text(SharedString::new());
    }
}

pub fn install(ui: &MainWindow, store: Rc<Store>, today: &Rc<Today>) {
    let _ = groceries::trim_history(&store, crate::deck_view::unix_now());
    let view = Rc::new(View { store, today: Cell::new(today.get()), cleared: RefCell::new(Vec::new()), suggestions: RefCell::new(Vec::new()) });
    let g = ui.global::<Groceries>();
    g.set_aisles(ModelRc::new(VecModel::from(AISLES.iter().map(|a| SharedString::from(*a)).collect::<Vec<_>>())));
    view.refresh(ui);
    today.on_change({
        let (view, weak) = (Rc::downgrade(&view), ui.as_weak());
        move |day| {
            if let (Some(v), Some(ui)) = (view.upgrade(), weak.upgrade()) {
                v.today.set(day);
                v.refresh(&ui);
            }
        }
    });

    let on = |f: fn(&View, &MainWindow, i32)| {
        let view = view.clone();
        let weak = ui.as_weak();
        move |arg: i32| {
            if let Some(ui) = weak.upgrade() {
                f(&view, &ui, arg);
            }
        }
    };
    let on0 = |f: fn(&View, &MainWindow)| {
        let view = view.clone();
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                f(&view, &ui);
            }
        }
    };
    g.on_add({
        let view = view.clone();
        let weak = ui.as_weak();
        move |text| {
            let Some(ui) = weak.upgrade() else { return };
            let g = ui.global::<Groceries>();
            let aisle = usize::try_from(g.get_aisle()).ok().and_then(|i| AISLES.get(i).copied());
            if let Ok(Some(_)) = groceries::add(&view.store, &text, aisle, crate::deck_view::unix_now()) {
                g.set_text(SharedString::new());
                g.set_aisle(-1);
                view.set_suggestions(&ui, Vec::new());
                view.clear_undo(&ui);
                view.refresh(&ui);
            }
        }
    });
    g.on_typed({
        let view = view.clone();
        let weak = ui.as_weak();
        move |text| {
            let Some(ui) = weak.upgrade() else { return };
            let list = groceries::suggest(&view.store, &text, crate::deck_view::unix_now(), SUGGESTIONS).unwrap_or_default();
            view.set_suggestions(&ui, list);
        }
    });
    g.on_pick(on(|v, ui, i| {
        let Some(s) = v.suggestions.borrow().get(i.max(0) as usize).cloned() else { return };
        // Keep a quantity typed after the name ("oat 2" → Oat milk 2).
        let qty = groceries::parse_entry(&ui.global::<Groceries>().get_text()).1;
        let text = if qty.is_empty() { s.name.clone() } else { format!("{} {qty}", s.name) };
        if let Ok(Some(_)) = groceries::add(&v.store, &text, Some(&s.aisle), crate::deck_view::unix_now()) {
            let g = ui.global::<Groceries>();
            g.set_text(SharedString::new());
            g.set_aisle(-1);
            v.set_suggestions(ui, Vec::new());
            v.clear_undo(ui);
            v.refresh(ui);
        }
    }));
    g.on_add_staple({
        let view = view.clone();
        let weak = ui.as_weak();
        move |text| {
            let Some(ui) = weak.upgrade() else { return };
            if let Ok(Some(_)) = groceries::add_staple(&view.store, &text, INTERVALS[0]) {
                let g = ui.global::<Groceries>();
                g.set_staple_text(SharedString::new());
                g.set_staple_open(false);
                view.refresh(&ui);
            }
        }
    });
    g.on_toggle_staple(on(|v, ui, id| {
        let staple = groceries::staples(&v.store).unwrap_or_default().into_iter().find(|s| s.id == id as i64);
        if let Some(s) = staple {
            if groceries::set_staple_enabled(&v.store, s.id, !s.enabled).unwrap_or(false) {
                v.refresh(ui);
            }
        }
    }));
    g.on_cycle_interval(on(|v, ui, id| {
        let staple = groceries::staples(&v.store).unwrap_or_default().into_iter().find(|s| s.id == id as i64);
        if let Some(s) = staple {
            let next = INTERVALS.iter().position(|d| *d == s.interval_days).map_or(INTERVALS[0], |i| INTERVALS[(i + 1) % INTERVALS.len()]);
            if groceries::set_staple_interval(&v.store, s.id, next).unwrap_or(false) {
                v.refresh(ui);
            }
        }
    }));
    g.on_remove_staple(on(|v, ui, id| {
        if groceries::remove_staple(&v.store, id as i64).unwrap_or(false) {
            v.refresh(ui);
        }
    }));
    g.on_done_shopping(on0(|v, ui| {
        v.clear_basket(ui);
        ui.global::<Groceries>().set_shopping(false);
    }));
    g.on_toggle(on(|v, ui, id| {
        let id = id as i64;
        if let Ok(Some(item)) = groceries::get(&v.store, id) {
            if groceries::set_checked(&v.store, id, !item.checked(), crate::deck_view::unix_now()).unwrap_or(false) {
                v.clear_undo(ui);
                v.refresh(ui);
            }
        }
    }));
    g.on_remove(on(|v, ui, id| {
        if groceries::remove(&v.store, id as i64).unwrap_or(false) {
            v.clear_undo(ui);
            v.refresh(ui);
        }
    }));
    g.on_set_day(on(|v, ui, day| {
        if groceries::set_grocery_day(&v.store, day.clamp(0, 6) as u8).is_ok() {
            v.refresh(ui);
        }
    }));
    g.on_clear_checked(on0(View::clear_basket));
    g.on_undo(on0(|v, ui| {
        let ids = std::mem::take(&mut *v.cleared.borrow_mut());
        if groceries::restore(&v.store, &ids).is_ok() {
            v.clear_undo(ui);
            v.refresh(ui);
        }
    }));
    g.on_open_page(on0(|_, ui| ui.set_page(4)));
}

/// The mockup's list: a few aisles, a note, two items already checked; three past trips (weekly,
/// so suggestions have history) and five staples, two of them off. With `on_today` the grocery day
/// is today, so the home page shows the widget.
pub fn seed_demo(store: &Store, today: Date, on_today: bool) -> Result<(), minimal_feed_core::Error> {
    let now = crate::deck_view::unix_now();
    let trips: [(i64, &[(&str, &str)]); 3] = [
        (23, &[("Eggs 12", "Dairy & eggs"), ("Oat milk", "Dairy & eggs"), ("Lemons 4", "Produce"), ("Bananas 6", "Produce"), ("Oats", "Pantry")]),
        (16, &[("Eggs 12", "Dairy & eggs"), ("Greek yogurt 2", "Dairy & eggs"), ("Oat milk", "Dairy & eggs"), ("Rice 2 kg", "Pantry")]),
        (9, &[("Eggs 12", "Dairy & eggs"), ("Greek yogurt 2", "Dairy & eggs"), ("Oat milk", "Dairy & eggs"), ("Bananas 6", "Produce"), ("Coffee beans", "Pantry"), ("Dish soap", "Household")]),
    ];
    for (days_ago, list) in trips {
        let at = now - days_ago * 86_400;
        for (text, aisle) in list {
            if let Some(groceries::Added::New(item) | groceries::Added::Merged(item)) = groceries::add(store, text, Some(aisle), at)? {
                groceries::set_checked(store, item.id, true, at)?;
            }
        }
        groceries::clear_checked(store, at)?;
    }
    for (text, days, on) in [("Eggs 12", 7, true), ("Greek yogurt 2", 7, true), ("Lemons 4", 14, true), ("Rice 2 kg", 30, false), ("Olive oil 1 L", 30, false)] {
        if let Some(s) = groceries::add_staple(store, text, days)? {
            groceries::set_staple_enabled(store, s.id, on)?;
        }
    }
    let items = [
        ("Cherry tomatoes", "Produce", "for the salad", false),
        ("Lemons 4", "Produce", "", false),
        ("Eggs 12", "Dairy & eggs", "", false),
        ("Greek yogurt 2", "Dairy & eggs", "", false),
        ("Oat milk", "Dairy & eggs", "", false),
        ("Chicken thighs 1 kg", "Meat & fish", "", false),
        ("Olive oil 1 L", "Pantry", "", false),
        ("Instant miso soup", "Pantry", "", false),
        ("Spinach", "Produce", "", true),
        ("Rice 2 kg", "Pantry", "", true),
    ];
    for (text, aisle, note, checked) in items {
        if let Some(groceries::Added::New(item)) = groceries::add(store, text, Some(aisle), now)? {
            if !note.is_empty() {
                groceries::set_note(store, item.id, note)?;
            }
            if checked {
                groceries::set_checked(store, item.id, true, now)?;
            }
        }
    }
    if on_today {
        groceries::set_grocery_day(store, today.weekday().number_days_from_monday())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: i64, aisle: &str) -> Item {
        Item {
            id,
            name: format!("item {id}"),
            qty: String::new(),
            aisle: aisle.into(),
            note: String::new(),
            added_at: 0,
            checked_at: None,
        }
    }

    #[test]
    fn staple_names_read_as_a_sentence() {
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(and_list(&names(&["Eggs"])), "eggs");
        assert_eq!(and_list(&names(&["Eggs", "Greek yogurt", "Lemons"])), "eggs, greek yogurt and lemons");
        assert_eq!(and_list(&[]), "");
    }

    #[test]
    fn aisles_split_into_two_balanced_columns() {
        let open = [
            item(1, "Produce"),
            item(2, "Produce"),
            item(3, "Dairy & eggs"),
            item(4, "Dairy & eggs"),
            item(5, "Dairy & eggs"),
            item(6, "Meat & fish"),
            item(7, "Pantry"),
            item(8, "Pantry"),
        ];
        let (left, right) = columns(&open);
        let names = |rows: &[GroceryRow]| rows.iter().map(|r| (r.kind, r.name.to_string(), r.count)).collect::<Vec<_>>();
        // 12 rows: Produce (3) + Dairy (4) fill the left half; the rest go right.
        assert_eq!(names(&left)[0], (0, "Produce".into(), 2));
        assert_eq!(left.iter().filter(|r| r.kind == 0).count(), 2);
        assert_eq!(names(&right)[0], (0, "Meat & fish".into(), 1));
        assert_eq!(left.len() + right.len(), 12);
        assert_eq!(groups(&open).concat().len(), 12);
        assert_eq!(columns(&[]), (Vec::new(), Vec::new()));
    }
}
