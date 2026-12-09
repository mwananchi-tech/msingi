//! Shared date-parsing helpers for source transcripts.
//!
//! Both the current PDF parser and the YouTube stream matcher face the
//! same problem: human-written English dates ("FEBRUARY 18, 2026",
//! "18th February 2026") whose weekday label must agree with the parsed
//! calendar date. The logic lives here so there is exactly one copy.

use chrono::{Datelike, NaiveDate};

/// Map an English month name (any case) to its number, 1–12.
pub fn month_number(name: &str) -> Option<u32> {
    let lower = name.to_ascii_lowercase();
    Some(match lower.as_str() {
        "january" => 1,
        "february" => 2,
        "march" => 3,
        "april" => 4,
        "may" => 5,
        "june" => 6,
        "july" => 7,
        "august" => 8,
        "september" => 9,
        "october" => 10,
        "november" => 11,
        "december" => 12,
        _ => return None,
    })
}

/// True when `weekday` (an English weekday name, any case) is the day of
/// the week `date` actually falls on.
pub fn weekday_matches(date: NaiveDate, weekday: &str) -> bool {
    let actual = match date.weekday() {
        chrono::Weekday::Mon => "monday",
        chrono::Weekday::Tue => "tuesday",
        chrono::Weekday::Wed => "wednesday",
        chrono::Weekday::Thu => "thursday",
        chrono::Weekday::Fri => "friday",
        chrono::Weekday::Sat => "saturday",
        chrono::Weekday::Sun => "sunday",
    };
    weekday.eq_ignore_ascii_case(actual)
}

/// Each parliament's first sitting, newest first.
const FIRST_SITTINGS: [(i32, u32, u32, &str); 6] = [
    (2022, 9, 8, "13th-parliament"),
    (2017, 8, 31, "12th-parliament"),
    (2013, 3, 28, "11th-parliament"),
    (2008, 1, 15, "10th-parliament"),
    (2003, 1, 1, "9th-parliament"),
    (1998, 1, 1, "8th-parliament"),
];

/// The first sitting of `parliament` ("13th-parliament"), if it is one we
/// know.
pub fn parliament_first_sitting(parliament: &str) -> Option<NaiveDate> {
    FIRST_SITTINGS
        .iter()
        .find(|(_, _, _, name)| *name == parliament)
        .and_then(|(y, m, d, _)| NaiveDate::from_ymd_opt(*y, *m, *d))
}

/// The parliament sitting on a date, by the first sitting of each.
pub fn parliament_for_date(date: NaiveDate) -> &'static str {
    FIRST_SITTINGS
        .iter()
        .find(|(y, m, d, _)| NaiveDate::from_ymd_opt(*y, *m, *d).is_some_and(|first| date >= first))
        .map(|(_, _, _, parliament)| *parliament)
        .unwrap_or("7th-parliament")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_parliament_starts_at_its_first_sitting() {
        assert_eq!(
            parliament_first_sitting("13th-parliament"),
            NaiveDate::from_ymd_opt(2022, 9, 8)
        );
        assert_eq!(parliament_first_sitting("test-parliament"), None);
    }
}
