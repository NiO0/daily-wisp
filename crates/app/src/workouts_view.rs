//! The Workouts page (ui/workouts.slint) over the workouts module.
//!
//! Today's session is the exercises planned for today's weekday plus any already logged today
//! (handover 19). On a rest day, "Start a session today" pulls in the next training day's exercises.
//! The "This Week" strip (from the week's first day, Settings, Week) shows each day's plan and a green dot for a day with sets or
//! a red one for a planned day that passed without any; clicking a day shows its plan for editing.
//! Progression comes later. The day moves on at midnight, except during a session: while a set was
//! logged in the last two hours, sets still log to the day the session began.

use std::cell::Cell;
use std::rc::Rc;

use minimal_feed_core::Store;
use minimal_feed_workouts::progression::{self, format_number, parse_levels};
use minimal_feed_workouts::{self as workouts, on_day, Days, DifficultyKind, Exercise, ExerciseInput, Proposal, Rule, StepKind};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use time::{Date, Duration};

use minimal_feed_workouts::progression::{EventKind, Target};
use minimal_feed_workouts::stats::{self, SessionBest};

use crate::day::Today;
use minimal_feed_core::week::Week;
use crate::{ChangeData, ExerciseData, MainWindow, ProgressRow, ProposalData, WeekDay, Workouts};

const DAY_NAMES: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// How long after the last set a session counts as still going (it holds back the midnight rollover).
const SESSION_GAP: i64 = 2 * 3600;

struct View {
    store: Rc<Store>,
    today: Cell<Date>,
    /// The app's date, when it moved on during a session.
    next_day: Cell<Option<Date>>,
    retry: slint::Timer,
    /// The week day being viewed instead of today (0 Monday .. 6 Sunday).
    viewing: Cell<Option<u8>>,
    /// "Start a session today" on a rest day: the weekday whose plan joins today's session.
    anyway: Cell<Option<u8>>,
    /// The form's training days.
    form_days: Cell<Days>,
    /// Progress card range: 0 the last 8 weeks, 1 the last year.
    progress_range: Cell<u8>,
}

/// Weeks in a row with at least one session, counting back from this week. A week still in progress
/// without a session yet does not break the streak; it starts from last week instead.
fn streak_weeks(trained: &[Date], this_week: Date, layout: Week) -> i32 {
    let starts: std::collections::HashSet<Date> =
        trained.iter().map(|d| *d - Duration::days(layout.column(d.weekday()) as i64)).collect();
    let mut week = this_week;
    if !starts.contains(&week) {
        week -= Duration::days(7);
    }
    let mut n = 0;
    while starts.contains(&week) {
        n += 1;
        week -= Duration::days(7);
    }
    n
}

/// Sparkline path in a 100 × 30 box. Each point is (x from 0 to 1, best set, first of a new level);
/// a new level starts a new line, since its reps do not compare with the level before.
fn spark_path(points: &[(f32, u32, bool)]) -> String {
    let Some(lo) = points.iter().map(|p| p.1).min() else { return String::new() };
    let hi = points.iter().map(|p| p.1).max().unwrap_or(lo);
    let y = |best: u32| {
        if hi == lo { 15.0 } else { 27.0 - (best - lo) as f32 / (hi - lo) as f32 * 24.0 }
    };
    let mut path = String::new();
    for (i, (x, best, new_level)) in points.iter().enumerate() {
        let (x, y) = (x.clamp(0.0, 1.0) * 98.0 + 1.0, y(*best));
        let lone = points.get(i + 1).is_none_or(|next| next.2) && (i == 0 || *new_level);
        if i == 0 || *new_level {
            path += &format!("M {x:.1} {y:.1} ");
        } else {
            path += &format!("L {x:.1} {y:.1} ");
        }
        // A single point would draw nothing; give it a short dash.
        if lone {
            path += &format!("M {:.1} {y:.1} L {:.1} {y:.1} ", x - 1.0, x + 1.0);
        }
    }
    path.trim_end().to_string()
}

/// "Sat 14 Nov" from `YYYY-MM-DD`.
fn short_date(day: &str) -> String {
    crate::parse_date(day)
        .map(|d| format!("{:.3} {} {:.3}", d.weekday().to_string(), d.day(), d.month().to_string()))
        .unwrap_or_else(|| day.to_string())
}

fn change_text(kind: EventKind, before: &Target, after: &Target) -> String {
    match kind {
        EventKind::Held => format!("Held at {}", before.label()),
        _ => format!("{} → {}", before.label(), after.label()),
    }
}

fn weekday(date: Date) -> u8 {
    date.weekday().number_days_from_monday()
}

/// "Monday 16 Nov"
fn long_date(date: Date) -> String {
    format!("{} {} {:.3}", date.weekday(), date.day(), date.month().to_string())
}

fn exercises_word(n: usize) -> &'static str {
    if n == 1 { "exercise" } else { "exercises" }
}

impl View {
    fn today_str(&self) -> String {
        self.today.get().to_string()
    }

    /// Moves on to the app's new date, unless a session is still going; then tries again two hours
    /// after its last set.
    fn roll(self: &Rc<Self>, ui: &MainWindow) {
        let Some(day) = self.next_day.get() else { return };
        let last = workouts::sets_on(&self.store, &self.today_str()).unwrap_or_default().iter().map(|s| s.logged_at).max();
        let wait = last.map_or(0, |at| at + SESSION_GAP - crate::deck_view::unix_now());
        if wait > 0 {
            let (view, weak) = (Rc::downgrade(self), ui.as_weak());
            self.retry.start(slint::TimerMode::SingleShot, std::time::Duration::from_secs(wait as u64 + 1), move || {
                if let (Some(v), Some(ui)) = (view.upgrade(), weak.upgrade()) {
                    v.roll(&ui);
                }
            });
            return;
        }
        self.next_day.set(None);
        self.today.set(day);
        self.anyway.set(None);
        self.clear_undo(ui);
        self.refresh(ui, None);
    }

    /// The first day of this week (Settings, Week: Monday or Saturday).
    fn week_start(&self) -> Date {
        let today = self.today.get();
        today - Duration::days(Week::load(&self.store).column(today.weekday()) as i64)
    }

    /// Reps the stepper starts at for the exercise's next set: the same set last time, else the
    /// set just logged today, else the bottom of the range.
    fn suggested_reps(&self, ex: &Exercise) -> u32 {
        let today: Vec<u32> = workouts::sets_on(&self.store, &self.today_str())
            .unwrap_or_default()
            .into_iter()
            .filter(|s| s.exercise_id == ex.id)
            .map(|s| s.reps)
            .collect();
        let last = workouts::last_time(&self.store, ex.id, &self.today_str()).unwrap_or_default();
        last.get(today.len()).or(today.last()).copied().unwrap_or(ex.rep_min)
    }

    /// The next training day after today within a week: (days ahead, its weekday, exercise count).
    fn next_session(&self, plan: &[Exercise]) -> Option<(i64, u8, usize)> {
        let wd = weekday(self.today.get());
        (1..=7).find_map(|ahead| {
            let w = (wd + ahead) % 7;
            let n = plan.iter().filter(|e| on_day(e.days, w)).count();
            (n > 0).then_some((ahead as i64, w, n))
        })
    }

    fn week(&self, plan: &[Exercise]) -> (Vec<WeekDay>, i32, i32) {
        let start = self.week_start();
        let end = start + Duration::days(6);
        let trained = workouts::trained_days(&self.store, &start.to_string(), &end.to_string()).unwrap_or_default();
        let (mut done, mut planned) = (0, 0);
        let days = (0..7i64)
            .map(|c| {
                let date = start + Duration::days(c);
                let i = weekday(date);
                let n = plan.iter().filter(|e| on_day(e.days, i)).count();
                let was_trained = trained.contains(&date.to_string());
                done += was_trained as i32;
                planned += (n > 0) as i32;
                WeekDay {
                    name: DAY_NAMES[i as usize].into(),
                    date: date.day().to_string().into(),
                    plan: if n > 0 { format!("{n} ex").into() } else { "Rest".into() },
                    state: if was_trained { 1 } else if n > 0 && date < self.today.get() { 2 } else { 0 },
                    today: date == self.today.get(),
                    weekday: i as i32,
                }
            })
            .collect();
        (days, done, planned)
    }

    fn row(&self, ex: &Exercise, logged: Vec<i32>, last: Vec<u32>) -> ExerciseData {
        ExerciseData {
            id: ex.id as i32,
            name: ex.name.as_str().into(),
            tag: ex.difficulty_label().into(),
            target: ex.target_label().into(),
            tempo: ex.tempo.as_str().into(),
            sets: ex.sets as i32,
            rep_min: ex.rep_min as i32,
            rep_max: ex.rep_max as i32,
            done: logged.len() as u32 >= ex.sets,
            next: ex.rep_min as i32,
            logged: ModelRc::new(VecModel::from(logged)),
            last: if last.is_empty() {
                SharedString::new()
            } else {
                let reps: Vec<String> = last.iter().map(u32::to_string).collect();
                format!("Last time: {}", reps.join(", ")).into()
            },
        }
    }

    /// What the progression rules propose today, one banner per exercise.
    fn proposals(&self, plan: &[Exercise]) -> Vec<ProposalData> {
        // "All sets at 10 for 2 sessions" reads as the middle of a sentence after the name.
        let lower = |s: &str| {
            let mut c = s.chars();
            c.next().map(|f| f.to_lowercase().chain(c).collect::<String>()).unwrap_or_default()
        };
        plan.iter()
            .filter_map(|ex| {
                let p = progression::propose(&self.store, ex, &self.today_str()).ok()??;
                let name = &ex.name;
                Some(match p {
                    Proposal::Step { from, to, reason } => ProposalData {
                        id: ex.id as i32,
                        kind: 0,
                        title: format!("{name}: {}. Ready for the next step?", lower(&reason)).into(),
                        from: from.label().into(),
                        to: to.label().into(),
                        rule: ex.rule.describe().into(),
                    },
                    Proposal::EaseBack { from, to, reason } => ProposalData {
                        id: ex.id as i32,
                        kind: 1,
                        title: format!("{name}: {}. Go back one step?", lower(&reason)).into(),
                        from: from.label().into(),
                        to: to.label().into(),
                        rule: "Rule: one miss holds, two in a row go back".into(),
                    },
                    Proposal::Stuck { reason } => ProposalData {
                        id: ex.id as i32,
                        kind: 2,
                        title: format!("{name}: {}", lower(&reason)).into(),
                        from: SharedString::new(),
                        to: SharedString::new(),
                        rule: ex.rule.describe().into(),
                    },
                })
            })
            .collect()
    }

    /// The Progress card: tiles, then one row per exercise with sessions in the range.
    fn progress(&self, ui: &MainWindow, plan: &[Exercise]) {
        let g = ui.global::<Workouts>();
        let week_start = self.week_start();
        let (week_from, week_to) = (week_start.to_string(), (week_start + Duration::days(6)).to_string());
        let range_days = if self.progress_range.get() == 1 { 364 } else { 55 };
        let start = self.today.get() - Duration::days(range_days);

        let year_ago = (self.today.get() - Duration::days(371)).to_string();
        let trained: Vec<Date> = workouts::trained_days(&self.store, &year_ago, &self.today_str())
            .unwrap_or_default()
            .iter()
            .filter_map(|d| crate::parse_date(d))
            .collect();
        g.set_streak(streak_weeks(&trained, week_start, Week::load(&self.store)));
        g.set_reps_week(stats::reps_between(&self.store, &week_from, &week_to).unwrap_or(0) as i32);

        let mut records_week = 0;
        let mut rows = Vec::new();
        for ex in plan {
            let all = stats::session_bests(&self.store, ex.id, "").unwrap_or_default();
            records_week += all.iter().filter(|b| b.record && b.day >= week_from).count() as i32;
            let shown: Vec<&SessionBest> = all.iter().filter(|b| b.day >= start.to_string()).collect();
            let Some(last) = shown.last() else { continue };
            // Best at the latest level, and how this week compares with the weeks before at that level.
            let level: Vec<&SessionBest> = all.iter().filter(|b| b.same_level(last)).collect();
            let best = level.iter().map(|b| b.best).max().unwrap_or(0);
            let this_week = level.iter().filter(|b| b.day >= week_from).map(|b| b.best).max();
            let before = level.iter().filter(|b| b.day < week_from).map(|b| b.best).max();
            let delta = match (this_week, before) {
                (Some(now), Some(was)) if now > was => format!("+{} this week", now - was),
                _ => String::new(),
            };
            let points: Vec<(f32, u32, bool)> = shown
                .iter()
                .enumerate()
                .map(|(i, b)| {
                    let x = crate::parse_date(&b.day).map_or(0.0, |d| (d - start).whole_days() as f32 / range_days as f32);
                    (x, b.best, i > 0 && !b.same_level(shown[i - 1]))
                })
                .collect();
            let level_name = workouts::difficulty_label(last.difficulty_kind, &last.difficulty);
            let changes = progression::events(&self.store, ex.id)
                .unwrap_or_default()
                .into_iter()
                .take(6)
                .map(|e| ChangeData {
                    date: short_date(&e.day).into(),
                    text: change_text(e.kind, &e.before, &e.after).into(),
                    reason: e.reason.into(),
                    status: match (e.undone_at, e.kind) {
                        (Some(_), _) => "Undone",
                        (None, EventKind::Applied) => "Applied",
                        (None, EventKind::Eased) => "Went back",
                        (None, EventKind::Held) => "Held",
                        (None, EventKind::Edited) => "Edited",
                    }
                    .into(),
                })
                .collect::<Vec<_>>();
            rows.push(ProgressRow {
                id: ex.id as i32,
                name: ex.name.as_str().into(),
                sub: if level_name.is_empty() { "best set".into() } else { format!("{level_name} · best set").into() },
                spark: spark_path(&points).into(),
                best: best as i32,
                delta: delta.into(),
                record: level.iter().any(|b| b.record && b.day >= week_from),
                changes: ModelRc::new(VecModel::from(changes)),
            });
        }
        g.set_records_week(records_week);
        g.set_progress_range(self.progress_range.get() as i32);
        g.set_progress(ModelRc::new(VecModel::from(rows)));
    }

    fn clear_undo(&self, ui: &MainWindow) {
        ui.global::<Workouts>().set_undo_text(SharedString::new());
    }

    /// Reloads the page. `select` moves the stepper to that exercise; otherwise it stays where it
    /// is unless that exercise is done, then it goes to the first one not done.
    fn refresh(&self, ui: &MainWindow, select: Option<i64>) {
        let g = ui.global::<Workouts>();
        let plan = workouts::list_exercises(&self.store).unwrap_or_default();
        let proposals = if self.viewing.get().is_none() { self.proposals(&plan) } else { Vec::new() };
        g.set_proposals(ModelRc::new(VecModel::from(proposals)));
        let (week, week_done, week_planned) = self.week(&plan);
        g.set_week(ModelRc::new(VecModel::from(week)));
        g.set_week_done(week_done);
        g.set_week_planned(week_planned);
        g.set_plan_count(plan.len() as i32);
        self.progress(ui, &plan);
        let next = self.next_session(&plan);
        g.set_next_session(match next {
            Some((ahead, _, n)) => {
                format!("Next session: {}, {n} {}.", long_date(self.today.get() + Duration::days(ahead)), exercises_word(n)).into()
            }
            None => SharedString::new(),
        });

        // Today's session also feeds the home page widget, whatever day the page shows.
        let session =
            workouts::session(&self.store, &self.today_str(), weekday(self.today.get()), self.anyway.get()).unwrap_or_default();
        let sets = workouts::sets_on(&self.store, &self.today_str()).unwrap_or_default();
        let mut rows = Vec::with_capacity(session.len());
        let mut done_count = 0;
        for ex in &session {
            let logged: Vec<i32> = sets.iter().filter(|s| s.exercise_id == ex.id).map(|s| s.reps as i32).collect();
            let last = workouts::last_time(&self.store, ex.id, &self.today_str()).unwrap_or_default();
            let mut row = self.row(ex, logged, last);
            row.next = self.suggested_reps(ex) as i32;
            done_count += row.done as i32;
            rows.push(row);
        }
        g.set_done_count(done_count);
        g.set_today(ModelRc::new(VecModel::from(rows.clone())));

        if let Some(w) = self.viewing.get() {
            let column = Week::load(&self.store).column(time::Weekday::Monday.nth_next(w));
            let date = self.week_start() + Duration::days(column as i64);
            let rows: Vec<ExerciseData> =
                plan.iter().filter(|e| on_day(e.days, w)).map(|e| self.row(e, Vec::new(), Vec::new())).collect();
            g.set_viewing(w as i32);
            g.set_heading(long_date(date).into());
            g.set_exercises(ModelRc::new(VecModel::from(rows)));
            return;
        }

        let current = select.or_else(|| {
            let id = g.get_selected() as i64;
            rows.iter().any(|r| r.id as i64 == id && !r.done).then_some(id)
        });
        let next = current.or_else(|| rows.iter().find(|r| !r.done).map(|r| r.id as i64));
        let moved = next != Some(g.get_selected() as i64);
        g.set_selected(next.unwrap_or(0) as i32);
        if let Some(ex) = next.and_then(|id| session.iter().find(|e| e.id == id)) {
            // Logging a set also moves the suggestion on to the next set.
            if moved || select.is_none() {
                g.set_pending_reps(self.suggested_reps(ex) as i32);
            }
        }
        g.set_viewing(-1);
        g.set_heading(
            if plan.is_empty() {
                "No plan yet"
            } else if rows.is_empty() {
                "Today"
            } else {
                "Today’s Session"
            }
            .into(),
        );
        g.set_exercises(ModelRc::new(VecModel::from(rows)));
    }

    fn set_form_days(&self, ui: &MainWindow, days: Days) {
        self.form_days.set(days);
        let on: Vec<bool> = (0..7).map(|w| on_day(days, w)).collect();
        ui.global::<Workouts>().set_form_days(ModelRc::new(VecModel::from(on)));
    }

    fn open_form(&self, ui: &MainWindow, ex: Option<&Exercise>) {
        let g = ui.global::<Workouts>();
        g.set_form_id(ex.map_or(0, |e| e.id as i32));
        g.set_form_name(ex.map_or("", |e| e.name.as_str()).into());
        g.set_form_sets(ex.map_or(3, |e| e.sets) as i32);
        g.set_form_rep_min(ex.map_or(6, |e| e.rep_min) as i32);
        g.set_form_rep_max(ex.map_or(10, |e| e.rep_max) as i32);
        g.set_form_tempo(ex.map_or("", |e| e.tempo.as_str()).into());
        g.set_form_kind(ex.map_or(0, |e| e.difficulty_kind.index()) as i32);
        g.set_form_value(ex.map_or("", |e| e.difficulty.as_str()).into());
        // A new exercise starts on the day on screen, so it shows up right away.
        let shown_day = self.viewing.get().unwrap_or_else(|| weekday(self.today.get()));
        self.set_form_days(ui, ex.map_or(1 << shown_day, |e| e.days));
        let rule = ex.map_or_else(Rule::default, |e| e.rule.clone());
        g.set_form_step(rule.step.index() as i32);
        g.set_form_sessions(rule.sessions as i32);
        g.set_form_levels(rule.levels.join("; ").into());
        g.set_form_weight_step(format_number(rule.weight_step).into());
        g.set_form_error(SharedString::new());
        g.set_form_confirm_remove(false);
        g.set_form_open(true);
    }

    fn save_form(&self, ui: &MainWindow) {
        let g = ui.global::<Workouts>();
        let weight_step = match g.get_form_weight_step().trim() {
            "" => 2.5,
            text => text.replace(',', ".").parse().unwrap_or(f64::NAN),
        };
        let rule = Rule {
            step: StepKind::from_index(g.get_form_step().max(0) as usize),
            sessions: g.get_form_sessions().max(1) as u32,
            // Only a weight rule uses it; a bad value elsewhere falls back to the default.
            weight_step: if weight_step.is_finite() || g.get_form_step() == 3 { weight_step } else { 2.5 },
            levels: parse_levels(&g.get_form_levels()),
        };
        let input = ExerciseInput {
            rule,
            name: g.get_form_name().into(),
            sets: g.get_form_sets().max(1) as u32,
            rep_min: g.get_form_rep_min().max(1) as u32,
            rep_max: g.get_form_rep_max().max(1) as u32,
            tempo: g.get_form_tempo().into(),
            difficulty_kind: DifficultyKind::from_index(g.get_form_kind().max(0) as usize),
            difficulty: g.get_form_value().into(),
            days: self.form_days.get(),
        };
        let input = match input.validate() {
            Ok(input) => input,
            Err(e) => {
                g.set_form_error(e.to_string().into());
                return;
            }
        };
        let id = g.get_form_id() as i64;
        let saved = if id == 0 {
            workouts::add_exercise(&self.store, &input, crate::deck_view::unix_now()).map(|e| Some(e.id))
        } else {
            let now = crate::deck_view::unix_now();
            workouts::update_exercise(&self.store, id, &input, now, &self.today_str()).map(|ok| ok.then_some(id))
        };
        match saved {
            Ok(Some(id)) => {
                g.set_form_open(false);
                self.clear_undo(ui);
                self.refresh(ui, Some(id));
            }
            Ok(None) => g.set_form_error("That exercise was removed.".into()),
            Err(_) => g.set_form_error("Couldn’t save. Try again.".into()),
        }
    }
}

pub fn install(ui: &MainWindow, store: Rc<Store>, today: &Rc<Today>) {
    let view = Rc::new(View {
        store,
        today: Cell::new(today.get()),
        next_day: Cell::new(None),
        retry: slint::Timer::default(),
        viewing: Cell::new(None),
        anyway: Cell::new(None),
        form_days: Cell::new(0),
        progress_range: Cell::new(0),
    });
    view.refresh(ui, None);
    today.on_change({
        let (view, weak) = (Rc::downgrade(&view), ui.as_weak());
        move |day| {
            let (Some(v), Some(ui)) = (view.upgrade(), weak.upgrade()) else { return };
            // The same day: a redraw (week layout changed, data deleted), not midnight.
            if day == v.today.get() {
                v.refresh(&ui, None);
            } else {
                v.next_day.set(Some(day));
                v.roll(&ui);
            }
        }
    });
    let g = ui.global::<Workouts>();

    let on = |f: fn(&View, &MainWindow, i32)| {
        let view = view.clone();
        let weak = ui.as_weak();
        move |arg: i32| {
            if let Some(ui) = weak.upgrade() {
                f(&view, &ui, arg);
            }
        }
    };
    g.on_select(on(|v, ui, id| v.refresh(ui, Some(id as i64))));
    g.on_unlog(on(|v, ui, id| {
        let id = id as i64;
        if workouts::unlog_last_set(&v.store, id, &v.today_str()).unwrap_or(false) {
            v.refresh(ui, Some(id));
            // Undoing brings the stepper back to that set's suggestion.
            if let Ok(Some(ex)) = workouts::get_exercise(&v.store, id) {
                ui.global::<Workouts>().set_pending_reps(v.suggested_reps(&ex) as i32);
            }
        }
    }));
    g.on_edit(on(|v, ui, id| {
        if let Ok(Some(ex)) = workouts::get_exercise(&v.store, id as i64) {
            v.open_form(ui, Some(&ex));
        }
    }));
    g.on_remove(on(|v, ui, id| {
        if workouts::remove_exercise(&v.store, id as i64, crate::deck_view::unix_now()).is_ok() {
            ui.global::<Workouts>().set_form_open(false);
            v.refresh(ui, None);
        }
    }));
    g.on_view_day(on(|v, ui, day| {
        v.viewing.set(u8::try_from(day).ok().filter(|d| *d < 7));
        ui.global::<Workouts>().set_form_open(false);
        v.clear_undo(ui);
        v.refresh(ui, None);
    }));
    g.on_apply(on(|v, ui, id| {
        let id = id as i64;
        let was = workouts::get_exercise(&v.store, id).ok().flatten();
        let now = crate::deck_view::unix_now();
        if let (Some(was), Ok(Some(to))) = (was, progression::apply(&v.store, id, &v.today_str(), now)) {
            let g = ui.global::<Workouts>();
            g.set_undo_id(id as i32);
            g.set_undo_text(format!("{} set to {}", was.name, to.label()).into());
            // The stepper starts over at the new target.
            g.set_selected(0);
            v.refresh(ui, None);
        }
    }));
    g.on_hold(on(|v, ui, id| {
        if progression::hold(&v.store, id as i64, &v.today_str(), crate::deck_view::unix_now()).unwrap_or(false) {
            v.clear_undo(ui);
            v.refresh(ui, None);
        }
    }));
    g.on_undo(on(|v, ui, id| {
        v.clear_undo(ui);
        if let Ok(Some(_)) = progression::undo(&v.store, id as i64, crate::deck_view::unix_now()) {
            ui.global::<Workouts>().set_selected(0);
            v.refresh(ui, None);
        }
    }));
    g.on_set_progress_range(on(|v, ui, range| {
        v.progress_range.set(if range == 1 { 1 } else { 0 });
        let plan = workouts::list_exercises(&v.store).unwrap_or_default();
        v.progress(ui, &plan);
    }));
    g.on_kind_picked(on(|_, ui, kind| {
        let g = ui.global::<Workouts>();
        // Only a new exercise follows the difficulty; an existing rule stays as the user set it.
        if g.get_form_id() == 0 {
            let step = StepKind::default_for(DifficultyKind::from_index(kind.max(0) as usize));
            g.set_form_step(step.index() as i32);
        }
    }));
    g.on_form_toggle_day(on(|v, ui, day| {
        if (0..7).contains(&day) {
            v.set_form_days(ui, v.form_days.get() ^ (1 << day));
        }
    }));
    g.on_log_set({
        let view = view.clone();
        let weak = ui.as_weak();
        move |id, reps| {
            let Some(ui) = weak.upgrade() else { return };
            let reps = reps.max(0) as u32;
            if let Ok(Some(_)) = workouts::log_set(&view.store, id as i64, &view.today_str(), reps, crate::deck_view::unix_now()) {
                // A logged set ends the chance to undo a step.
                view.clear_undo(&ui);
                view.refresh(&ui, None);
            }
        }
    });
    let on0 = |f: fn(&View, &MainWindow)| {
        let view = view.clone();
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                f(&view, &ui);
            }
        }
    };
    g.on_open_page(on0(|v, ui| {
        // The page opens on today, as the widget shows.
        v.viewing.set(None);
        v.refresh(ui, None);
        ui.set_page(3);
    }));
    g.on_new_exercise(on0(|v, ui| v.open_form(ui, None)));
    g.on_save(on0(|v, ui| v.save_form(ui)));
    g.on_cancel_form(on0(|_, ui| ui.global::<Workouts>().set_form_open(false)));
    g.on_train_anyway(on0(|v, ui| {
        let plan = workouts::list_exercises(&v.store).unwrap_or_default();
        v.anyway.set(v.next_session(&plan).map(|(_, w, _)| w));
        v.refresh(ui, None);
    }));
}

/// A small upper / lower plan, one exercise per kind of difficulty and per kind of progression step.
/// Upper body is on today's weekday and three days later, lower body the day after each. The last
/// two sessions of each are logged and today's session is partly done. Ring rows (2 sessions at the
/// top) and goblet squats (1 needed) are ready for their next step, so the proposals show.
pub fn seed_demo(store: &Store, today: Date) -> Result<(), minimal_feed_core::Error> {
    let w = weekday(today);
    let days = |a: u8, b: u8| (1 << ((w + a) % 7)) | (1 << ((w + b) % 7));
    let (upper, lower) = (days(0, 3), days(1, 4));
    let rule = |step, sessions, levels: &[&str]| Rule {
        step,
        sessions,
        weight_step: 2.5,
        levels: levels.iter().map(|l| l.to_string()).collect(),
    };
    let plan = [
        ("Pull-ups", 3, 5, 8, "3-0-1", DifficultyKind::Variation, "Negatives", upper, rule(StepKind::Level, 2, &["Band-assisted", "Full pull-ups"]), false),
        ("Push-ups", 3, 6, 10, "3-1-1", DifficultyKind::Variation, "Diamond", upper, rule(StepKind::Level, 2, &["Diamond, 3 s pause", "Archer"]), false),
        ("Ring rows", 3, 8, 12, "2-1-1", DifficultyKind::Angle, "Feet elevated", upper, rule(StepKind::Level, 2, &["Feet on rings", "One arm"]), true),
        ("Goblet squat", 3, 8, 12, "3-1-1", DifficultyKind::Weight, "10", lower, rule(StepKind::Weight, 1, &[]), true),
        ("Bulgarian split squat", 2, 8, 12, "", DifficultyKind::OneSide, "One leg", lower, rule(StepKind::Reps, 2, &[]), false),
        ("Hollow hold", 3, 20, 30, "", DifficultyKind::None, "", lower, rule(StepKind::Set, 2, &[]), false),
    ];
    let now = crate::deck_view::unix_now();
    let day = |offset: i64| (today + Duration::days(offset)).to_string();
    for (i, (name, sets, rep_min, rep_max, tempo, difficulty_kind, difficulty, days, rule, at_top)) in
        plan.into_iter().enumerate()
    {
        let input = ExerciseInput {
            name: name.into(),
            sets,
            rep_min,
            rep_max,
            tempo: tempo.into(),
            difficulty_kind,
            difficulty: difficulty.into(),
            days,
            rule,
        };
        // Push-ups start at the standard level (see below).
        let first = if i == 1 { ExerciseInput { difficulty: "Standard".into(), ..input.clone() } } else { input.clone() };
        let ex = workouts::add_exercise(store, &first, now)?;
        // Six weeks of history on the plan's weekdays (upper 7 and 4 days back, lower 6 and 3), with
        // reps climbing about one every two weeks. Push-ups were standard until three weeks ago, then
        // moved to diamond, so their sparkline breaks and starts lower.
        let at = |offset: i64| now + offset * 86_400;
        let past: [i64; 2] = if days == upper { [-7, -4] } else { [-6, -3] };
        let push_ups = i == 1;
        for weeks_ago in (0..6i64).rev() {
            let first = past[0] - 7 * weeks_ago;
            if push_ups && weeks_ago == 2 {
                workouts::update_exercise(store, ex.id, &input, at(first) - 3600, &day(first))?;
            }
            for offset in past.map(|o| o - 7 * weeks_ago) {
                for set in 0..sets {
                    let reps = match (push_ups, weeks_ago) {
                        _ if at_top && weeks_ago == 0 => rep_max,
                        (true, 3..) => rep_max,
                        (true, _) => rep_max - weeks_ago as u32 - set.min(1),
                        _ => rep_max - (weeks_ago as u32 / 2).min(rep_max - rep_min) - set.min(1),
                    };
                    workouts::log_set(store, ex.id, &day(offset), reps, at(offset))?;
                }
            }
        }
        // Today: pull-ups done, push-ups two sets in.
        let today_sets = match i { 0 => &[6, 5, 5][..], 1 => &[10, 10][..], _ => &[][..] };
        for reps in today_sets {
            workouts::log_set(store, ex.id, &day(0), *reps, now)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(s: &str) -> Date {
        crate::parse_date(s).unwrap()
    }

    #[test]
    fn streak_counts_weeks_in_a_row_and_waits_for_this_week() {
        let monday = date("2026-11-09");
        let days = |list: &[&str]| list.iter().map(|d| date(d)).collect::<Vec<_>>();
        // This week, last week, the week before; a gap before that.
        assert_eq!(streak_weeks(&days(&["2026-11-10", "2026-11-05", "2026-10-26", "2026-10-12"]), monday, Week::Western), 3);
        // Nothing yet this week: the streak runs from last week.
        assert_eq!(streak_weeks(&days(&["2026-11-08", "2026-10-28"]), monday, Week::Western), 2);
        assert_eq!(streak_weeks(&days(&["2026-11-08", "2026-11-02"]), monday, Week::Western), 1);
        // Nothing last week either: broken.
        assert_eq!(streak_weeks(&days(&["2026-10-25"]), monday, Week::Western), 0);
        assert_eq!(streak_weeks(&[], monday, Week::Western), 0);
        // Saturday-first: Sat 7 and Fri 13 Nov are one week, Fri 6 Nov the one before.
        let saturday = date("2026-11-07");
        assert_eq!(streak_weeks(&days(&["2026-11-07", "2026-11-13"]), saturday, Week::MiddleEast), 1);
        assert_eq!(streak_weeks(&days(&["2026-11-09", "2026-11-06"]), saturday, Week::MiddleEast), 2);
    }

    #[test]
    fn sparkline_scales_and_breaks_at_new_levels() {
        assert_eq!(spark_path(&[]), "");
        assert_eq!(spark_path(&[(0.0, 8, false), (1.0, 10, false)]), "M 1.0 27.0 L 99.0 3.0");
        // A new level starts a new line; a lone point gets a short dash.
        assert_eq!(
            spark_path(&[(0.0, 8, false), (0.5, 10, false), (1.0, 6, true)]),
            "M 1.0 15.0 L 50.0 3.0 M 99.0 27.0 M 98.0 27.0 L 100.0 27.0"
        );
        assert_eq!(spark_path(&[(0.5, 7, false)]), "M 50.0 15.0 M 49.0 15.0 L 51.0 15.0");
    }
}
