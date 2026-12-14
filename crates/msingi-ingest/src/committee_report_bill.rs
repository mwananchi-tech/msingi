//! Which bill a committee report is about.
//!
//! Parliament's committee pages list reports by title: "Report on the
//! Huduma Bill, 2021 (National Assembly Bill No. 57 of 2021)", "Report on
//! consideration of the Kenya Institute of Primate Research (NA Bill No. 52
//! of 2024)", "Addendum to the Gaming Bill 2019". A report is about the bill
//! whose name ends where the title says "Bill"; namesakes are told apart by
//! the number the title prints, then its year, then the date the report was
//! uploaded.

use std::sync::LazyLock;

use chrono::{Datelike, NaiveDate};
use regex::Regex;
use uuid::Uuid;

use crate::bill_identity::{BillKey, same_word, unqualified};
use crate::bill_name::{content_word, content_words};

/// A bill number as report titles print it, the House sometimes left out:
/// "National Assembly Bill No. 57 of 2021", "N.A. Bill No. 52 of 2017", "NA
/// Bill No. 52 of 2024", "Senate Bills No 25 of 2024", "Bill No. 34 of 2020",
/// "Bill, No.3 of 2021", "Bill no.41 of 2021", "Sen. Bill No. 1 of 2025".
static RE_REPORT_NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:\b(national\s+assembly|n\.?\s*a\.?|senate|sen\.)\s*)?\bbills?\b\s*,?\s*(?:no\.?|number)\s*(\d{1,4})\s*(?:of|/)\s*(\d{4})\b",
    )
    .expect("invalid report number regex")
});

/// A year printed after "Bill": "Bill, 2021", "Bill 2022", "Bill,2023".
static RE_REPORT_YEAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bbills?\s*,?\s*((?:19|20)\d{2})\b").expect("invalid report year regex")
});

/// A file's extension and the copy marks Parliament's uploads carry: ".pdf",
/// "(1)", "_0", "-compressed".
static RE_FILE_NOISE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(\.(pdf|zip|docx?)\b|\(\d\)|_\d\b|-compressed\b)")
        .expect("invalid file noise regex")
});

/// A committee report as stored.
#[derive(Debug, Clone)]
pub struct StoredReport {
    pub id: Uuid,
    pub title: String,
    pub file_name: Option<String>,
    pub uploaded: Option<NaiveDate>,
    pub bill_id: Option<Uuid>,
}

/// A bill a report can be about.
#[derive(Debug, Clone)]
pub struct ReportableBill {
    pub id: Uuid,
    pub name: String,
    pub key: Option<BillKey>,
    pub year: Option<i32>,
    /// The days it was debated.
    pub dates: Vec<NaiveDate>,
}

/// The number a report prints: the House when it says which.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PrintedNumber {
    senate: Option<bool>,
    number: u32,
    year: i32,
}

impl PrintedNumber {
    fn fits(&self, key: BillKey) -> bool {
        key.number == self.number
            && key.year == self.year
            && self.senate.is_none_or(|senate| senate == key.senate)
    }
}

/// One word of a title, or the place where it says "Bill".
#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Word(String),
    Bill,
}

/// What a report's title says: its words and where it says "Bill", the
/// number it prints and the year after "Bill".
#[derive(Debug, Clone)]
struct Title {
    tokens: Vec<Token>,
    number: Option<PrintedNumber>,
    year: Option<i32>,
}

fn read_title(text: &str) -> Title {
    let text = RE_FILE_NOISE.replace_all(text, " ");
    let number = RE_REPORT_NUMBER.captures(&text).and_then(|caps| {
        let senate = caps
            .get(1)
            .map(|house| house.as_str().to_lowercase().starts_with('s'));
        Some(PrintedNumber {
            senate,
            number: caps[2].parse().ok()?,
            year: caps[3].parse().ok()?,
        })
    });
    let year = RE_REPORT_YEAR
        .captures(&text)
        .and_then(|caps| caps[1].parse().ok())
        .or(number.map(|number| number.year));
    // The number's "Bill" ends a name as well: "the Kenya Institute of
    // Primate Research (NA Bill No. 52 of 2024)".
    let text = RE_REPORT_NUMBER.replace_all(&text, " bill ");
    let text = text.to_lowercase().replace('-', "");
    let tokens = text
        .split(|c: char| !c.is_alphanumeric())
        .filter_map(|word| match word {
            "bill" | "bills" => Some(Token::Bill),
            word => content_word(word).map(Token::Word),
        })
        .collect();
    Title {
        tokens,
        number,
        year,
    }
}

/// How many words of `name` end where the title says "Bill", or 0.
fn named_before_bill(title: &Title, name: &[String]) -> usize {
    if name.is_empty() {
        return 0;
    }
    let mut best = 0;
    for (at, token) in title.tokens.iter().enumerate() {
        if *token != Token::Bill || at < name.len() {
            continue;
        }
        let before = &title.tokens[at - name.len()..at];
        let matches = before.iter().zip(name).all(|(token, word)| match token {
            Token::Word(said) => same_word(said, word),
            Token::Bill => false,
        });
        if matches {
            best = best.max(name.len());
        }
    }
    best
}

/// The words a bill's name is known by in report titles.
fn bill_words(name: &str) -> Vec<String> {
    content_words(unqualified(name))
}

/// The day a bill stands for when telling namesakes apart: the day of its
/// debates nearest `near`, or the middle of its year.
fn bill_day(bill: &ReportableBill, near: NaiveDate) -> Option<NaiveDate> {
    bill.dates
        .iter()
        .copied()
        .min_by_key(|day| (*day - near).num_days().abs())
        .or_else(|| {
            bill.year
                .or(bill.key.map(|key| key.year))
                .and_then(|year| NaiveDate::from_ymd_opt(year, 7, 1))
        })
}

/// When no bill is named where the title says "Bill", the one bill that
/// carries the printed number, if at least half its name is in the title: Parliament
/// numbers its own reports correctly, but titles shorten or rename the bill
/// ("Labour Migration and Management Bill" for the "(No. 2)" one, the
/// Community Health Workers Bill now titled Community Health Promoters).
fn by_number(number: PrintedNumber, titles: &[Title], bills: &[ReportableBill]) -> Option<Uuid> {
    let numbered: Vec<&ReportableBill> = bills
        .iter()
        .filter(|bill| bill.key.is_some_and(|key| number.fits(key)))
        .collect();
    let [bill] = numbered.as_slice() else {
        return None;
    };
    let words = bill_words(&bill.name);
    let said = |word: &String| {
        titles.iter().any(|title| {
            title.tokens.iter().any(|token| match token {
                Token::Word(said) => same_word(said, word),
                Token::Bill => false,
            })
        })
    };
    let found = words.iter().filter(|word| said(word)).count();
    (!words.is_empty() && found * 2 >= words.len()).then_some(bill.id)
}

/// The bill a report is about, or `None` when no bill is named or the title
/// cannot tell namesakes apart.
pub fn bill_for_report(report: &StoredReport, bills: &[ReportableBill]) -> Option<Uuid> {
    let titles: Vec<Title> = std::iter::once(report.title.as_str())
        .chain(report.file_name.as_deref())
        .map(read_title)
        .collect();
    let number = titles.iter().find_map(|title| title.number);
    let year = titles.iter().find_map(|title| title.year);

    // The bills named where a title says "Bill", the longest name first:
    // "Supplementary Appropriation Bill" over "Appropriation Bill".
    let mut longest = 0;
    let mut named: Vec<&ReportableBill> = Vec::new();
    for bill in bills {
        let words = bill_words(&bill.name);
        let length = titles
            .iter()
            .map(|title| named_before_bill(title, &words))
            .max()
            .unwrap_or(0);
        if length == 0 || length < longest {
            continue;
        }
        if length > longest {
            longest = length;
            named.clear();
        }
        named.push(bill);
    }

    // A namesake with another number or year is another bill.
    named.retain(|bill| match (number, bill.key) {
        (Some(number), Some(key)) => number.fits(key),
        _ => true,
    });
    named.retain(
        |bill| match (year, bill.year.or(bill.key.map(|key| key.year))) {
            (Some(year), Some(own)) => year == own,
            _ => true,
        },
    );
    if let Some(number) = number
        && named
            .iter()
            .any(|bill| bill.key.is_some_and(|key| number.fits(key)))
    {
        named.retain(|bill| bill.key.is_some_and(|key| number.fits(key)));
    }

    match named.as_slice() {
        [] => number.and_then(|number| by_number(number, &titles, bills)),
        [only] => Some(only.id),
        several => {
            // The namesake nearest the report, never one first heard of
            // over a year after it was uploaded.
            let uploaded = report.uploaded?;
            let mut by_distance: Vec<(i64, Uuid)> = several
                .iter()
                .filter_map(|bill| {
                    let day = bill_day(bill, uploaded)?;
                    (day.year() <= uploaded.year() + 1)
                        .then(|| ((day - uploaded).num_days().abs(), bill.id))
                })
                .collect();
            by_distance.sort();
            match by_distance.as_slice() {
                [(first, id), (second, _), ..] if first < second => Some(*id),
                [(_, id)] => Some(*id),
                _ => None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").expect("test date")
    }

    fn bill(
        id: u128,
        name: &str,
        number: Option<&str>,
        year: Option<i32>,
        dates: &[&str],
    ) -> ReportableBill {
        ReportableBill {
            id: Uuid::from_u128(id),
            name: name.to_string(),
            key: number.and_then(BillKey::parse),
            year,
            dates: dates.iter().map(|text| day(text)).collect(),
        }
    }

    fn report(title: &str, file_name: Option<&str>, uploaded: &str) -> StoredReport {
        StoredReport {
            id: Uuid::nil(),
            title: title.to_string(),
            file_name: file_name.map(str::to_owned),
            uploaded: Some(day(uploaded)),
            bill_id: None,
        }
    }

    fn bills() -> Vec<ReportableBill> {
        vec![
            bill(
                1,
                "Huduma Bill, 2021",
                Some("National Assembly Bill No. 57 of 2021"),
                Some(2021),
                &[],
            ),
            bill(
                2,
                "Kenya Institute Of Primate Research Bill",
                Some("National Assembly Bill No. 52 of 2024"),
                Some(2024),
                &["2025-06-10"],
            ),
            bill(
                3,
                "Health (Amendment) Bill",
                Some("Senate Bill No. 12 of 2025"),
                Some(2025),
                &["2025-09-23"],
            ),
            bill(
                4,
                "Health Amendment Bill",
                Some("National Assembly Bill No. 56 of 2024"),
                Some(2024),
                &["2026-02-11"],
            ),
            bill(
                5,
                "Health Laws (Amendment) Bill",
                Some("National Assembly Bill No. 14 of 2021"),
                Some(2021),
                &[],
            ),
            bill(
                6,
                "Finance Bill, 2024",
                Some("National Assembly Bill No. 30 of 2024"),
                Some(2024),
                &["2024-06-20"],
            ),
            bill(
                7,
                "Finance Bill, 2025",
                Some("National Assembly Bill No. 19 of 2025"),
                Some(2025),
                &["2025-06-10"],
            ),
            bill(
                8,
                "Appropriation Bill, 2025",
                Some("National Assembly Bill No. 23 of 2025"),
                Some(2025),
                &[],
            ),
            bill(
                9,
                "Supplementary Appropriation Bill, 2025",
                Some("National Assembly Bill No. 2 of 2025"),
                Some(2025),
                &[],
            ),
            bill(
                10,
                "Division Of Revenue Bill, 2025",
                Some("National Assembly Bill No. 10 of 2025"),
                Some(2025),
                &[],
            ),
            bill(
                11,
                "Landlord And Tenant Bill, 2021",
                Some("National Assembly Bill No. 3 of 2021"),
                Some(2021),
                &[],
            ),
            bill(12, "Gaming Bill, 2019", None, Some(2019), &[]),
        ]
    }

    fn linked(title: &str, file_name: Option<&str>, uploaded: &str) -> Option<u128> {
        bill_for_report(&report(title, file_name, uploaded), &bills()).map(|id| id.as_u128())
    }

    #[test]
    fn a_report_is_about_the_bill_named_before_bill() {
        assert_eq!(
            linked(
                "Report on the Huduma Bill, 2021 (National Assembly Bill No. 57 of 2021)",
                None,
                "2022-04-01"
            ),
            Some(1)
        );
        // "Primates" in the title, "Primate" in the bill's name; the number
        // printed as "NA Bill".
        assert_eq!(
            linked(
                "Report on consideration of the Kenya Institute of Primate Research (NA Bill No. 52 of 2024)",
                Some(
                    "Report of the Departmental Committee on Health on its consideration of the Kenya Institute of Primates Researc"
                ),
                "2025-06-01"
            ),
            Some(2)
        );
        assert_eq!(
            linked(
                "Report on the LandLord and Tenant Bill, No.3 of 2021.pdf",
                None,
                "2021-09-01"
            ),
            Some(11)
        );
        assert_eq!(
            linked(
                "Addendum to the Gaming Bill 2019",
                Some("ADDENDUM TO THE GAMING BILL 2019-compressed"),
                "2020-10-01"
            ),
            Some(12)
        );
    }

    #[test]
    fn namesakes_are_told_apart_by_number_then_year_then_date() {
        // Two Health (Amendment) Bills: the number says which.
        assert_eq!(
            linked(
                "Report on the Health (Amendment) Bill (Senate Bills No. 12 of 2025)",
                None,
                "2025-11-01"
            ),
            Some(3)
        );
        assert_eq!(
            linked(
                "Report on the Health (Amendment) Bill (National Assembly Bill No. 56 of 2024)",
                None,
                "2025-11-01"
            ),
            Some(4)
        );
        // No number: the one nearest the upload.
        assert_eq!(
            linked("Report on the Health (Amendment) Bill", None, "2026-02-01"),
            Some(4)
        );
        // The year after "Bill".
        assert_eq!(
            linked("Report on the Finance Bill, 2024", None, "2024-06-01"),
            Some(6)
        );
        // Nothing printed: the Finance Bill of the season it was uploaded.
        assert_eq!(
            linked(
                "FINANCE BILL STAKEHOLDER SUBMISSIONS VOLUME 4.zip",
                None,
                "2025-06-01"
            ),
            Some(7)
        );
    }

    #[test]
    fn the_longest_name_wins_and_another_bill_is_never_taken() {
        assert_eq!(
            linked(
                "Report on the Supplementary Appropriation Bill, 2025",
                None,
                "2025-02-01"
            ),
            Some(9)
        );
        // "Health Laws (Amendment) Bill" is not the Health (Amendment) Bill.
        assert_eq!(
            linked(
                "Addendum to the report tabled on consideration of the Health Laws (Amendment) Bill (National Assembly Bill No. 14 of 2021)",
                None,
                "2022-02-01"
            ),
            Some(5)
        );
        // A Senate committee's report on a National Assembly bill.
        assert_eq!(
            linked(
                "Report on the Division of Revenue Bill, 2025 (National Assembly Bills No.10 of 2025)",
                None,
                "2025-07-01"
            ),
            Some(10)
        );
        // A bill we do not hold, and a report that names none.
        assert_eq!(
            linked(
                "Report on the Kenya Roads Board (Amendment) Bill 2022",
                None,
                "2022-06-01"
            ),
            None
        );
        assert_eq!(
            linked(
                "Report on the Inquiry into the Collapse of Solai Dam",
                None,
                "2019-06-01"
            ),
            None
        );
        // The printed number decides when the title shortens or renames
        // the bill, if most of its name is there.
        let renamed = vec![
            bill(
                20,
                "Labour Migration And Management (No. 2) Bill",
                Some("Senate Bill No. 42 of 2024"),
                Some(2024),
                &[],
            ),
            bill(
                21,
                "Community Health Promoters Bill",
                Some("National Assembly Bill No. 53 of 2022"),
                Some(2022),
                &[],
            ),
            bill(
                22,
                "County Governments Additional Allocations Bill, 2025",
                Some("Senate Bill No. 1 of 2025"),
                Some(2025),
                &[],
            ),
        ];
        let by = |title: &str| {
            bill_for_report(&report(title, None, "2025-01-01"), &renamed).map(|id| id.as_u128())
        };
        assert_eq!(
            by("Report on the Labour Migration and Management Bill (Senate Bills No. 42 of 2024)"),
            Some(20)
        );
        assert_eq!(
            by(
                "Report on Community Health Workers Bill (NA Bill No.53 of 2022) by Health Committee."
            ),
            Some(21)
        );
        assert_eq!(
            by("Report of BAC on Cty Govts Additional Allocations Sen. Bill No. 1 of 2025"),
            Some(22)
        );
        // The number alone is not enough.
        assert_eq!(
            by("Report on the Prompt Payment Bill (Senate Bills No. 42 of 2024)"),
            None
        );
        // A number another bill of that name carries is that other bill's.
        assert_eq!(
            linked(
                "Report on the Finance Bill (National Assembly Bill No. 99 of 2025)",
                None,
                "2025-06-01"
            ),
            None
        );
    }
}
