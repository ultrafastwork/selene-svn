//! Subversion's dates in the time zone and the format of Windows.

use std::time::{SystemTime, UNIX_EPOCH};

/// A moment, in seconds since 1970.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Moment(i64);

const DAY: i64 = 24 * 60 * 60;

impl Moment {
    pub fn now() -> Moment {
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        Moment(since.map_or(0, |s| s.as_secs() as i64))
    }

    /// Reads a date such as `2026-12-24T23:32:25.798540Z`.
    pub fn parse(date: &str) -> Option<Moment> {
        let number = |from: usize, to: usize| date.get(from..to)?.parse::<i64>().ok();
        let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
        let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
        if !(1..=12).contains(&month) {
            return None;
        }
        // The days since 1970, with years that begin in March.
        let year = if month <= 2 { year - 1 } else { year };
        let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
        let days =
            year * 365 + year.div_euclid(4) - year.div_euclid(100) + year.div_euclid(400) + of_year
                - 719_468;
        Some(Moment(days * DAY + hour * 3600 + minute * 60 + second))
    }

    /// In a few words for a list: `today 09:14`, or only the day.
    pub fn short(self, now: Moment) -> String {
        let day = system::day(self);
        if day == system::day(now) {
            format!("today {}", system::time(self))
        } else if day == system::day(Moment(now.0 - DAY)) {
            format!("yesterday {}", system::time(self))
        } else {
            day
        }
    }

    /// The whole date and the time.
    pub fn long(self) -> String {
        format!("{}, {}", system::long_day(self), system::time(self))
    }
}

#[cfg(windows)]
mod system {
    use std::ptr::null;

    use windows_sys::Win32::{
        Foundation::{FILETIME, SYSTEMTIME},
        Globalization::{
            DATE_LONGDATE, DATE_SHORTDATE, GetDateFormatEx, GetTimeFormatEx, TIME_NOSECONDS,
        },
        System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime},
    };

    use super::Moment;

    /// `moment` on the clock of this computer, with the rules of that day.
    fn local(moment: Moment) -> Option<SYSTEMTIME> {
        // Windows counts tenths of a microsecond since 1601.
        let ticks = u64::try_from(moment.0 + 11_644_473_600).ok()? * 10_000_000;
        let file = FILETIME {
            dwLowDateTime: ticks as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        };
        // SAFETY: a `SYSTEMTIME` is only numbers, for which zero is a value.
        let (mut utc, mut local): (SYSTEMTIME, SYSTEMTIME) = unsafe { std::mem::zeroed() };
        // SAFETY: the pointers are to values that live through the calls. A null time zone
        // is the one of the computer.
        let done = unsafe {
            FileTimeToSystemTime(&file, &mut utc) != 0
                && SystemTimeToTzSpecificLocalTime(null(), &utc, &mut local) != 0
        };
        done.then_some(local)
    }

    fn text(moment: Moment, write: impl Fn(&SYSTEMTIME, &mut [u16]) -> i32) -> String {
        let mut buffer = [0; 128];
        let length = local(moment).map_or(0, |time| write(&time, &mut buffer));
        // The length counts the NUL at the end.
        let length = usize::try_from(length - 1).unwrap_or(0);
        String::from_utf16_lossy(&buffer[..length])
    }

    fn date(moment: Moment, flags: u32) -> String {
        text(moment, |time, out| {
            let (at, size) = (out.as_mut_ptr(), out.len() as i32);
            // SAFETY: `out` has `size` units. A null locale and format are the user's.
            unsafe { GetDateFormatEx(null(), flags, time, null(), at, size, null()) }
        })
    }

    pub fn day(moment: Moment) -> String {
        date(moment, DATE_SHORTDATE)
    }

    pub fn long_day(moment: Moment) -> String {
        date(moment, DATE_LONGDATE)
    }

    pub fn time(moment: Moment) -> String {
        text(moment, |time, out| {
            let (at, size) = (out.as_mut_ptr(), out.len() as i32);
            // SAFETY: as in `date`.
            unsafe { GetTimeFormatEx(null(), TIME_NOSECONDS, time, null(), at, size) }
        })
    }
}

#[cfg(not(windows))]
mod system {
    use super::{DAY, Moment};

    pub fn day(moment: Moment) -> String {
        format!("day {}", moment.0.div_euclid(DAY))
    }

    pub fn long_day(moment: Moment) -> String {
        day(moment)
    }

    pub fn time(moment: Moment) -> String {
        let minutes = moment.0.rem_euclid(DAY) / 60;
        format!("{:02}:{:02}", minutes / 60, minutes % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_read() {
        let at = |date: &str| Moment::parse(date).map(|m| m.0);
        assert_eq!(at("1970-01-01T00:00:00.000000Z"), Some(0));
        assert_eq!(at("2000-02-29T00:00:01.5Z"), Some(951_782_401));
        assert_eq!(at("2026-12-24T23:32:25.798540Z"), Some(1_798_155_145));
        assert_eq!(at(""), None);
        assert_eq!(at("2026-13-24T23:32:25Z"), None);
        assert_eq!(at("not a date at all, no"), None);
    }

    #[test]
    fn near_days_have_a_name() {
        let now = Moment::parse("2026-07-15T12:00:00Z").unwrap();
        assert!(now.short(now).starts_with("today "));
        assert!(Moment(now.0 - DAY).short(now).starts_with("yesterday "));
        let before = Moment(now.0 - 9 * DAY).short(now);
        assert!(!before.is_empty() && !before.contains("day "));
        assert!(now.long().contains(", "));
    }
}
