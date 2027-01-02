//! How long ago something was, in the steps the Windows Explorer has for it.

use crate::{
    loc::Key,
    query::{DAY, everywhere, midnight},
};
use windows::{
    Win32::{Foundation::SYSTEMTIME, Globalization::*, System::SystemInformation::GetLocalTime},
    core::PCWSTR,
};

/// When each step begins, from today on back.
pub struct Steps([(i64, Key); 8]);

impl Steps {
    pub fn now() -> Self {
        Self::on(unsafe { GetLocalTime() }, first_day())
    }

    /// `first` is the day a week begins with. Monday is 0.
    fn on(today: SYSTEMTIME, first: i64) -> Self {
        let (year, month) = (today.wYear, today.wMonth);
        let begin = |year, month, day| midnight(year, month, day).unwrap_or(0);
        let today = begin(year, month, today.wDay);
        // Windows counts from a Monday.
        let week = today - (today / DAY - first).rem_euclid(7) * DAY;
        let last_month = match month {
            1 => begin(year - 1, 12, 1),
            _ => begin(year, month - 1, 1),
        };
        let steps = [
            (today, Key::Today),
            (today - DAY, Key::Yesterday),
            (week, Key::ThisWeek),
            (week - 7 * DAY, Key::LastWeek),
            (begin(year, month, 1), Key::ThisMonth),
            (last_month, Key::LastMonth),
            (begin(year, 1, 1), Key::ThisYear),
            (0, Key::LongAgo),
        ];
        Self(steps.map(|(start, name)| (everywhere(start), name)))
    }

    /// The first step that has begun by then. Some may be over before they begin: on a Tuesday,
    /// nothing was earlier this week but not yesterday.
    fn of(&self, time: i64) -> Key {
        let step = self.0.iter().find(|(start, _)| time >= *start);
        step.map_or(Key::LongAgo, |(_, name)| *name)
    }

    /// Where in a list each step begins. The list is in the order of time, forwards or backwards.
    pub fn divide<T>(&self, list: &[T], time: impl Fn(&T) -> i64) -> Vec<(usize, Key)> {
        let mut steps = Vec::new();
        let mut at = 0;
        while at < list.len() {
            let step = self.of(time(&list[at]));
            steps.push((at, step));
            at += list[at..].partition_point(|one| self.of(time(one)) == step);
        }
        steps
    }
}

/// The day a week begins with in the user's region.
fn first_day() -> i64 {
    let mut day = [0u16; 2];
    let what = LOCALE_IFIRSTDAYOFWEEK | LOCALE_RETURN_NUMBER;
    unsafe { GetLocaleInfoEx(PCWSTR::null(), what, Some(&mut day)) };
    day[0] as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    const MONDAY: i64 = 0;
    const SUNDAY: i64 = 6;

    fn on(year: u16, month: u16, day: u16, first: i64) -> Steps {
        let today = SYSTEMTIME {
            wYear: year,
            wMonth: month,
            wDay: day,
            ..Default::default()
        };
        Steps::on(today, first)
    }

    fn start(year: u16, month: u16, day: u16) -> i64 {
        everywhere(midnight(year, month, day).unwrap())
    }

    #[test]
    fn every_step_begins_at_midnight() {
        // A Wednesday.
        let steps = on(2026, 12, 16, MONDAY);
        let begins = [
            (start(2026, 12, 16), Key::Today, Key::Yesterday),
            (start(2026, 12, 15), Key::Yesterday, Key::ThisWeek),
            (start(2026, 12, 14), Key::ThisWeek, Key::LastWeek),
            (start(2026, 12, 7), Key::LastWeek, Key::ThisMonth),
            (start(2026, 12, 1), Key::ThisMonth, Key::LastMonth),
            (start(2026, 11, 1), Key::LastMonth, Key::ThisYear),
            (start(2026, 1, 1), Key::ThisYear, Key::LongAgo),
        ];
        for (start, step, before) in begins {
            assert_eq!((steps.of(start), steps.of(start - 1)), (step, before));
        }
        // A clock that was wrong, and a date that was never set.
        assert_eq!(steps.of(start(2030, 1, 1)), Key::Today);
        assert_eq!(steps.of(0), Key::LongAgo);
    }

    #[test]
    fn a_week_begins_with_another_day_elsewhere() {
        // Sunday the 13th.
        let sunday = start(2026, 12, 13);
        assert_eq!(on(2026, 12, 16, MONDAY).of(sunday), Key::LastWeek);
        assert_eq!(on(2026, 12, 16, SUNDAY).of(sunday), Key::ThisWeek);
        let region = first_day();
        assert!((0..7).contains(&region), "{region}");
    }

    #[test]
    fn steps_that_are_over_are_left_out() {
        // The second day of the year, a Saturday.
        let steps = on(2027, 1, 2, MONDAY);
        assert_eq!(steps.of(start(2027, 1, 1)), Key::Yesterday);
        assert_eq!(steps.of(start(2026, 12, 28)), Key::ThisWeek);
        assert_eq!(steps.of(start(2026, 12, 21)), Key::LastWeek);
        assert_eq!(steps.of(start(2026, 12, 20)), Key::LastMonth);
        assert_eq!(steps.of(start(2026, 11, 30)), Key::LongAgo);
    }

    #[test]
    fn a_list_is_divided_forwards_and_backwards() {
        let steps = on(2026, 12, 16, MONDAY);
        let mut times = vec![
            start(2026, 12, 16) + 5,
            start(2026, 12, 16),
            start(2026, 12, 8),
            start(2025, 3, 1),
            0,
        ];
        let divide = |times: &[i64]| steps.divide(times, |time| *time);
        let down = [(0, Key::Today), (2, Key::LastWeek), (3, Key::LongAgo)];
        assert_eq!(divide(&times), down);
        times.reverse();
        let up = [(0, Key::LongAgo), (2, Key::LastWeek), (3, Key::Today)];
        assert_eq!(divide(&times), up);
        assert_eq!(divide(&[]), []);
    }
}
