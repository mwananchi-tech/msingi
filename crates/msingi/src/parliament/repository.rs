//! Parliament's Hansard repositories: one DSpace 7 site per House.
//!
//! | House | Site | Reach |
//! |---|---|---|
//! | National Assembly | `hansardna.parliament.go.ke` | 1995 onward, 7th to 13th Parliament |
//! | Senate | `hansardsn.parliament.go.ke` | 2013 onward |
//!
//! The search endpoint returns a page of reports with their PDFs embedded
//! (`embed=bundles/bitstreams`) and the collection each belongs to
//! (`embed=owningCollection`), so one request covers forty reports.

use std::sync::LazyLock;

use chrono::NaiveDate;
use regex::Regex;
use serde_json::Value;

use super::listing::{session_type, sitting_date};
use super::types::{
    ParliamentHansardCrawl, ParliamentHansardListing, SkippedHansardReason, SkippedHansardRow,
};
use crate::dates::weekday_matches;
use crate::types::House;

/// Reports per search request. The repositories take about 11 seconds for
/// a page of 50 with its PDFs embedded, over 35 for a page of 100, and now
/// and then far longer; a page that keeps failing is fetched in halves.
pub(super) const PAGE_SIZE: u32 = 40;

static WEEKDAY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(monday|tuesday|wednesday|thursday|friday|saturday|sunday)\b")
        .expect("invalid weekday regex")
});
static PARLIAMENT_COLLECTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\s*(\d{1,2}(?:st|nd|rd|th))\s+parliament\s*$")
        .expect("invalid parliament collection regex")
});

/// The smallest page a failing page is split into.
pub(super) const MIN_PAGE_SIZE: u32 = 5;

/// How long one search request may take.
pub(super) const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);

/// The repository site for a House.
pub(super) fn repository_host(house: House) -> &'static str {
    match house {
        House::NationalAssembly => "https://hansardna.parliament.go.ke",
        House::Senate => "https://hansardsn.parliament.go.ke",
    }
}

/// The search URL for the `size` reports starting at report `start`, oldest
/// first. `start` must be a multiple of `size`.
pub(super) fn search_url(house: House, start: u32, size: u32) -> String {
    format!(
        "{}/server/api/discover/search/objects?dsoType=ITEM&sort=dc.date.issued,ASC&size={size}&page={}&embed=bundles/bitstreams&embed=owningCollection",
        repository_host(house),
        start / size
    )
}

/// One page of search results.
#[derive(Debug, Default)]
pub(super) struct RepositoryPage {
    pub listings: Vec<ParliamentHansardListing>,
    pub skipped: Vec<SkippedHansardRow>,
    /// The number of reports the search holds, from the page's own count.
    pub total_reports: u32,
}

/// Parse a page of a repository search.
pub(super) fn parse_search_page(house: House, json: &str) -> Result<RepositoryPage, String> {
    let root: Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let result = &root["_embedded"]["searchResult"];
    let total_reports = result["page"]["totalElements"]
        .as_u64()
        .ok_or("search result has no report count")? as u32;
    let mut page = RepositoryPage {
        total_reports,
        ..Default::default()
    };
    let objects = result["_embedded"]["objects"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    for object in objects {
        let item = &object["_embedded"]["indexableObject"];
        match parse_item(house, item) {
            Ok(listing) => page.listings.push(listing),
            Err(skipped) => page.skipped.push(skipped),
        }
    }
    Ok(page)
}

fn parse_item(house: House, item: &Value) -> Result<ParliamentHansardListing, SkippedHansardRow> {
    let title = first_value(item, "dc.title")
        .or_else(|| item["name"].as_str())
        .unwrap_or_default()
        .trim()
        .to_owned();
    let handle = first_value(item, "dc.identifier.uri")
        .filter(|uri| uri.contains("/handle/"))
        .map(str::to_owned)
        .unwrap_or_default();
    let skip = |reason, pdf_url: String| SkippedHansardRow {
        pdf_url,
        file_name: title.clone(),
        reason,
    };

    let Some(pdf_url) = original_pdf(item) else {
        return Err(skip(SkippedHansardReason::NoPdf, handle));
    };
    let issued = first_value(item, "dc.date.issued")
        .and_then(|value| NaiveDate::parse_from_str(value.get(..10)?, "%Y-%m-%d").ok());
    let Some((date, session_type)) = report_date(&title, issued) else {
        return Err(skip(SkippedHansardReason::Undated, pdf_url));
    };
    let collection = item["_embedded"]["owningCollection"]["name"].as_str();
    let youtube_url = values(item, "dc.identifier.uri")
        .find(|uri| uri.contains("youtu"))
        .map(str::to_owned);

    Ok(ParliamentHansardListing {
        house,
        parliament: collection
            .and_then(parliament_from_collection)
            .unwrap_or_else(|| parliament_for_date(date).to_owned()),
        date,
        session_type: session_type.map(str::to_owned),
        pdf_url,
        file_name: title,
        youtube_url,
    })
}

/// The sitting date and session a report records.
///
/// `dc.date.issued` is the date when it agrees with the weekday in the
/// title, or the title names none. Otherwise the title's own date is used:
/// a few records carry a mistyped issued date ("24/10/0208").
fn report_date(
    title: &str,
    issued: Option<NaiveDate>,
) -> Option<(NaiveDate, Option<&'static str>)> {
    let normalized = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let from_title = sitting_date(&normalized, issued.map(|d| chrono::Datelike::year(&d)));
    let session = match &from_title {
        Some((_, rest)) => session_type(rest),
        None => session_type(&normalized),
    };
    let weekday = WEEKDAY.captures(&normalized).map(|c| c[1].to_owned());
    let issued_fits = |date: NaiveDate| {
        weekday
            .as_deref()
            .is_none_or(|weekday| weekday_matches(date, weekday))
    };
    let date = match (issued, from_title) {
        (Some(issued), _) if issued_fits(issued) => issued,
        (_, Some((title_date, _))) => title_date,
        (Some(issued), None) => issued,
        (None, None) => return None,
    };
    Some((date, session))
}

/// "7th Parliament" → `7th-parliament`; `None` for the special
/// collections ("Annual State Openning Sittings").
fn parliament_from_collection(name: &str) -> Option<String> {
    PARLIAMENT_COLLECTION
        .captures(name)
        .map(|c| format!("{}-parliament", c[1].to_lowercase()))
}

/// The parliament sitting on a date, by the first sitting of each.
pub(crate) fn parliament_for_date(date: NaiveDate) -> &'static str {
    const FIRST_SITTINGS: [(i32, u32, u32, &str); 6] = [
        (2022, 9, 8, "13th-parliament"),
        (2017, 8, 31, "12th-parliament"),
        (2013, 3, 28, "11th-parliament"),
        (2008, 1, 15, "10th-parliament"),
        (2003, 1, 1, "9th-parliament"),
        (1998, 1, 1, "8th-parliament"),
    ];
    FIRST_SITTINGS
        .iter()
        .find(|(y, m, d, _)| NaiveDate::from_ymd_opt(*y, *m, *d).is_some_and(|first| date >= first))
        .map(|(_, _, _, parliament)| *parliament)
        .unwrap_or("7th-parliament")
}

/// The content link of the report's PDF in its ORIGINAL bundle.
fn original_pdf(item: &Value) -> Option<String> {
    let bundles = item["_embedded"]["bundles"]["_embedded"]["bundles"].as_array()?;
    bundles
        .iter()
        .filter(|bundle| bundle["name"] == "ORIGINAL")
        .flat_map(|bundle| {
            bundle["_embedded"]["bitstreams"]["_embedded"]["bitstreams"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default()
        })
        .find(|bitstream| {
            bitstream["name"]
                .as_str()
                .is_some_and(|name| name.to_lowercase().ends_with(".pdf"))
        })
        .and_then(|bitstream| bitstream["_links"]["content"]["href"].as_str())
        .map(str::to_owned)
}

fn values<'a>(item: &'a Value, field: &str) -> impl Iterator<Item = &'a str> {
    item["metadata"][field]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|value| value["value"].as_str())
}

fn first_value<'a>(item: &'a Value, field: &str) -> Option<&'a str> {
    values(item, field).next()
}

/// Gather pages into one crawl, in order.
pub(super) fn merge_pages(
    pages: impl IntoIterator<Item = RepositoryPage>,
) -> ParliamentHansardCrawl {
    let mut crawl = ParliamentHansardCrawl::default();
    for page in pages {
        crawl.listings.extend(page.listings);
        crawl.skipped.extend(page.skipped);
    }
    crawl
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn page(house: House, name: &str) -> RepositoryPage {
        let json = fs::read_to_string(format!("fixtures/parliament/{name}.json"))
            .expect("missing fixture");
        parse_search_page(house, &json).expect("fixture parses")
    }

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn national_assembly_reports_from_1995_parse_with_their_pdfs() {
        let page = page(House::NationalAssembly, "repository_national_assembly_1995");
        assert_eq!(page.total_reports, 3515);
        assert_eq!(page.listings.len(), 10);
        assert!(page.skipped.is_empty());

        // A special collection: the parliament comes from the date.
        let opening = &page.listings[0];
        assert_eq!(opening.date, date(1995, 3, 21));
        assert_eq!(opening.parliament, "7th-parliament");
        assert_eq!(opening.session_type.as_deref(), Some("Afternoon Sitting"));
        assert!(
            opening
                .pdf_url
                .starts_with("https://hansardna.parliament.go.ke/server/api/core/bitstreams/")
        );
        assert!(opening.pdf_url.ends_with("/content"));

        let morning = &page.listings[7];
        assert_eq!(
            morning.file_name,
            "Hansard Report - Wednesday, 26 April , 1995(A)"
        );
        assert_eq!(morning.date, date(1995, 4, 26));
        assert_eq!(morning.session_type.as_deref(), Some("Morning Sitting"));
        assert_eq!(morning.parliament, "7th-parliament");
        // "Hansard Report - Wednesday, 12 April , 1995." names no session.
        assert_eq!(page.listings[4].session_type, None);
    }

    #[test]
    fn tenth_parliament_reports_name_their_collection() {
        let page = page(
            House::NationalAssembly,
            "repository_national_assembly_page_150",
        );
        assert_eq!(page.listings.len(), 10);
        assert!(
            page.listings
                .iter()
                .all(|l| l.parliament == "10th-parliament")
        );
        assert_eq!(page.listings[0].date, date(2009, 11, 25));
        assert_eq!(
            page.listings[0].session_type.as_deref(),
            Some("Morning Sitting")
        );
        assert_eq!(page.listings[2].session_type, None);
    }

    #[test]
    fn senate_reports_fall_back_to_the_title_when_the_issued_date_is_mistyped() {
        let page = page(House::Senate, "repository_senate_2013");
        // "Hansard Report - Wednesday, 24th October, 208", issued "24/10/0208":
        // neither gives a usable year.
        assert_eq!(page.skipped.len(), 1);
        assert_eq!(page.skipped[0].reason, SkippedHansardReason::Undated);
        assert_eq!(page.listings.len(), 9);

        let first = &page.listings[0];
        assert_eq!(first.house, House::Senate);
        assert_eq!(first.date, date(2013, 3, 28));
        assert_eq!(first.parliament, "11th-parliament");
        let pm = &page.listings[2];
        assert_eq!(pm.date, date(2013, 4, 17));
        assert_eq!(pm.session_type.as_deref(), Some("Afternoon Sitting"));
        assert_eq!(
            page.listings[3].session_type.as_deref(),
            Some("Morning Sitting")
        );
        // A joint sitting in the presidential address collection.
        assert_eq!(page.listings[1].parliament, "11th-parliament");
    }

    #[test]
    fn a_page_past_the_end_is_empty() {
        let page = page(House::Senate, "repository_senate_past_last_page");
        assert!(page.listings.is_empty());
        assert_eq!(page.total_reports, 1330);
    }

    #[test]
    fn issued_dates_that_contradict_the_weekday_give_way_to_the_title() {
        // Issued a day late; the title's Tuesday is right.
        let (d, session) = report_date(
            "Hansard Report - Tuesday, 04 April , 1995(P)",
            Some(date(1995, 4, 5)),
        )
        .unwrap();
        assert_eq!(d, date(1995, 4, 4));
        assert_eq!(session, Some("Afternoon Sitting"));
        // No weekday in the title: the issued date stands.
        let (d, _) = report_date("Hansard Report 1995", Some(date(1995, 4, 5))).unwrap();
        assert_eq!(d, date(1995, 4, 5));
    }

    #[test]
    fn parliaments_follow_their_first_sittings() {
        assert_eq!(parliament_for_date(date(1995, 3, 21)), "7th-parliament");
        assert_eq!(parliament_for_date(date(2008, 1, 14)), "9th-parliament");
        assert_eq!(parliament_for_date(date(2008, 1, 15)), "10th-parliament");
        assert_eq!(parliament_for_date(date(2013, 3, 28)), "11th-parliament");
        assert_eq!(parliament_for_date(date(2022, 9, 8)), "13th-parliament");
        assert_eq!(
            parliament_from_collection("12th Parliament").as_deref(),
            Some("12th-parliament")
        );
        assert_eq!(
            parliament_from_collection("Annual State Openning Sittings"),
            None
        );
    }
}

#[cfg(test)]
mod paging_tests {
    use super::*;

    #[test]
    fn halves_of_a_page_ask_for_the_same_reports() {
        let whole = search_url(House::Senate, 80, 40);
        assert!(whole.contains("size=40&page=2&"));
        assert!(search_url(House::Senate, 80, 20).contains("size=20&page=4&"));
        assert!(search_url(House::Senate, 100, 20).contains("size=20&page=5&"));
        assert_eq!(PAGE_SIZE % MIN_PAGE_SIZE, 0);
        assert!((PAGE_SIZE / MIN_PAGE_SIZE).is_power_of_two());
    }
}
