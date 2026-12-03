//! "Today" for the whole app (handover 17: one midnight timer). When the date moves on, every view that
//! shows something by day is told and redraws; `redraw` does the same after Settings deletes data. `--day` shifts the date for testing; the shift is kept
//! across midnights. After the computer sleeps through midnight the timer is overdue, so it fires on the
//! first event after waking.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use time::{Date, Duration, OffsetDateTime, PrimitiveDateTime, Time};

type Listener = Box<dyn Fn(Date)>;

pub struct Today {
    date: Cell<Date>,
    /// The `--day` date minus the real one.
    shift: Duration,
    listeners: RefCell<Vec<Listener>>,
    timer: slint::Timer,
    me: Weak<Today>,
}

fn local_now() -> PrimitiveDateTime {
    let now = OffsetDateTime::now_local().unwrap_or_else(|_| OffsetDateTime::now_utc());
    PrimitiveDateTime::new(now.date(), now.time())
}

/// How long until one second past the next midnight, at least one second.
fn until_midnight(now: PrimitiveDateTime) -> std::time::Duration {
    let next = PrimitiveDateTime::new(now.date() + Duration::days(1), Time::MIDNIGHT) + Duration::seconds(1);
    std::time::Duration::from_millis((next - now).whole_milliseconds().max(1000) as u64)
}

impl Today {
    /// Starts on `date` (normally the real date) and arms the midnight timer.
    pub fn new(date: Date) -> Rc<Self> {
        let today = Rc::new_cyclic(|me| Today {
            date: Cell::new(date),
            shift: date - local_now().date(),
            listeners: RefCell::default(),
            timer: slint::Timer::default(),
            me: me.clone(),
        });
        today.arm();
        today
    }

    pub fn get(&self) -> Date {
        self.date.get()
    }

    /// Calls `f` with the new date each time the day moves on.
    pub fn on_change(&self, f: impl Fn(Date) + 'static) {
        self.listeners.borrow_mut().push(Box::new(f));
    }

    fn arm(&self) {
        let me = self.me.clone();
        self.timer.start(slint::TimerMode::SingleShot, until_midnight(local_now()), move || {
            if let Some(t) = me.upgrade() {
                t.set(local_now().date() + t.shift);
                t.arm();
            }
        });
    }

    /// Moves to `date` and tells the views, if it is a new day.
    pub fn set(&self, date: Date) {
        if date != self.date.replace(date) {
            self.tell(date);
        }
    }

    /// Tells the views again without a new day, so they reload their data (Settings, Data deleted it).
    pub fn redraw(&self) {
        self.tell(self.get());
    }

    fn tell(&self, date: Date) {
        // Taken out while they run, so a listener may add another.
        let listeners = self.listeners.take();
        for f in &listeners {
            f(date);
        }
        let mut now = self.listeners.borrow_mut();
        let added = std::mem::replace(&mut *now, listeners);
        now.extend(added);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(h: u8, m: u8) -> PrimitiveDateTime {
        let day = Date::from_calendar_date(2026, time::Month::November, 18).unwrap();
        PrimitiveDateTime::new(day, Time::from_hms(h, m, 0).unwrap())
    }

    #[test]
    fn fires_just_after_midnight() {
        assert_eq!(until_midnight(at(23, 59)).as_secs(), 61);
        assert_eq!(until_midnight(at(0, 0)).as_secs(), 86_401);
    }

    #[test]
    fn tells_listeners_once_per_new_day() {
        let day = Date::from_calendar_date(2026, time::Month::November, 18).unwrap();
        let today = Today::new(day);
        let seen = Rc::new(Cell::new(0));
        let s = seen.clone();
        today.on_change(move |_| s.set(s.get() + 1));
        today.set(day);
        assert_eq!(seen.get(), 0);
        today.set(day.next_day().unwrap());
        assert_eq!((seen.get(), today.get()), (1, day.next_day().unwrap()));
    }
}
