//! How the week is laid out (Settings, Week): the day it starts on and its days off. Every week view
//! follows it: the month grids, the Workouts week, the day chips in editors, and the "Weekdays"
//! schedule (the working days). Weekday bit masks stay Monday-based (bit 0 Monday); only the order
//! they are shown in changes.

use time::Weekday;

use crate::{Result, Store};

/// Kept under its first name (it started as a calendar setting).
const KEY: &str = "calendar.week";

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Week {
    /// Monday to Sunday, Saturday and Sunday off.
    #[default]
    Western,
    /// Saturday to Friday, Friday off.
    MiddleEast,
}

impl Week {
    pub const ALL: [Week; 2] = [Week::Western, Week::MiddleEast];

    pub fn load(store: &Store) -> Self {
        match store.setting(KEY).ok().flatten().as_deref() {
            Some("middle-east") => Week::MiddleEast,
            _ => Week::Western,
        }
    }

    pub fn save(self, store: &Store) -> Result<()> {
        store.set_setting(KEY, self.id())
    }

    pub fn id(self) -> &'static str {
        match self {
            Week::Western => "western",
            Week::MiddleEast => "middle-east",
        }
    }

    pub fn first(self) -> Weekday {
        match self {
            Week::Western => Weekday::Monday,
            Week::MiddleEast => Weekday::Saturday,
        }
    }

    /// Columns from the week's first day to `day`.
    pub fn column(self, day: Weekday) -> u8 {
        (day.number_days_from_monday() + 7 - self.first().number_days_from_monday()) % 7
    }

    pub fn off(self, day: Weekday) -> bool {
        match self {
            Week::Western => matches!(day, Weekday::Saturday | Weekday::Sunday),
            Week::MiddleEast => day == Weekday::Friday,
        }
    }

    /// The seven days in column order.
    pub fn days(self) -> impl Iterator<Item = Weekday> {
        (0..7).scan(self.first(), |d, _| {
            let day = *d;
            *d = d.next();
            Some(day)
        })
    }

    /// Days off as a Monday-based bit mask.
    pub fn off_mask(self) -> u8 {
        self.days().filter(|d| self.off(*d)).fold(0, |m, d| m | 1 << d.number_days_from_monday())
    }

    /// The working days ("Weekdays") as a Monday-based bit mask.
    pub fn workdays(self) -> u8 {
        0b111_1111 & !self.off_mask()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts() {
        let names = |w: Week| w.days().map(|d| d.to_string()[..3].to_string()).collect::<Vec<_>>().join(" ");
        assert_eq!(names(Week::Western), "Mon Tue Wed Thu Fri Sat Sun");
        assert_eq!(names(Week::MiddleEast), "Sat Sun Mon Tue Wed Thu Fri");
        assert_eq!(Week::Western.workdays(), 0b001_1111);
        assert_eq!(Week::MiddleEast.off_mask(), 0b001_0000);
        assert_eq!(Week::MiddleEast.workdays(), 0b110_1111);
        assert_eq!(Week::MiddleEast.column(Weekday::Sunday), 1);
    }

    #[test]
    fn saved_choice_comes_back() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(Week::load(&store), Week::Western);
        Week::MiddleEast.save(&store).unwrap();
        assert_eq!(Week::load(&store), Week::MiddleEast);
    }
}
