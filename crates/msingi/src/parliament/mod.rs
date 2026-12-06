//! Parliament of Kenya's own site, parliament.go.ke.
//!
//! Each House publishes its Hansard as a paged list of PDFs, most with a link
//! to the sitting's video. This module finds the sittings on those lists.
//! Reading the PDFs is left to the transcript code in `mzalendo::current::pdf`.
//!
//! Parliament also keeps every Hansard since 1995 in two DSpace
//! repositories, one per House, which `repository` reads.

pub(crate) mod committees;
mod listing;
mod repository;
pub(crate) mod scraper;
pub(crate) mod types;

pub(crate) const BASE_URL: &str = "https://www.parliament.go.ke";

pub use scraper::{ScraperError, WebScraper as ParliamentScraper};

/// The Parliament sitting today, such as `13th-parliament`. Parliament's
/// site shows only the sitting Parliament's committees, so committees are
/// read for this one alone.
pub fn current_parliament() -> &'static str {
    crate::dates::parliament_for_date(chrono::Utc::now().date_naive())
}
