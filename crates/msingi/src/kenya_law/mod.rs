//! Kenya Law, kenyalaw.org: the bills both Houses have published since 2013.
//!
//! The listing at `/bills/` is the only part read. Each bill's own page sits
//! behind a WAF challenge, and the listing already gives the title, the
//! House, the date and a stable Akoma Ntoso link. Unfiltered paging stops at
//! page 10, so the scraper pages one year at a time.
//!
//! `KenyaLawScraper` implements the source trait for listing bills.

mod parser;
pub(crate) mod scraper;
pub(crate) mod types;

use async_trait::async_trait;

use crate::source::{BillListSource, ListedBill, Source, SourceError};

pub(crate) const BASE_URL: &str = "https://kenyalaw.org";

pub use scraper::{ScraperError, WebScraper as KenyaLawScraper};

impl Source for KenyaLawScraper {
    fn key(&self) -> &'static str {
        "kenya-law"
    }
    fn name(&self) -> &'static str {
        "Kenya Law"
    }
}

#[async_trait]
impl BillListSource for KenyaLawScraper {
    async fn listed_bills(&self) -> Result<Vec<ListedBill>, SourceError> {
        Ok(self
            .fetch_bills()
            .await?
            .into_iter()
            .map(|bill| ListedBill {
                bill_number: bill.bill_number(),
                house: Some(bill.house),
                year: Some(bill.year),
                title: bill.title,
                url: bill.url,
            })
            .collect())
    }
}
