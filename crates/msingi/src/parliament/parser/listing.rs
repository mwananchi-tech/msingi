//! Parsing for parliament.go.ke's Hansard listings and the file names on them.

use std::sync::LazyLock;

use chrono::{Datelike, NaiveDate};
use regex::Regex;
use scraper::{ElementRef, Html, Selector};

use crate::dates::{month_number, weekday_matches};

static PDF_CELL: LazyLock<Selector> = LazyLock::new(|| {
    Selector::parse("td.views-field-field-pdf a[href]").expect("invalid pdf cell selector")
});
static VIDEO_CELL: LazyLock<Selector> = LazyLock::new(|| {
    Selector::parse("td.views-field-field-video-in-youtube a[href]")
        .expect("invalid video cell selector")
});
static NEXT_PAGE: LazyLock<Selector> = LazyLock::new(|| {
    Selector::parse("li.pager__item--next a[href]").expect("invalid next page selector")
});

static DAY_MONTH_YEAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:(monday|tuesday|wednesday|thursday|friday|saturday|sunday)\W*)?(\d{1,2})(?:st|nd|rd|th)?\W+([a-z]+)\W*(\d{4})(?:[^0-9]|$)",
    )
    .expect("invalid day-month-year regex")
});
static MONTH_DAY_YEAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:(monday|tuesday|wednesday|thursday|friday|saturday|sunday)\W*)?([a-z]+)\W+(\d{1,2})(?:st|nd|rd|th)?\W+(\d{4})(?:[^0-9]|$)",
    )
    .expect("invalid month-day-year regex")
});
static NUMERIC_DATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(\d{1,2})\.(\d{1,2})[. ](\d{4})(?:[^0-9]|$)")
        .expect("invalid numeric date regex")
});
static UPLOAD_FOLDER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/files/(\d{4})-\d{2}/").expect("invalid upload folder regex"));
static SESSION_LETTER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[\s\-,.]*\(?\s*([APEape])\s*\)?(?:[^A-Za-z]|$)")
        .expect("invalid session letter regex")
});
static SESSION_WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(morning|afternoon|evening)\b").expect("invalid session word regex")
});
static CLOCK_HALF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b([ap])\.?\s*m\b").expect("invalid clock regex"));
static NOT_HANSARD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)order paper|votes (?:and|&) proceedings").expect("invalid not-hansard regex")
});
static REUPLOAD_SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:\s+\(?\d\)?)+$").expect("invalid re-upload suffix regex"));

/// A row of the main listing table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::parliament) struct ListingRow {
    pub pdf_url: String,
    pub youtube_url: Option<String>,
}

/// The rows of a listing page's main table, in page order.
///
/// Every page also carries a sidebar of the latest order papers and
/// Hansards (the Senate's shows the National Assembly's). Those sit inside
/// a quicktabs block and are left out.
pub(in crate::parliament) fn parse_listing_rows(html: &str) -> Vec<ListingRow> {
    let document = Html::parse_document(html);
    document
        .select(&PDF_CELL)
        .filter(|link| !in_sidebar(*link))
        .filter_map(|link| {
            let pdf_url = link.value().attr("href")?.trim().to_string();
            let row = link
                .ancestors()
                .filter_map(ElementRef::wrap)
                .find(|el| el.value().name() == "tr")?;
            let youtube_url = row
                .select(&VIDEO_CELL)
                .next()
                .and_then(|a| a.value().attr("href"))
                .map(|href| href.trim().to_string())
                .filter(|href| href.starts_with("http"));
            Some(ListingRow {
                pdf_url,
                youtube_url,
            })
        })
        .collect()
}

fn in_sidebar(link: ElementRef) -> bool {
    link.ancestors()
        .filter_map(ElementRef::wrap)
        .any(|el| el.value().classes().any(|c| c == "block-quicktabs"))
}

/// Whether the pager links a next page.
pub(in crate::parliament) fn has_next_page(html: &str) -> bool {
    Html::parse_document(html)
        .select(&NEXT_PAGE)
        .next()
        .is_some()
}

/// What a Hansard PDF's file name says about its sitting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::parliament) enum FileName {
    Hansard {
        /// The decoded file name without `.pdf`.
        name: String,
        date: NaiveDate,
        session_type: Option<&'static str>,
        /// The name without a trailing re-upload counter, as lowercase
        /// letters and digits, so "Tuesday 14th May 2024 (P)_1" and
        /// "... (P)" compare equal, as do "at 2.30 p.m_0" and "at 2.30 p.m.".
        dedupe_key: String,
    },
    NotHansard {
        name: String,
    },
    Undated {
        name: String,
    },
}

/// Read the sitting a Hansard PDF records from its URL's file name.
///
/// Parliament's staff name files by hand, so this accepts the formats seen
/// on the listings since 2013:
///
/// - `The Hansard - Wednesday, 25 November 2026 (A).pdf`
/// - `Hansard Report - Thursday, 14th November 2024 (P).pdf`
/// - `Tuesday, 10th February, 2026 at 2.30 p.m..pdf`
/// - `Hansard_Report_-_Wednesday__7th_October_2015A.pdf`
/// - `Wednesday April 24 2013 PM.pdf`
/// - `Hansard National Assembly 28.03.2013A.pdf`
pub(in crate::parliament) fn parse_file_name(pdf_url: &str) -> FileName {
    let raw = pdf_url
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .rsplit('/')
        .next()
        .unwrap_or_default();
    let decoded = percent_decode(raw);
    let stem = strip_pdf_extension(&decoded);
    let is_pdf = stem.len() < decoded.len();
    let name = stem.trim().to_string();
    let normalized = name.replace('_', " ");
    let normalized = normalized.split_whitespace().collect::<Vec<_>>().join(" ");

    if !is_pdf || NOT_HANSARD.is_match(&normalized) {
        return FileName::NotHansard { name };
    }
    let upload_year = UPLOAD_FOLDER
        .captures(pdf_url)
        .and_then(|c| c[1].parse::<i32>().ok());
    let Some((date, rest)) = sitting_date(&normalized, upload_year) else {
        return FileName::Undated { name };
    };
    let session_type = session_type(rest);
    let dedupe_key = REUPLOAD_SUFFIX
        .replace(&normalized, "")
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    FileName::Hansard {
        name,
        date,
        session_type,
        dedupe_key,
    }
}

/// The first date in `name`, with the text that follows it.
pub(in crate::parliament) fn sitting_date(
    name: &str,
    upload_year: Option<i32>,
) -> Option<(NaiveDate, &str)> {
    for caps in DAY_MONTH_YEAR.captures_iter(name) {
        let (Some(month), Ok(day), Ok(year)) = (
            month_number(&caps[3]),
            caps[2].parse::<u32>(),
            caps[4].parse::<i32>(),
        ) else {
            continue;
        };
        let weekday = caps.get(1).map(|m| m.as_str());
        if let Some(date) = checked_date(year, month, day, weekday, upload_year) {
            return Some((date, &name[caps.get(4)?.end()..]));
        }
    }
    for caps in MONTH_DAY_YEAR.captures_iter(name) {
        let (Some(month), Ok(day), Ok(year)) = (
            month_number(&caps[2]),
            caps[3].parse::<u32>(),
            caps[4].parse::<i32>(),
        ) else {
            continue;
        };
        let weekday = caps.get(1).map(|m| m.as_str());
        if let Some(date) = checked_date(year, month, day, weekday, upload_year) {
            return Some((date, &name[caps.get(4)?.end()..]));
        }
    }
    for caps in NUMERIC_DATE.captures_iter(name) {
        let (Ok(day), Ok(month), Ok(year)) = (
            caps[1].parse::<u32>(),
            caps[2].parse::<u32>(),
            caps[3].parse::<i32>(),
        ) else {
            continue;
        };
        if let Some(date) = checked_date(year, month, day, None, upload_year) {
            return Some((date, &name[caps.get(3)?.end()..]));
        }
    }
    None
}

/// The date as printed, unless its weekday disagrees and the year of the
/// upload folder (or the year either side) makes it agree. File names get
/// the year wrong more often than the day: "Wednesday, 24 June 2024" was
/// uploaded in 2026, when 24 June fell on a Wednesday.
fn checked_date(
    year: i32,
    month: u32,
    day: u32,
    weekday: Option<&str>,
    upload_year: Option<i32>,
) -> Option<NaiveDate> {
    if !(1990..=2100).contains(&year) {
        return None;
    }
    let printed = NaiveDate::from_ymd_opt(year, month, day);
    let Some(weekday) = weekday else {
        return printed;
    };
    if printed.is_some_and(|d| weekday_matches(d, weekday)) {
        return printed;
    }
    let candidates = upload_year
        .into_iter()
        .chain([year + 1, year - 1])
        .filter(|y| *y != year);
    candidates
        .filter_map(|y| NaiveDate::from_ymd_opt(y, month, day))
        .find(|d| weekday_matches(*d, weekday) && upload_year.is_none_or(|u| d.year() <= u))
        .or(printed)
}

/// The session named after the date: a letter ("(A)", "2015P"), a word
/// ("Morning Sitting") or a clock time ("at 2.30 p.m.").
pub(in crate::parliament) fn session_type(rest: &str) -> Option<&'static str> {
    let from_letter = SESSION_LETTER
        .captures(rest)
        .map(|c| c[1].to_ascii_lowercase());
    let from_word = || {
        SESSION_WORD
            .captures(rest)
            .map(|c| match c[1].to_ascii_lowercase().as_str() {
                "morning" => "a",
                "afternoon" => "p",
                _ => "e",
            })
            .map(str::to_string)
    };
    let from_clock = || CLOCK_HALF.captures(rest).map(|c| c[1].to_ascii_lowercase());
    match from_letter.or_else(from_word).or_else(from_clock)?.as_str() {
        "a" => Some("Morning Sitting"),
        "p" => Some("Afternoon Sitting"),
        "e" => Some("Evening Sitting"),
        _ => None,
    }
}

fn strip_pdf_extension(name: &str) -> &str {
    let len = name.len();
    if len >= 4 && name.is_char_boundary(len - 4) && name[len - 4..].eq_ignore_ascii_case(".pdf") {
        &name[..len - 4]
    } else {
        name
    }
}

/// Decode `%XX` escapes. Invalid escapes are kept as written.
pub(in crate::parliament) fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Some(byte) = std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn fixture(name: &str) -> String {
        fs::read_to_string(format!("fixtures/parliament/{name}")).expect("missing fixture")
    }

    fn hansard(url: &str) -> (NaiveDate, Option<&'static str>) {
        match parse_file_name(url) {
            FileName::Hansard {
                date, session_type, ..
            } => (date, session_type),
            other => panic!("{url} parsed as {other:?}"),
        }
    }

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    const FILES: &str = "https://www.parliament.go.ke/sites/default/files";

    #[test]
    fn national_assembly_listing_reads_only_the_main_table() {
        let rows = parse_listing_rows(&fixture("national_assembly_hansard_listing"));
        assert_eq!(rows.len(), 25);
        assert_eq!(
            rows[0],
            ListingRow {
                pdf_url: format!(
                    "{FILES}/2026-11/The%20Hansard%20-%20Thursday%2C%2026%20November%202026.pdf"
                ),
                youtube_url: Some("https://youtu.be/SsFSBx8Duu0".to_string()),
            }
        );
        assert!(rows.iter().all(|r| !r.pdf_url.contains("ORDER%20PAPER")));
        assert!(has_next_page(&fixture("national_assembly_hansard_listing")));
    }

    #[test]
    fn senate_listing_leaves_out_the_national_assembly_sidebar() {
        let html = fixture("senate_hansard_listing");
        let rows = parse_listing_rows(&html);
        // One row lists the file twice, as "p.m..pdf" and a "p.m_0.pdf" re-upload.
        assert_eq!(rows.len(), 26);
        assert!(rows.iter().all(|r| !r.pdf_url.contains("The%20Hansard")));
        assert_eq!(
            rows[3].youtube_url.as_deref(),
            Some("https://www.youtube.com/watch?reload=9&v=pTSApSo2pbI")
        );
        assert_eq!(
            hansard(&rows[0].pdf_url),
            (date(2026, 12, 2), Some("Afternoon Sitting"))
        );
        assert_eq!(
            hansard(&rows[1].pdf_url),
            (date(2026, 12, 2), Some("Morning Sitting"))
        );
    }

    #[test]
    fn older_listing_pages_parse_without_videos() {
        let rows = parse_listing_rows(&fixture(
            "national_assembly_hansard_listing_11th_parliament_page_3",
        ));
        assert_eq!(rows.len(), 25);
        assert!(rows.iter().all(|r| r.youtube_url.is_none()));
        assert_eq!(
            hansard(&rows[0].pdf_url),
            (date(2017, 3, 21), Some("Afternoon Sitting"))
        );
        // "14.03.2017_HR.pdf"
        assert_eq!(hansard(&rows[1].pdf_url), (date(2017, 3, 14), None));
    }

    #[test]
    fn a_page_past_the_end_has_no_rows_and_no_next_page() {
        let html = fixture("national_assembly_hansard_listing_past_last_page");
        assert!(parse_listing_rows(&html).is_empty());
        assert!(!has_next_page(&html));
    }

    #[test]
    fn file_names_in_every_format_give_date_and_session() {
        let cases = [
            (
                "2026-11/The%20Hansard%20-%20Wednesday%2C%2025%20November%202026%20%28A%29.pdf",
                date(2026, 11, 25),
                Some("Morning Sitting"),
            ),
            (
                "2026-11/The%20Hansard%20-%20Tuesday%2C%2024%20November%202026%20%28E%29.pdf",
                date(2026, 11, 24),
                Some("Evening Sitting"),
            ),
            (
                "2024-11/Hansard%20Report%20-%20Thursday%2C%2014th%20November%202024%20%28P%29.pdf",
                date(2024, 11, 14),
                Some("Afternoon Sitting"),
            ),
            (
                "2026-02/Tuesday%2C%2010th%20February%2C%202026%20at%202.30%20p.m..pdf",
                date(2026, 2, 10),
                Some("Afternoon Sitting"),
            ),
            (
                "2015-10/Hansard_Report_-_Wednesday__7th_October_2015A.pdf",
                date(2015, 10, 7),
                Some("Morning Sitting"),
            ),
            (
                "2017-05/Hansard_Report_-_Thursday_2nd_March_2017_P2.pdf",
                date(2017, 3, 2),
                Some("Afternoon Sitting"),
            ),
            (
                "2013-05/Tuesday_23rd_April_2013.pdf",
                date(2013, 4, 23),
                None,
            ),
            (
                "2013-05/Wednesday%20April%2024%202013%20PM.pdf",
                date(2013, 4, 24),
                Some("Afternoon Sitting"),
            ),
            (
                "2013-05/Hansard%20National%20Assembly%2028.03.2013A.pdf",
                date(2013, 3, 28),
                Some("Morning Sitting"),
            ),
            (
                "2013-10/Wednesday%2016th%20October%202013%20-%20Morning%20Sitting.pdf",
                date(2013, 10, 16),
                Some("Morning Sitting"),
            ),
        ];
        for (path, want_date, want_session) in cases {
            let url = format!("{FILES}/{path}");
            assert_eq!(hansard(&url), (want_date, want_session), "{path}");
        }
    }

    #[test]
    fn a_wrong_year_is_corrected_from_the_upload_folder() {
        // 24 June 2024 was a Monday; 24 June 2026 was a Wednesday.
        let url = format!(
            "{FILES}/2026-06/The%20Hansard%20-%20Wednesday%2C%2024%20June%202024%20%28P%29.pdf"
        );
        assert_eq!(
            hansard(&url),
            (date(2026, 6, 24), Some("Afternoon Sitting"))
        );
        // When no nearby year fits, the printed date stands.
        let url = format!("{FILES}/2015-03/Tuesday%2023rd%20February%202015.pdf");
        assert_eq!(hansard(&url).0, date(2015, 2, 23));
    }

    #[test]
    fn order_papers_and_undated_files_are_told_apart() {
        assert!(matches!(
            parse_file_name(&format!(
                "{FILES}/2026-12/SUPPLEMENTARY%20NO.%202%20ORDER%20PAPER%20FOR%20THURSDAY%2C%203RD%20DECEMBER%202026.pdf"
            )),
            FileName::NotHansard { .. }
        ));
        // A video link pasted where the PDF belongs.
        assert!(matches!(
            parse_file_name("https://www.youtube.com/watch?v=O79fAOxlVsM"),
            FileName::NotHansard { .. }
        ));
        assert!(matches!(
            parse_file_name(&format!("{FILES}/2017-06/Thursday%2025th%20May%20207.pdf")),
            FileName::Undated { name } if name == "Thursday 25th May 207"
        ));
    }

    #[test]
    fn re_uploads_share_a_dedupe_key() {
        let key = |path: &str| match parse_file_name(&format!("{FILES}/{path}")) {
            FileName::Hansard { dedupe_key, .. } => dedupe_key,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            key("2024-05/Hansard%20Report%20-%20Tuesday%2C%2014th%20May%202024%20%28P%29_1.pdf"),
            key("2024-05/Hansard%20Report%20-%20Tuesday%2C%2014th%20May%202024%20%28P%29.pdf"),
        );
        assert_eq!(
            key("2026-11/Wednesday%2C%2025th%20November%2C%202026%20at%202.30%20p.m._1.pdf"),
            key("2026-11/Wednesday%2C%2025th%20November%2C%202026%20at%202.30%20p.m..pdf"),
        );
        assert_eq!(
            key("2026-11/Tuesday%2C%2024th%20November%2C%202026%20at%202.30%20p.m_0.pdf"),
            key("2026-11/Tuesday%2C%2024th%20November%2C%202026%20at%202.30%20p.m..pdf"),
        );
        // A second part is a different document.
        assert_ne!(
            key("2017-05/Hansard_Report_-_Thursday_2nd_March_2017_P2.pdf"),
            key("2017-05/Hansard_Report_-_Thursday_2nd_March_2017_P.pdf"),
        );
    }
}
