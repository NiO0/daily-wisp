//! The Focus Timer widget (ui/focus.slint) over the focus module.
//!
//! Cost rule (handover 15): the clock redraws once a second only while the timer runs **and** the
//! home page is on screen; otherwise no ticker exists. One single-shot timer waits for the end of
//! the running phase, so a phase still ends (and is recorded) while the page is hidden.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use minimal_feed_core::schedule::{self, Rule};
use minimal_feed_core::Store;
use minimal_feed_focus::{self as focus, Event, Phase, Timer, BREAK_CHOICES, WORK_CHOICES};
use slint::{ModelRc, VecModel};
use time::{OffsetDateTime, UtcOffset};
use slint::{ComponentHandle, TimerMode};

use crate::chime::Chime;
use crate::day::Today;
use crate::{FocusTimer, MainWindow};

struct View {
    store: Rc<Store>,
    today: Cell<time::Date>,
    timer: RefCell<Timer>,
    /// The row of the phase that has begun.
    session: Cell<Option<i64>>,
    ticker: slint::Timer,
    phase_end: slint::Timer,
    visible: Cell<bool>,
    ui: slint::Weak<MainWindow>,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Days in a row with a finished work session, counting back from today; a day still without one
/// does not break the streak until it is over (it counts from yesterday).
fn streak_days(days: &[time::Date], today: time::Date) -> i32 {
    let mut day = today;
    if !days.contains(&day) {
        day -= time::Duration::days(1);
    }
    let mut n = 0;
    while days.contains(&day) {
        n += 1;
        day -= time::Duration::days(1);
    }
    n
}

impl View {
    fn record(&self, events: Vec<Event>, now: i64) {
        let (work, brk) = focus::split(&self.store);
        for e in events {
            match e {
                Event::Started(phase) => {
                    // From full length only: a resume after a pause stays quiet.
                    crate::chime::play(if phase == Phase::Work { Chime::Focus } else { Chime::Break });
                    let planned = if phase == Phase::Work { work } else { brk };
                    let id = focus::start_session(&self.store, phase, planned, now / 1000, &self.today.get().to_string()).ok();
                    self.session.set(id);
                }
                Event::Finished(_) | Event::Abandoned(_) => {
                    if let Some(id) = self.session.take() {
                        let _ = focus::end_session(&self.store, id, matches!(e, Event::Finished(_)), now / 1000);
                    }
                }
            }
        }
    }

    fn show(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<FocusTimer>();
        let now = now_ms();
        let t = self.timer.borrow();
        g.set_mode(t.phase.label().into());
        g.set_clock(t.clock(now).into());
        g.set_left(t.left_fraction(now));
        g.set_running(t.running());
        g.set_begun(t.begun());
        g.set_phase(if t.phase == Phase::Work { 0 } else { 1 });
        g.set_ends_at(t.ends_at().map(clock_at).unwrap_or_default().into());
        let days: Vec<time::Date> =
            focus::focus_days(&self.store).unwrap_or_default().iter().filter_map(|d| crate::parse_date(d)).collect();
        g.set_streak(streak_days(&days, self.today.get()));
        let (work, brk) = focus::split(&self.store);
        g.set_work_min(work as i32);
        g.set_break_min(brk as i32);
        let presets = if t.phase == Phase::Work { &WORK_CHOICES[..] } else { &BREAK_CHOICES[..] };
        g.set_presets(ModelRc::new(VecModel::from(presets.iter().map(|m| *m as i32).collect::<Vec<_>>())));
    }
}

/// "14:35": a wall-clock time in ms, in local time.
fn clock_at(ms: i64) -> String {
    let offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
    OffsetDateTime::from_unix_timestamp(ms / 1000).map_or(String::new(), |t| {
        let t = t.to_offset(offset);
        format!("{:02}:{:02}", t.hour(), t.minute())
    })
}

/// Re-arms the phase-end timer and the ticker to match the state; call after every change.
fn schedule(view: &Rc<View>) {
    let (running, left) = {
        let t = view.timer.borrow();
        (t.running(), t.remaining_ms(now_ms()))
    };
    if !running {
        view.phase_end.stop();
        view.ticker.stop();
        view.show();
        return;
    }
    let weak = Rc::downgrade(view);
    view.phase_end.start(TimerMode::SingleShot, Duration::from_millis(left.max(0) as u64 + 5), move || {
        if let Some(v) = weak.upgrade() {
            let now = now_ms();
            let events = v.timer.borrow_mut().tick(now);
            v.record(events, now);
            schedule(&v);
        }
    });
    if view.visible.get() {
        if !view.ticker.running() {
            let weak = Rc::downgrade(view);
            view.ticker.start(TimerMode::Repeated, Duration::from_secs(1), move || {
                if let Some(v) = weak.upgrade() {
                    v.show();
                }
            });
        }
    } else {
        view.ticker.stop();
    }
    view.show();
}

pub const MODULE_ID: &str = "focus";

/// When the widget shows on Home: by default on the week's working days (Settings, Week).
pub fn rule(store: &Store) -> Rule {
    schedule::rule(store, MODULE_ID, Rule::Weekdays(minimal_feed_core::week::Week::load(store).workdays()))
}

pub fn install(ui: &MainWindow, store: Rc<Store>, today: &Rc<Today>, home_visible: bool) {
    let (work, brk) = focus::split(&store);
    let view = Rc::new(View {
        store,
        today: Cell::new(today.get()),
        timer: RefCell::new(Timer::new(work, brk)),
        session: Cell::new(None),
        ticker: slint::Timer::default(),
        phase_end: slint::Timer::default(),
        visible: Cell::new(home_visible),
        ui: ui.as_weak(),
    });
    let g = ui.global::<FocusTimer>();
    // The widget's schedule rule (Settings, Modules); weekdays unless changed.
    g.set_today(rule(&view.store).active(today.get()));
    view.show();
    today.on_change({
        let view = Rc::downgrade(&view);
        move |day| {
            let Some(v) = view.upgrade() else { return };
            v.today.set(day);
            if let Some(ui) = v.ui.upgrade() {
                // A session that has begun keeps the widget until the next day.
                let begun = v.timer.borrow().begun();
                ui.global::<FocusTimer>().set_today(begun || rule(&v.store).active(day));
            }
            v.show();
        }
    });

    let act = |f: fn(&Rc<View>)| {
        let view = view.clone();
        move || f(&view)
    };
    g.on_start_pause(act(|v| {
        let now = now_ms();
        let events = {
            let mut t = v.timer.borrow_mut();
            if t.running() {
                t.pause(now);
                Vec::new()
            } else {
                t.start(now)
            }
        };
        v.record(events, now);
        schedule(v);
    }));
    g.on_reset(act(|v| {
        let events = v.timer.borrow_mut().reset();
        v.record(events, now_ms());
        schedule(v);
    }));
    g.on_skip(act(|v| {
        let events = v.timer.borrow_mut().skip();
        v.record(events, now_ms());
        schedule(v);
    }));
    // The dial and its shortcuts set the shown phase's length, before it has begun.
    g.on_set_minutes({
        let view = view.clone();
        move |m| {
            let m = m.clamp(1, focus::DIAL_MAX as i32) as u32;
            let (work, brk) = focus::split(&view.store);
            let (work, brk) = if view.timer.borrow().phase == Phase::Work { (m, brk) } else { (work, m) };
            if view.timer.borrow().begun() || (work, brk) == focus::split(&view.store) {
                return;
            }
            if focus::set_split(&view.store, work, brk).is_ok() {
                view.timer.borrow_mut().set_split(work, brk);
                schedule(&view);
            }
        }
    });
    g.on_set_phase({
        let view = view.clone();
        move |p| {
            if view.timer.borrow_mut().set_phase(if p == 0 { Phase::Work } else { Phase::Break }) {
                schedule(&view);
            }
        }
    });
    g.on_shown({
        let view = view.clone();
        move |visible| {
            view.visible.set(visible);
            schedule(&view);
        }
    });
}

/// Three earlier days of finished sessions so the streak shows (demo).
pub fn seed_demo(store: &Store, today: time::Date) -> Result<(), minimal_feed_core::Error> {
    for ago in 1..=3 {
        let day = (today - time::Duration::days(ago)).to_string();
        let id = focus::start_session(store, Phase::Work, 30, 0, &day)?;
        focus::end_session(store, id, true, 1)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streak_waits_for_today_and_breaks_on_a_gap() {
        let d = |s: &str| crate::parse_date(s).unwrap();
        let today = d("2026-11-16");
        assert_eq!(streak_days(&[d("2026-11-16"), d("2026-11-15"), d("2026-11-13")], today), 2);
        assert_eq!(streak_days(&[d("2026-11-15"), d("2026-11-14")], today), 2);
        assert_eq!(streak_days(&[d("2026-11-14")], today), 0);
        assert_eq!(streak_days(&[], today), 0);
    }
}
