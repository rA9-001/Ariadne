//! Sizes, numbers and dates, the way the user's region writes them.

use crate::loc::{Language, language};
use windows::{
    Win32::{Foundation::FILETIME, Foundation::SYSTEMTIME, Globalization::*, System::Time::*},
    core::PCWSTR,
};

/// "1.4 GB": three digits are enough to compare by eye.
pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["KB", "MB", "GB", "TB", "PB", "EB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    // 1023.95 would be written as 1024.
    while value >= 999.5 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    let text = if value < 9.95 {
        format!("{value:.1}")
    } else {
        format!("{value:.0}")
    };
    let text = if language() == Language::German {
        text.replace('.', ",")
    } else {
        text
    };
    format!("{text} {}", UNITS[unit])
}

/// "12 345", with a narrow space that is right in both languages.
pub fn count(number: usize) -> String {
    let digits = number.to_string();
    let mut out = String::with_capacity(digits.len() + 6);
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push('\u{202F}');
        }
        out.push(digit);
    }
    out
}

/// Day and time of a `FILETIME`, in the short form set in Windows.
pub fn date(time: i64, out: &mut Vec<u16>) {
    out.clear();
    if time <= 0 {
        return;
    }
    let time = FILETIME {
        dwLowDateTime: time as u32,
        dwHighDateTime: (time >> 32) as u32,
    };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    let mut text = [0u16; 64];
    unsafe {
        if FileTimeToSystemTime(&time, &mut utc).is_err()
            || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err()
        {
            return;
        }
        let here = PCWSTR::null();
        let day = GetDateFormatEx(
            here,
            DATE_SHORTDATE,
            Some(&local),
            here,
            Some(&mut text),
            here,
        );
        out.extend(&text[..(day - 1).max(0) as usize]);
        out.extend([32, 32]);
        let short = TIME_NOSECONDS;
        let clock = GetTimeFormatEx(here, short, Some(&local), here, Some(&mut text));
        out.extend(&text[..(clock - 1).max(0) as usize]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_have_at_most_three_digits() {
        let text = |bytes| size(bytes).replace(',', ".");
        assert_eq!(text(0), "0 B");
        assert_eq!(text(1023), "1023 B");
        assert_eq!(text(1024), "1.0 KB");
        assert_eq!(text(10_189), "10 KB");
        assert_eq!(text(1024 * 1024 - 1), "1.0 MB");
        assert_eq!(text(1_500_000_000), "1.4 GB");
        assert_eq!(text(u64::MAX), "16 EB");
    }

    #[test]
    fn long_numbers_are_grouped() {
        assert_eq!(count(7), "7");
        assert_eq!(count(1234), "1\u{202F}234");
        assert_eq!(count(1_234_567), "1\u{202F}234\u{202F}567");
    }

    #[test]
    fn a_time_that_was_never_set_stays_empty() {
        let mut out = vec![1];
        date(0, &mut out);
        assert!(out.is_empty());
        date(133_800_000_000_000_000, &mut out);
        assert!(String::from_utf16_lossy(&out).contains("24") || out.len() > 8);
    }
}
