//! Parsing for Kenya Law's bill listing.

use std::sync::LazyLock;

use chrono::{Datelike, NaiveDate};
use regex::Regex;
use scraper::{Html, Selector};

use super::{BASE_URL, types::KenyaLawBill};
use crate::types::House;

static ROW: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("tr.document-row").expect("invalid document row selector"));
static TITLE_LINK: LazyLock<Selector> = LazyLock::new(|| {
    Selector::parse("td.cell-title a[data-key-link=document]").expect("invalid title selector")
});
static DATE_CELL: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("td.cell-date").expect("invalid date cell selector"));
static YEAR_OPTION: LazyLock<Selector> = LazyLock::new(|| {
    Selector::parse("input[name=years][value]").expect("invalid year option selector")
});
static PAGE_LINK: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("a.page-link").expect("invalid page link selector"));

/// `/akn/ke/bill/na/2024/45/eng@2024-11-01` or
/// `/akn/ke/bill/senate/2025-07-22/the-…-bill-2025/eng@2025-07-22`.
static AKN_LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(/akn/ke/bill/(na|senate)/([^/]+)/([^/]+))(?:/|$)").expect("invalid akn regex")
});
static TITLE_YEAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\d{4})\s*$").expect("invalid title year regex"));

/// Every bill row on one listing page. Rows without a bill link or a
/// readable date are left out, since they cannot be identified.
pub(super) fn parse_bills(html: &str) -> Vec<KenyaLawBill> {
    let document = Html::parse_document(html);
    document
        .select(&ROW)
        .filter_map(|row| {
            let link = row.select(&TITLE_LINK).next()?;
            let href = link.value().attr("href")?;
            let title = tidy_title(&link.text().collect::<String>());
            let date_text = row.select(&DATE_CELL).next()?.text().collect::<String>();
            let date = NaiveDate::parse_from_str(date_text.trim(), "%d %B %Y").ok()?;
            parse_bill(href, title, date)
        })
        .collect()
}

fn parse_bill(href: &str, title: String, date: NaiveDate) -> Option<KenyaLawBill> {
    let captures = AKN_LINK.captures(href)?;
    let house = match &captures[2] {
        "na" => House::NationalAssembly,
        _ => House::Senate,
    };
    let (link_year, number) = match (captures[3].parse::<i32>(), captures[4].parse::<u32>()) {
        (Ok(year), Ok(number)) if captures[3].len() == 4 => (Some(year), Some(number)),
        _ => (None, None),
    };
    let year = TITLE_YEAR
        .captures(&title)
        .and_then(|c| c[1].parse::<i32>().ok())
        .or(link_year)
        .unwrap_or_else(|| date.year());
    Some(KenyaLawBill {
        house,
        year,
        number,
        date,
        url: format!("{BASE_URL}{href}"),
        work: captures[1].to_string(),
        title,
    })
}

/// "The Child Justice Bill , 2022" -> "The Child Justice Bill, 2022", and
/// "Bill,2024" -> "Bill, 2024".
fn tidy_title(raw: &str) -> String {
    let joined = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let joined = joined.replace(" ,", ",");
    match joined.rfind(',') {
        Some(at) if !joined[at + 1..].starts_with(' ') => {
            format!("{}, {}", &joined[..at], &joined[at + 1..])
        }
        _ => joined,
    }
}

/// The years the listing offers as filters, oldest first.
pub(super) fn parse_years(html: &str) -> Vec<i32> {
    let document = Html::parse_document(html);
    let mut years: Vec<i32> = document
        .select(&YEAR_OPTION)
        .filter_map(|input| input.value().attr("value")?.parse().ok())
        .collect();
    years.sort_unstable();
    years.dedup();
    years
}

/// Whether the pager links a next page.
pub(super) fn has_next_page(html: &str) -> bool {
    let document = Html::parse_document(html);
    document
        .select(&PAGE_LINK)
        .any(|link| link.text().collect::<String>().trim() == "Next")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!("fixtures/kenya_law/{name}"))
            .expect("fixture must be readable")
    }

    #[test]
    fn reads_every_row_of_a_year_page() {
        let first = parse_bills(&fixture("bills_2023_page_1.html"));
        let second = parse_bills(&fixture("bills_2023_page_2.html"));
        assert_eq!(first.len(), 50);
        assert_eq!(second.len(), 49);
        assert!(first.iter().chain(&second).all(|bill| bill.year == 2023));
        assert!(has_next_page(&fixture("bills_2023_page_1.html")));
        assert!(!has_next_page(&fixture("bills_2023_page_2.html")));
    }

    #[test]
    fn reads_the_years_on_offer() {
        let years = parse_years(&fixture("bills_2023_page_1.html"));
        assert_eq!(years.first(), Some(&2013));
        assert!(years.contains(&2026));
        assert_eq!(years.len(), 14);
    }

    #[test]
    fn numbered_links_give_the_bill_number() {
        let bill = parse_bill(
            "/akn/ke/bill/na/2024/45/eng@2024-11-01",
            tidy_title("The Public Finance Management (Amendment) (No. 4) Bill , 2024"),
            NaiveDate::from_ymd_opt(2024, 11, 1).unwrap(),
        )
        .unwrap();
        assert_eq!(bill.house, House::NationalAssembly);
        assert_eq!(
            bill.title,
            "The Public Finance Management (Amendment) (No. 4) Bill, 2024"
        );
        assert_eq!(bill.year, 2024);
        assert_eq!(
            bill.bill_number().as_deref(),
            Some("National Assembly Bill No. 45 of 2024")
        );
        assert_eq!(bill.work, "/akn/ke/bill/na/2024/45");
        assert_eq!(
            bill.url,
            "https://kenyalaw.org/akn/ke/bill/na/2024/45/eng@2024-11-01"
        );
    }

    #[test]
    fn dated_links_have_no_number() {
        let bill = parse_bill(
            "/akn/ke/bill/senate/2025-07-22/the-constitution-of-kenya-amendment-bill-2025/eng@2025-07-22",
            tidy_title("The Constitution of Kenya (Amendment) Bill , 2025"),
            NaiveDate::from_ymd_opt(2025, 7, 22).unwrap(),
        )
        .unwrap();
        assert_eq!(bill.house, House::Senate);
        assert_eq!(bill.number, None);
        assert_eq!(bill.year, 2025);
        assert_eq!(
            bill.work,
            "/akn/ke/bill/senate/2025-07-22/the-constitution-of-kenya-amendment-bill-2025"
        );
    }

    #[test]
    fn a_title_without_a_year_takes_the_link_year() {
        let bill = parse_bill(
            "/akn/ke/bill/senate/2020/11/eng@2020-08-10",
            tidy_title("The Co-operative Societies (Amendment) Bill"),
            NaiveDate::from_ymd_opt(2020, 8, 10).unwrap(),
        )
        .unwrap();
        assert_eq!(bill.year, 2020);
        assert_eq!(
            bill.bill_number().as_deref(),
            Some("Senate Bill No. 11 of 2020")
        );
    }

    #[test]
    fn tidies_title_spacing() {
        assert_eq!(
            tidy_title("The Penal Code (Amendment) Bill,  2026"),
            "The Penal Code (Amendment) Bill, 2026"
        );
        assert_eq!(
            tidy_title("The Public Finance Management (Amendment) Bill,2024"),
            "The Public Finance Management (Amendment) Bill, 2024"
        );
    }
}
