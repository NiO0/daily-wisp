//! Calendar: the Calendar page (ui/calendar.slint) and the home page's month widget, both grids
//! generated from real dates, starting on Monday (Western week) or Saturday (Middle Eastern week). Deadlines and occasions come from the calendar module; workout dots
//! and due tasks from the mark sources main.rs hands in, so nothing here reads another module's tables
//! (handover 18.3). Both grids are rebuilt when their page is shown or something changes, never on a timer.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};

use daily_wisp_calendar::holidays::{self, Holiday};
use daily_wisp_calendar::reminders::{self, Alert};
use daily_wisp_calendar::{self as calendar, EventInput, Kind, Occurrence, Repeats};
use daily_wisp_core::marks::{parse_day, DayMark, MarkKind, MarkSource};
use daily_wisp_core::week::Week;
use daily_wisp_core::{schedule, Store};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use time::{Date, Duration, Month, OffsetDateTime, PrimitiveDateTime, Time};

use daily_wisp_core::http::HttpFetcher;

use crate::day::Today;
use crate::deck_view::unix_now;
use crate::{AgendaDay, Cal, CalCell, CalEntry, CountdownRow, DayCell, Holidays, MainWindow, UpcomingRow};

/// Entries a month cell shows before "+N more" (handover 22).
const CELL_ENTRIES: usize = 2;
/// How far the Agenda looks ahead.
const AGENDA_DAYS: i64 = 60;
/// "Snooze 1 h".
const SNOOZE: Duration = Duration::hours(1);

/// Grid cells for the home widget: leading blanks to the first weekday (the week's first column), then the days.
pub fn month_cells(year: i32, month: Month, today: Date, week: Week) -> Vec<DayCell> {
    let first = Date::from_calendar_date(year, month, 1).expect("valid month");
    let lead = week.column(first.weekday());
    let days = month.length(year);
    let blank = DayCell { blank: true, ..Default::default() };
    (0..lead)
        .map(|_| blank.clone())
        .chain((1..=days).map(|d| {
            let date = Date::from_calendar_date(year, month, d).expect("day in month");
            DayCell { day: d as i32, today: date == today, date: date.to_string().into(), ..Default::default() }
        }))
        .collect()
}

/// The week's first day on or before the 1st: the page's grid always shows six weeks from there.
fn grid_start(year: i32, month: Month, week: Week) -> Date {
    let first = Date::from_calendar_date(year, month, 1).expect("valid month");
    first - Duration::days(week.column(first.weekday()) as i64)
}

fn step_month((year, month): (i32, Month), delta: i8) -> (i32, Month) {
    match delta {
        1 if month == Month::December => (year + 1, Month::January),
        1 => (year, month.next()),
        -1 if month == Month::January => (year - 1, Month::December),
        -1 => (year, month.previous()),
        _ => (year, month),
    }
}

fn short(s: impl ToString) -> String {
    s.to_string().chars().take(3).collect()
}

/// The home card's "Next 14 days" looks this far ahead and shows at most this many lines.
const COUNTDOWN_DAYS: i64 = 14;
const COUNTDOWN_ROWS: usize = 4;

/// The home card's "Next 14 days": deadlines, occasions and holidays from today on, soonest first. On one
/// day, deadlines come before occasions and holidays (they need doing).
fn countdowns(today: Date, events: &[Occurrence], holidays: &[Holiday]) -> Vec<CountdownRow> {
    let last = today + Duration::days(COUNTDOWN_DAYS);
    let row = |kind: i32, title: &str, label: &str, date: Date| CountdownRow {
        kind,
        title: title.into(),
        sub: format!("{label} · {} {} {}", short(date.weekday()), date.day(), short(date.month())).into(),
        days: (date - today).whole_days() as i32,
        date: date.to_string().into(),
    };
    let mut rows: Vec<(Date, CountdownRow)> = events
        .iter()
        .filter(|o| o.date >= today && o.date <= last)
        .map(|o| {
            let kind = if o.event.kind == Kind::Occasion { 1 } else { 0 };
            (o.date, row(kind, &o.event.title, o.event.kind.label(), o.date))
        })
        .chain(
            holidays
                .iter()
                .filter(|h| h.date >= today && h.date <= last)
                .map(|h| (h.date, row(2, &h.title, "Holiday", h.date))),
        )
        .collect();
    rows.sort_by_key(|(date, r)| (*date, r.kind));
    // A holiday spanning days (Eid) counts down once, to its first day.
    rows.dedup_by(|b, a| a.1.kind == 2 && b.1.kind == 2 && a.1.title == b.1.title);
    rows.into_iter().take(COUNTDOWN_ROWS).map(|(_, r)| r).collect()
}

fn holiday_entry(h: &Holiday) -> CalEntry {
    CalEntry { kind: 6, title: h.title.as_str().into(), sub: "National holiday".into(), when: "all day".into(), id: -1 }
}

/// "today", "tomorrow", "in 3 days", "yesterday", "4 days ago".
pub fn relative(today: Date, date: Date) -> String {
    match (date - today).whole_days() {
        0 => "today".into(),
        1 => "tomorrow".into(),
        -1 => "yesterday".into(),
        n if n > 0 => format!("in {n} days"),
        n => format!("{} days ago", -n),
    }
}

/// "Thu 26 Nov 2026"
fn long_date(d: Date) -> String {
    format!("{} {} {} {}", short(d.weekday()), d.day(), short(d.month()), d.year())
}

fn event_entry(o: &Occurrence) -> CalEntry {
    let e = &o.event;
    let mut sub = e.kind.label().to_string();
    if e.repeats != Repeats::Never {
        sub.push_str(" · ");
        sub.push_str(&e.repeats.label().to_lowercase());
    }
    if !e.note.is_empty() {
        sub.push_str(" · ");
        sub.push_str(&e.note);
    }
    CalEntry {
        kind: if e.kind == Kind::Occasion { 1 } else { 0 },
        title: e.title.as_str().into(),
        sub: sub.into(),
        when: e.time.as_deref().unwrap_or("all day").into(),
        id: e.id as i32,
    }
}

fn mark_entry(m: &DayMark) -> CalEntry {
    let (kind, state, when) = match m.kind {
        MarkKind::Task { work } => (if work { 3 } else { 2 }, "", "all day"),
        MarkKind::WorkoutDone => (4, "Done · ", "done"),
        MarkKind::WorkoutPlanned => (4, "Planned · ", "planned"),
        MarkKind::WorkoutMissed => (5, "Missed · ", "missed"),
    };
    CalEntry {
        kind,
        title: m.title.as_str().into(),
        sub: format!("{state}{}", m.detail).into(),
        when: when.into(),
        id: -1,
    }
}

fn dot(marks: &[DayMark], date: Date) -> i32 {
    let on = |k| marks.iter().any(|m| m.date == date && m.kind == k);
    if on(MarkKind::WorkoutDone) {
        1
    } else if on(MarkKind::WorkoutMissed) {
        2
    } else {
        0
    }
}

/// The add / edit dialog: which event (None for a new one) and its date.
struct Form {
    id: Option<i64>,
    date: Date,
    /// Minutes before the start, from `reminders::CHOICES`.
    remind: Vec<i64>,
}

pub struct CalendarView {
    me: Weak<RefCell<CalendarView>>,
    store: Rc<Store>,
    /// (module id, source): a source whose module is turned off is not asked.
    sources: Vec<(&'static str, Box<dyn MarkSource>)>,
    ui: slint::Weak<MainWindow>,
    today: Date,
    /// Added to the local clock (`--clock`, testing).
    clock_shift: Duration,
    month: (i32, Month),
    home_month: (i32, Month),
    selected: Date,
    form: Option<Form>,
    removed: Option<i64>,
    undo_timer: slint::Timer,
    agenda_filter: i32,
    /// Due reminders; the first one is on screen.
    alerts: Vec<Alert>,
    /// The timer for the next reminder; midnight is the app's (`day::Today`, handover 17).
    remind_timer: slint::Timer,
    /// A holiday download is running (one at a time), or the last one failed.
    fetching: bool,
    fetch_failed: bool,
    /// The download thread leaves (country, days or None on failure) here, then calls `Holidays.fetched`.
    fetch_inbox: Arc<Mutex<Option<(String, Option<Vec<Holiday>>)>>>,
}

/// The local wall-clock time.
fn local_now() -> PrimitiveDateTime {
    let now = OffsetDateTime::now_local().unwrap_or_else(|_| OffsetDateTime::now_utc());
    PrimitiveDateTime::new(now.date(), now.time())
}

fn to_std(d: Duration) -> std::time::Duration {
    std::time::Duration::from_millis(d.whole_milliseconds().clamp(1000, i64::MAX as i128) as u64)
}

impl CalendarView {
    fn now(&self) -> PrimitiveDateTime {
        local_now() + self.clock_shift
    }

    /// Shows the first due reminder, then sets the one timer for the next.
    fn check_alerts(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let now = self.now();
        self.alerts = reminders::due(&self.store, now).unwrap_or_default();
        let g = ui.global::<Cal>();
        g.set_alert(!self.alerts.is_empty());
        if let Some(a) = self.alerts.first() {
            let when = if a.date == now.date() {
                "Today".to_string()
            } else if a.date == now.date() + Duration::days(1) {
                "Tomorrow".to_string()
            } else {
                long_date(a.date)
            };
            let time = a.event.time.as_deref().map(|t| format!(" {t}")).unwrap_or_default();
            g.set_alert_title(format!("{when}{time}: {}", a.event.title).into());
            g.set_alert_sub(format!("{} · {}", a.event.kind.label(), long_date(a.date)).into());
            g.set_alert_more(self.alerts.len() as i32 - 1);
        }
        match reminders::next_fire(&self.store, now).ok().flatten() {
            Some(at) => {
                let me = self.me.clone();
                self.remind_timer.start(slint::TimerMode::SingleShot, to_std(at - now), move || {
                    if let Some(v) = me.upgrade() {
                        v.borrow_mut().check_alerts();
                    }
                });
            }
            None => self.remind_timer.stop(),
        }
    }

    fn alert_done(&mut self, snooze: bool) {
        let Some(a) = self.alerts.first().cloned() else { return };
        let _ = if snooze {
            reminders::snooze(&self.store, &a, self.now() + SNOOZE)
        } else {
            reminders::dismiss(&self.store, &a, unix_now())
        };
        self.check_alerts();
    }

    /// Opens the Calendar page on the reminder's day; the reminder counts as seen.
    fn alert_open(&mut self) {
        let Some(date) = self.alerts.first().map(|a| a.date) else { return };
        self.alert_done(false);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_page(5);
        }
        self.select(date);
    }

    /// Midnight: "today" moves on, and the month views with it if they showed the old one.
    fn new_day(&mut self, day: Date) {
        let was = (self.today.year(), self.today.month());
        // Only `--next-day-in` gets here before the clock does; it moves the clock along.
        let behind = day - self.now().date();
        if behind.is_positive() {
            self.clock_shift += behind;
        }
        if self.selected == self.today {
            self.selected = day;
        }
        if self.month == was {
            self.month = (day.year(), day.month());
        }
        if self.home_month == was {
            self.home_month = (day.year(), day.month());
        }
        self.today = day;
        self.refresh();
        self.check_alerts();
        // Once a day is enough to notice the monthly refresh is due.
        self.fetch_holidays();
    }

    fn agenda(&self) -> Vec<AgendaDay> {
        let from = self.today;
        let to = from + Duration::days(AGENDA_DAYS);
        let events = calendar::occurrences(&self.store, from, to).unwrap_or_default();
        let marks = self.marks(from, to);
        let f = self.agenda_filter;
        // Holidays go with the occasions.
        let hols = if f == 0 || f == 2 { holidays::between(&self.store, from, to).unwrap_or_default() } else { Vec::new() };
        let mut out = Vec::new();
        let mut date = from;
        while date <= to {
            let mut entries: Vec<CalEntry> = hols.iter().filter(|h| h.date == date).map(holiday_entry).collect();
            entries.extend(events
                .iter()
                .filter(|o| o.date == date)
                .filter(|o| f == 0 || (f == 1 && o.event.kind == Kind::Deadline) || (f == 2 && o.event.kind == Kind::Occasion))
                .map(event_entry));
            entries.extend(
                marks
                    .iter()
                    .filter(|m| m.date == date)
                    .filter(|m| match m.kind {
                        MarkKind::Task { .. } => f == 0,
                        _ => f == 0 || f == 3,
                    })
                    .map(mark_entry),
            );
            // Today always shows, even when empty.
            if !entries.is_empty() || date == self.today {
                let title = format!("{} {} {}", short(date.weekday()), date.day(), short(date.month()));
                let title = if date == self.today { format!("Today · {title}") } else { title };
                out.push(AgendaDay { title: title.into(), entries: ModelRc::new(VecModel::from(entries)) });
            }
            date += Duration::days(1);
        }
        out
    }

    fn toggle_remind(&mut self, index: usize) {
        let Some(form) = &mut self.form else { return };
        let Some(&(offset, _)) = reminders::CHOICES.get(index) else { return };
        if let Some(pos) = form.remind.iter().position(|o| *o == offset) {
            form.remind.remove(pos);
        } else {
            form.remind.push(offset);
        }
        let flags: Vec<bool> = reminders::CHOICES.iter().map(|(o, _)| form.remind.contains(o)).collect();
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<Cal>().set_remind(ModelRc::new(VecModel::from(flags)));
        }
    }

    fn marks(&self, from: Date, to: Date) -> Vec<DayMark> {
        let mut out = Vec::new();
        for (id, s) in &self.sources {
            if !schedule::enabled(&self.store, id) {
                continue;
            }
            out.extend(s.marks(&self.store, from, to, self.today).unwrap_or_default());
        }
        out
    }

    fn refresh(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        self.refresh_home(&ui);
        let g = ui.global::<Cal>();
        let (year, month) = self.month;
        g.set_month_label(format!("{month} {year}").into());

        let start = grid_start(year, month, Week::load(&self.store));
        let end = start + Duration::days(41);
        let events = calendar::occurrences(&self.store, start, end).unwrap_or_default();
        let hols = holidays::between(&self.store, start, end).unwrap_or_default();
        let marks = self.marks(start, end);
        let cells: Vec<CalCell> = (0..42)
            .map(|i| {
                let date = start + Duration::days(i);
                let mut entries: Vec<CalEntry> = hols.iter().filter(|h| h.date == date).map(holiday_entry).collect();
                entries.extend(events.iter().filter(|o| o.date == date).map(event_entry));
                entries.extend(
                    marks.iter().filter(|m| m.date == date && matches!(m.kind, MarkKind::Task { .. })).map(mark_entry),
                );
                let more = entries.len().saturating_sub(CELL_ENTRIES);
                entries.truncate(CELL_ENTRIES);
                CalCell {
                    day: date.day() as i32,
                    date: date.to_string().into(),
                    out: date.month() != month,
                    today: date == self.today,
                    deadline: events.iter().any(|o| o.date == date && o.event.kind == Kind::Deadline),
                    dot: dot(&marks, date),
                    entries: ModelRc::new(VecModel::from(entries)),
                    more: more as i32,
                }
            })
            .collect();
        g.set_cells(ModelRc::new(VecModel::from(cells)));

        let day = self.selected;
        g.set_selected(day.to_string().into());
        g.set_day_title(format!("{} {} {}", day.weekday(), day.day(), short(day.month())).into());
        g.set_day_sub(relative(self.today, day).into());
        // The selected day can sit outside the grid only for a moment (it moves the month), but be safe.
        let inside = day >= start && day <= end;
        let day_hols = if inside { hols } else { holidays::between(&self.store, day, day).unwrap_or_default() };
        let mut entries: Vec<CalEntry> = day_hols.iter().filter(|h| h.date == day).map(holiday_entry).collect();
        entries.extend(events.iter().filter(|o| o.date == day).map(event_entry));
        let day_marks = if inside { marks } else { self.marks(day, day) };
        entries.extend(day_marks.iter().filter(|m| m.date == day).map(mark_entry));
        g.set_day_entries(ModelRc::new(VecModel::from(entries)));

        let next = calendar::upcoming(&self.store, self.today).unwrap_or_default();
        let next_hols =
            holidays::between(&self.store, self.today, self.today + Duration::days(calendar::UPCOMING_DAYS)).unwrap_or_default();
        g.set_countdowns(ModelRc::new(VecModel::from(countdowns(self.today, &next, &next_hols))));
        let upcoming_row = |date: Date, title: &str, star: bool, holiday: bool, id: i32| UpcomingRow {
            day: date.day().to_string().into(),
            weekday: short(date.weekday()).into(),
            title: title.into(),
            until: relative(self.today, date).into(),
            star,
            holiday,
            id,
        };
        let mut upcoming: Vec<(Date, UpcomingRow)> = next
            .iter()
            .map(|o| (o.date, upcoming_row(o.date, &o.event.title, o.event.kind == Kind::Occasion, false, o.event.id as i32)))
            .chain(next_hols.iter().map(|h| (h.date, upcoming_row(h.date, &h.title, false, true, -1))))
            .collect();
        upcoming.sort_by_key(|(date, _)| *date);
        let upcoming: Vec<UpcomingRow> = upcoming.into_iter().map(|(_, r)| r).collect();
        g.set_upcoming(ModelRc::new(VecModel::from(upcoming)));
        g.set_empty(calendar::is_empty(&self.store).unwrap_or(true));
        g.set_agenda_filter(self.agenda_filter);
        g.set_agenda(ModelRc::new(VecModel::from(self.agenda())));
    }

    /// The home widget: same marks, smaller (blue date, star, dot).
    fn refresh_home(&self, ui: &MainWindow) {
        let (year, month) = self.home_month;
        let mut cells = month_cells(year, month, self.today, Week::load(&self.store));
        let first = Date::from_calendar_date(year, month, 1).expect("valid month");
        let last = first + Duration::days(month.length(year) as i64 - 1);
        let events = calendar::occurrences(&self.store, first, last).unwrap_or_default();
        let hols = holidays::between(&self.store, first, last).unwrap_or_default();
        let marks = self.marks(first, last);
        for c in cells.iter_mut().filter(|c| !c.blank) {
            let Some(date) = parse_day(&c.date) else { continue };
            c.deadline = events.iter().any(|o| o.date == date && o.event.kind == Kind::Deadline);
            c.holiday = hols.iter().any(|h| h.date == date);
            c.star = events.iter().any(|o| o.date == date && o.event.kind == Kind::Occasion);
            c.dot = dot(&marks, date);
        }
        ui.set_month_label(format!("{month} {year}").into());
        ui.set_days(ModelRc::new(VecModel::from(cells)));
    }

    fn select(&mut self, date: Date) {
        self.selected = date;
        self.month = (date.year(), date.month());
        self.refresh();
    }

    fn open_form(&mut self, id: Option<i64>, date: Date) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<Cal>();
        let event = id.and_then(|id| calendar::get_event(&self.store, id).ok().flatten());
        let date = event.as_ref().map_or(date, |e| e.date);
        g.set_edit_id(event.as_ref().map_or(-1, |e| e.id as i32));
        g.set_kind(event.as_ref().map_or(0, |e| i32::from(e.kind == Kind::Occasion)));
        g.set_title(event.as_ref().map(|e| e.title.as_str()).unwrap_or_default().into());
        g.set_time(event.as_ref().and_then(|e| e.time.as_deref()).unwrap_or_default().into());
        g.set_repeats(event.as_ref().map_or(0, |e| Repeats::ALL.iter().position(|r| *r == e.repeats).unwrap_or(0) as i32));
        g.set_note(event.as_ref().map(|e| e.note.as_str()).unwrap_or_default().into());
        g.set_error(SharedString::new());
        g.set_date_label(long_date(date).into());
        let remind = match &event {
            Some(e) => reminders::reminders(&self.store, e.id).unwrap_or_default(),
            None => reminders::DEFAULT.to_vec(),
        };
        let flags: Vec<bool> = reminders::CHOICES.iter().map(|(o, _)| remind.contains(o)).collect();
        g.set_remind(ModelRc::new(VecModel::from(flags)));
        self.form = Some(Form { id: event.map(|e| e.id), date, remind });
        g.set_editing(true);
    }

    fn shift_date(&mut self, days: i64) {
        let Some(form) = &mut self.form else { return };
        form.date += Duration::days(days);
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<Cal>().set_date_label(long_date(form.date).into());
        }
    }

    fn save(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<Cal>();
        let Some(form) = &self.form else { return };
        let input = EventInput {
            kind: if g.get_kind() == 1 { Kind::Occasion } else { Kind::Deadline },
            title: g.get_title().to_string(),
            date: form.date,
            time: g.get_time().to_string(),
            repeats: Repeats::ALL.get(g.get_repeats() as usize).copied().unwrap_or(Repeats::Never),
            note: g.get_note().to_string(),
        };
        let (input, time) = match input.validate() {
            Ok(v) => v,
            Err(e) => {
                g.set_error(e.message().into());
                return;
            }
        };
        let id = match form.id {
            Some(id) => calendar::update_event(&self.store, id, &input, time.as_deref()).ok().filter(|ok| *ok).map(|_| id),
            None => calendar::add_event(&self.store, &input, time.as_deref(), unix_now()).ok().map(|e| e.id),
        };
        let saved = id.is_some_and(|id| reminders::set_reminders(&self.store, id, &form.remind).is_ok());
        if !saved {
            g.set_error("Couldn’t save. Try again.".into());
            return;
        }
        let date = form.date;
        self.close_form(&ui);
        self.clear_undo(&ui);
        self.select(date);
        self.check_alerts();
    }

    fn remove(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let Some(id) = self.form.as_ref().and_then(|f| f.id) else { return };
        let title = calendar::get_event(&self.store, id).ok().flatten().map(|e| e.title).unwrap_or_default();
        if !calendar::remove_event(&self.store, id, unix_now()).unwrap_or(false) {
            return;
        }
        self.close_form(&ui);
        self.removed = Some(id);
        ui.global::<Cal>().set_undo_text(format!("Removed “{title}”").into());
        let weak = self.ui.clone();
        self.undo_timer.start(slint::TimerMode::SingleShot, std::time::Duration::from_secs(8), move || {
            if let Some(ui) = weak.upgrade() {
                ui.global::<Cal>().set_undo_text(SharedString::new());
            }
        });
        self.refresh();
        self.check_alerts();
    }

    fn undo(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        if let Some(id) = self.removed.take() {
            let _ = calendar::restore_event(&self.store, id);
        }
        self.clear_undo(&ui);
        self.refresh();
        self.check_alerts();
    }

    fn close_form(&mut self, ui: &MainWindow) {
        self.form = None;
        ui.global::<Cal>().set_editing(false);
    }

    fn clear_undo(&mut self, ui: &MainWindow) {
        self.removed = None;
        self.undo_timer.stop();
        ui.global::<Cal>().set_undo_text(SharedString::new());
    }
}

/// `today` can differ from the real date (`--day`); `clock` sets the time of day (`--clock`, testing).
impl CalendarView {
    /// The Holidays global: the chosen country and the status line under it.
    fn show_holidays(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<Holidays>();
        let code = holidays::country(&self.store).ok().flatten().unwrap_or_default();
        g.set_chosen(holidays::index_of(&code).map_or(-1, |i| i as i32));
        let status = if code.is_empty() {
            String::new()
        } else if self.fetching {
            "Downloading the holidays…".into()
        } else if self.fetch_failed {
            "Couldn’t download the holidays. Trying again tomorrow or at the next start.".into()
        } else {
            let year = self.today.year();
            let jan = Date::from_calendar_date(year, Month::January, 1).expect("1 January");
            let dec = Date::from_calendar_date(year, Month::December, 31).expect("31 December");
            let n = holidays::between(&self.store, jan, dec).map(|h| h.len()).unwrap_or(0);
            format!("{n} holidays in {year}, from Google Calendar.")
        };
        g.set_status(status.into());
    }

    /// Downloads the chosen country's feed when it was never fetched or is a month old.
    fn fetch_holidays(&mut self) {
        if self.fetching {
            return;
        }
        let Ok(Some(code)) = holidays::needs_fetch(&self.store, unix_now()) else { return };
        let Some(url) = holidays::feed_url(&code) else { return };
        self.fetching = true;
        self.fetch_failed = false;
        self.show_holidays();
        let (inbox, weak) = (self.fetch_inbox.clone(), self.ui.clone());
        std::thread::spawn(move || {
            let days = HttpFetcher::new()
                .get_text(&url, &[])
                .ok()
                .filter(|(status, _)| *status == 200)
                .map(|(_, body)| holidays::parse_ics(&body))
                .filter(|days| !days.is_empty());
            *inbox.lock().unwrap_or_else(|e| e.into_inner()) = Some((code, days));
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.global::<Holidays>().invoke_fetched();
                }
            });
        });
    }

    /// Takes in a finished download, unless the user picked another country meanwhile.
    fn holidays_fetched(&mut self) {
        let Some((code, days)) = self.fetch_inbox.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        self.fetching = false;
        let current = holidays::country(&self.store).ok().flatten().unwrap_or_default();
        if current == code {
            match days {
                Some(days) => {
                    self.fetch_failed = holidays::store_fetched(&self.store, &code, &days, unix_now()).is_err();
                    self.refresh();
                }
                None => self.fetch_failed = true,
            }
        }
        self.show_holidays();
        // The choice changed while this one downloaded.
        if current != code {
            self.fetch_holidays();
        }
    }

    fn choose_country(&mut self, index: i32) {
        let code = usize::try_from(index).ok().and_then(|i| holidays::COUNTRIES.get(i)).map_or("", |c| c.0);
        let _ = holidays::set_country(&self.store, code);
        self.fetch_failed = false;
        self.refresh();
        self.show_holidays();
        self.fetch_holidays();
    }
}

/// The Windows region as an ISO code ("EG"), for the first guess at the user's country.
#[cfg(windows)]
fn os_country() -> Option<String> {
    use windows_sys::Win32::Globalization::GetUserDefaultGeoName;
    let mut buf = [0u16; 16];
    // SAFETY: the buffer and its length match; the call writes at most that many UTF-16 units.
    let n = unsafe { GetUserDefaultGeoName(buf.as_mut_ptr(), buf.len() as i32) };
    (n > 1).then(|| String::from_utf16_lossy(&buf[..n as usize - 1]))
}
/// The region of the locale as an ISO code: LC_ALL, then LC_TIME (the region's formats, which desktops set
/// on their own), then LANG; the first with a region counts ("ar_EG.UTF-8" → "EG"; "C.UTF-8" has none).
#[cfg(not(windows))]
fn os_country() -> Option<String> {
    ["LC_ALL", "LC_TIME", "LANG"].into_iter().find_map(|k| locale_region(&std::env::var(k).ok()?))
}

/// "en_US.UTF-8", "sr_RS@latin" → "US", "RS". None without a two-letter region.
#[cfg_attr(windows, allow(dead_code))]
fn locale_region(locale: &str) -> Option<String> {
    let region = locale.split(['.', '@']).next()?.split_once('_')?.1;
    (region.len() == 2 && region.chars().all(|c| c.is_ascii_alphabetic())).then(|| region.to_ascii_uppercase())
}

/// The country picker, the first guess from the OS region (only while nobody chose), and the first
/// download. `--country <ISO>` sets the country (testing; "" for none).
fn install_holidays(ui: &MainWindow, view: &Rc<RefCell<CalendarView>>) {
    let g = ui.global::<Holidays>();
    let names: Vec<SharedString> = holidays::COUNTRIES.iter().map(|c| c.1.into()).collect();
    g.set_names(ModelRc::new(VecModel::from(names)));
    {
        let v = view.borrow();
        let flag = std::env::args().skip_while(|a| a != "--country").nth(1);
        if let Some(code) = flag {
            let _ = holidays::set_country(&v.store, &code);
        } else if holidays::country(&v.store).ok().flatten().is_none() {
            if let Some(code) = os_country().filter(|c| holidays::index_of(c).is_some()) {
                let _ = holidays::set_country(&v.store, &code);
            }
        }
    }
    let weak = Rc::downgrade(view);
    g.on_choose(move |i| {
        if let Some(v) = weak.upgrade() {
            v.borrow_mut().choose_country(i);
        }
    });
    let weak = Rc::downgrade(view);
    g.on_fetched(move || {
        if let Some(v) = weak.upgrade() {
            v.borrow_mut().holidays_fetched();
        }
    });
    let mut v = view.borrow_mut();
    v.show_holidays();
    v.fetch_holidays();
}

pub fn install(
    ui: &MainWindow,
    store: Rc<Store>,
    sources: Vec<(&'static str, Box<dyn MarkSource>)>,
    day: &Rc<Today>,
    clock: Option<Time>,
) -> Rc<RefCell<CalendarView>> {
    let today = day.get();
    let real = local_now();
    let wanted = PrimitiveDateTime::new(today, clock.unwrap_or(real.time()));
    let view = Rc::new_cyclic(|me| {
        RefCell::new(CalendarView {
            me: me.clone(),
            store,
            sources,
            ui: ui.as_weak(),
            today,
            clock_shift: wanted - real,
            month: (today.year(), today.month()),
            home_month: (today.year(), today.month()),
            selected: today,
            form: None,
            removed: None,
            undo_timer: slint::Timer::default(),
            agenda_filter: 0,
            alerts: Vec::new(),
            remind_timer: slint::Timer::default(),
            fetching: false,
            fetch_failed: false,
            fetch_inbox: Arc::default(),
        })
    });
    install_holidays(ui, &view);
    let on0 = |f: fn(&mut CalendarView)| {
        let v = Rc::downgrade(&view);
        move || {
            if let Some(v) = v.upgrade() {
                f(&mut v.borrow_mut());
            }
        }
    };
    let on_date = |f: fn(&mut CalendarView, Date)| {
        let v = Rc::downgrade(&view);
        move |s: SharedString| {
            if let (Some(v), Some(date)) = (v.upgrade(), parse_day(&s)) {
                f(&mut v.borrow_mut(), date);
            }
        }
    };

    ui.on_month_prev(on0(|v| {
        v.home_month = step_month(v.home_month, -1);
        v.refresh();
    }));
    ui.on_month_next(on0(|v| {
        v.home_month = step_month(v.home_month, 1);
        v.refresh();
    }));

    let g = ui.global::<Cal>();
    g.on_prev(on0(|v| {
        v.month = step_month(v.month, -1);
        v.refresh();
    }));
    g.on_next(on0(|v| {
        v.month = step_month(v.month, 1);
        v.refresh();
    }));
    g.on_go_today(on0(|v| {
        let today = v.today;
        v.select(today);
    }));
    g.on_shown(on0(|v| v.refresh()));
    g.on_select(on_date(CalendarView::select));
    g.on_add({
        let v = Rc::downgrade(&view);
        move |s| {
            let Some(v) = v.upgrade() else { return };
            let mut v = v.borrow_mut();
            let date = parse_day(&s).unwrap_or(v.selected);
            v.open_form(None, date);
        }
    });
    g.on_edit({
        let v = Rc::downgrade(&view);
        move |id| {
            let Some(v) = v.upgrade() else { return };
            let mut v = v.borrow_mut();
            let date = v.selected;
            v.open_form(Some(id.into()), date);
        }
    });
    g.on_shift_date({
        let v = Rc::downgrade(&view);
        move |days| {
            if let Some(v) = v.upgrade() {
                v.borrow_mut().shift_date(days.into());
            }
        }
    });
    g.on_save(on0(CalendarView::save));
    g.on_remove(on0(CalendarView::remove));
    g.on_undo(on0(CalendarView::undo));
    g.on_cancel({
        let v = Rc::downgrade(&view);
        move || {
            let Some(v) = v.upgrade() else { return };
            let mut v = v.borrow_mut();
            if let Some(ui) = v.ui.upgrade() {
                v.close_form(&ui);
            }
        }
    });

    g.on_toggle_remind({
        let v = Rc::downgrade(&view);
        move |i| {
            if let Some(v) = v.upgrade() {
                v.borrow_mut().toggle_remind(i as usize);
            }
        }
    });
    g.on_set_filter({
        let v = Rc::downgrade(&view);
        move |f| {
            if let Some(v) = v.upgrade() {
                let mut v = v.borrow_mut();
                v.agenda_filter = f;
                v.refresh();
            }
        }
    });
    g.on_alert_snooze(on0(|v| v.alert_done(true)));
    g.on_alert_dismiss(on0(|v| v.alert_done(false)));
    g.on_alert_open(on0(CalendarView::alert_open));

    {
        let mut v = view.borrow_mut();
        v.refresh();
        v.check_alerts();
    }
    let v = Rc::downgrade(&view);
    day.on_change(move |d| {
        if let Some(v) = v.upgrade() {
            v.borrow_mut().new_day(d);
        }
    });
    view
}

/// Sample deadlines and occasions around `today` for `--demo` (mockup calendar.html A). The expense report
/// reminds at 10:00 today (`--clock 10:15` shows the card).
pub fn seed_demo(store: &Store, today: Date) -> daily_wisp_core::Result<()> {
    let day = |n: i64| today + Duration::days(n);
    let monthly_5 = Date::from_calendar_date(today.year(), today.month(), 5).expect("5th exists");
    let events = [
        (Kind::Deadline, "Q4 slide deck to Omar", day(2), "09:30", Repeats::Never, "", &[1440, 0][..]),
        (Kind::Deadline, "Expense report", day(0), "11:00", Repeats::Never, "", &[60]),
        (Kind::Deadline, "Visa photos", day(5), "", Repeats::Never, "", &[1440]),
        (Kind::Deadline, "Renew residence permit", day(12), "", Repeats::Yearly, "Passport and two photos", &[10_080, 1440]),
        (Kind::Occasion, "Dad’s birthday", Date::from_calendar_date(1966, day(12).month(), day(12).day()).unwrap_or(day(12)), "", Repeats::Yearly, "", &[1440]),
        (Kind::Deadline, "Electricity bill", monthly_5, "", Repeats::Monthly, "", &[1440]),
        (Kind::Deadline, "Tax filing Q3", day(-4), "", Repeats::Never, "", &[1440]),
    ];
    for (kind, title, date, time, repeats, note, remind) in events {
        let input = EventInput { kind, title: title.into(), date, time: time.into(), repeats, note: note.into() };
        let (input, time) = input.validate().expect("demo events are valid");
        let event = calendar::add_event(store, &input, time.as_deref(), 0)?;
        reminders::set_reminders(store, event.id, remind)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(m: Month, day: u8) -> Date {
        Date::from_calendar_date(2026, m, day).unwrap()
    }

    #[test]
    fn region_from_a_locale() {
        assert_eq!(locale_region("ar_EG.UTF-8").as_deref(), Some("EG"));
        assert_eq!(locale_region("en_us").as_deref(), Some("US"));
        assert_eq!(locale_region("sr_RS@latin").as_deref(), Some("RS"));
        assert_eq!(locale_region("de_DE.UTF-8@euro").as_deref(), Some("DE"));
        // No region, or not a two-letter one.
        assert_eq!(locale_region("C.UTF-8"), None);
        assert_eq!(locale_region("POSIX"), None);
        assert_eq!(locale_region("es_419.UTF-8"), None);
        assert_eq!(locale_region(""), None);
    }

    #[test]
    fn november_2026_starts_on_sunday() {
        let today = d(Month::November, 14);
        let cells = month_cells(2026, Month::November, today, Week::Western);
        assert_eq!(cells.iter().take_while(|c| c.blank).count(), 6);
        // Saturday first: only Saturday the 31st is blank.
        let cells = month_cells(2026, Month::November, today, Week::MiddleEast);
        assert_eq!(cells.iter().take_while(|c| c.blank).count(), 1);
        assert_eq!(cells.iter().filter(|c| !c.blank).count(), 30);
        assert!(cells.iter().find(|c| c.today).is_some_and(|c| c.day == 14 && c.date == "2026-11-14"));
    }

    #[test]
    fn page_grid_starts_on_the_monday_before() {
        assert_eq!(grid_start(2026, Month::November, Week::Western), d(Month::October, 26));
        // June 2026 starts on a Monday.
        assert_eq!(grid_start(2026, Month::June, Week::Western), d(Month::June, 1));
        assert_eq!(grid_start(2026, Month::November, Week::MiddleEast), d(Month::October, 31));
        assert_eq!(grid_start(2026, Month::June, Week::MiddleEast), d(Month::May, 30));
        assert_eq!(step_month((2026, Month::December), 1), (2027, Month::January));
        assert_eq!(step_month((2026, Month::January), -1), (2025, Month::December));
    }

    #[test]
    fn week_layouts() {
        let names = |w: Week| w.days().map(short).collect::<Vec<_>>().join(" ");
        assert_eq!(names(Week::Western), "Mon Tue Wed Thu Fri Sat Sun");
        assert_eq!(names(Week::MiddleEast), "Sat Sun Mon Tue Wed Thu Fri");
        let off = |w: Week| w.days().filter(|d| w.off(*d)).map(short).collect::<Vec<_>>();
        assert_eq!(off(Week::Western), ["Sat", "Sun"]);
        assert_eq!(off(Week::MiddleEast), ["Fri"]);
    }

    #[test]
    fn relative_labels() {
        let today = d(Month::November, 16);
        assert_eq!(relative(today, today), "today");
        assert_eq!(relative(today, d(Month::November, 17)), "tomorrow");
        assert_eq!(relative(today, d(Month::November, 28)), "in 12 days");
        assert_eq!(relative(today, d(Month::November, 12)), "4 days ago");
        assert_eq!(long_date(d(Month::November, 26)), "Thu 26 Nov 2026");
    }
}
