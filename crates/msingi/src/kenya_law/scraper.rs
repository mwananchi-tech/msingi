use std::collections::HashSet;
use std::time::Duration;

use reqwest::Client;

use super::parser::{has_next_page, parse_bills, parse_years};
use super::types::KenyaLawBill;

/// Pause between listing requests, so a crawl sends at most one a second.
const REQUEST_INTERVAL: Duration = Duration::from_secs(1);

/// The busiest year so far had 99 bills, two pages. A year that runs far
/// past that is paging through something else.
const MAX_PAGES_PER_YEAR: u32 = 20;

#[derive(Debug, thiserror::Error)]
pub enum ScraperError {
    #[error("HTTP request failed: {0}")]
    HttpError(#[from] reqwest::Error),
    #[error("Kenya Law's bill listing offers no years to page through")]
    NoYears,
    #[error("Stopped after {0} pages of {1} without reaching the last one")]
    TooManyPages(u32, i32),
}

#[derive(Debug, Clone)]
pub struct KenyaLawScraper {
    client: Client,
    base_url: String,
    interval: Duration,
}

impl KenyaLawScraper {
    /// A scraper for Kenya Law's bill listing.
    pub fn new() -> Result<Self, ScraperError> {
        let client = Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent(format!(
                "{}/{}",
                env!("CARGO_PKG_NAME"),
                env!("CARGO_PKG_VERSION")
            ))
            .build()?;
        Ok(Self {
            client,
            base_url: super::BASE_URL.to_string(),
            interval: REQUEST_INTERVAL,
        })
    }

    async fn get(&self, url: &str) -> Result<String, ScraperError> {
        log::info!("Fetching Kenya Law bill listing: {url}");
        Ok(self
            .client
            .get(url)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?)
    }

    /// Every bill on Kenya Law's listing, oldest year first, each once.
    ///
    /// Reads the years on offer from the first page, then pages through
    /// each year, a second between requests.
    pub async fn fetch_bills(&self) -> Result<Vec<KenyaLawBill>, ScraperError> {
        let first = self.get(&format!("{}/bills/", self.base_url)).await?;
        let years = parse_years(&first);
        if years.is_empty() {
            return Err(ScraperError::NoYears);
        }
        let mut seen = HashSet::new();
        let mut bills = Vec::new();
        for year in years {
            for page in 1.. {
                if page > MAX_PAGES_PER_YEAR {
                    return Err(ScraperError::TooManyPages(MAX_PAGES_PER_YEAR, year));
                }
                tokio::time::sleep(self.interval).await;
                let html = self
                    .get(&format!(
                        "{}/bills/?years={year}&page={page}",
                        self.base_url
                    ))
                    .await?;
                let mut added = 0;
                for bill in parse_bills(&html) {
                    if seen.insert(bill.work.clone()) {
                        bills.push(bill);
                        added += 1;
                    }
                }
                if added == 0 || !has_next_page(&html) {
                    break;
                }
            }
        }
        Ok(bills)
    }
}
