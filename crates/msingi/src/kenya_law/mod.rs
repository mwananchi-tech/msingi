//! Kenya Law, kenyalaw.org: the bills both Houses have published since 2013.
//!
//! The listing at `/bills/` is the only part read. Each bill's own page sits
//! behind a WAF challenge, and the listing already gives the title, the
//! House, the date and a stable Akoma Ntoso link. Unfiltered paging stops at
//! page 10, so the scraper pages one year at a time.
//!
//! `KenyaLawScraper` lists the bills; the pipeline reads them with
//! `fetch_bills`.

mod parser;
pub(crate) mod scraper;
pub(crate) mod types;

pub(crate) const BASE_URL: &str = "https://kenyalaw.org";

pub use scraper::{KenyaLawScraper, ScraperError};
