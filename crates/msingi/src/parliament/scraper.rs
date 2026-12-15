use std::collections::HashSet;
use std::time::Duration;

use reqwest::Client;

use super::parser::committees::{menu_path, parse_committee_menu, parse_committee_page};
use super::parser::listing::{
    FileName, ListingRow, has_next_page, parse_file_name, parse_listing_rows,
};
use super::parser::repository::{
    MIN_PAGE_SIZE, PAGE_SIZE, REQUEST_TIMEOUT, RepositoryPage, merge_pages, parse_search_page,
    search_url,
};
use super::types::{
    CommitteeDetail, ParliamentCommittee, ParliamentHansardCrawl, ParliamentHansardListing,
    SkippedHansardReason, SkippedHansardRow,
};
use crate::HansardSitting;
use crate::hansard_pdf::HansardPdfCover;
use crate::types::House;
use std::future::Future;
use std::pin::Pin;

/// Pause between listing requests, so a crawl sends at most one a second.
const REQUEST_INTERVAL: Duration = Duration::from_secs(1);

/// Pause before retrying a repository page, multiplied by the attempt.
const REPOSITORY_RETRY_PAUSE: Duration = Duration::from_secs(10);

/// A listing filter has never had more than about 25 pages. A crawl that
/// runs far past that is paging through something else.
const MAX_PAGES: u32 = 200;

#[derive(Debug, thiserror::Error)]
pub enum ScraperError {
    #[error("HTTP request failed: {0}")]
    HttpError(#[from] reqwest::Error),
    #[error("parliament.go.ke has no Hansard listing for '{0}'")]
    UnknownParliament(String),
    #[error("Stopped after {0} listing pages without reaching the last one")]
    TooManyPages(u32),
    #[error(
        "parliament.go.ke shows only the sitting Parliament's committees ({current}), not the {asked}'s"
    )]
    NotCurrentParliament { asked: String, current: String },
    #[error("Not a Parliament PDF: {0}")]
    NotParliamentPdf(String),
    #[error("PDF is larger than {0} bytes")]
    PdfTooLarge(usize),
    #[error(transparent)]
    Pdf(#[from] crate::hansard_pdf::PdfError),
    #[error("Unexpected Hansard repository response: {0}")]
    InvalidResponse(String),
}

#[derive(Debug, Clone)]
pub struct ParliamentScraper {
    client: Client,
    base_url: String,
    interval: Duration,
}

impl ParliamentScraper {
    /// A scraper for parliament.go.ke and Parliament's Hansard repositories.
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

    /// Every Hansard one House lists for one parliament, such as
    /// `13th-parliament`, newest first.
    ///
    /// Pages through each of the listing's filter values for that parliament
    /// until a page has no next link or no rows not already seen.
    pub async fn fetch_hansard_listings(
        &self,
        house: House,
        parliament: &str,
    ) -> Result<ParliamentHansardCrawl, ScraperError> {
        let filters = parliament_filter_values(parliament)
            .ok_or_else(|| ScraperError::UnknownParliament(parliament.to_string()))?;
        let mut collector = Collector::new(house, parliament);
        let mut requests = 0u32;
        for filter in filters {
            for page in 0.. {
                if page >= MAX_PAGES {
                    return Err(ScraperError::TooManyPages(page));
                }
                if requests > 0 {
                    tokio::time::sleep(self.interval).await;
                }
                requests += 1;
                let url = format!(
                    "{}{}?field_parliament_value={filter}&page={page}",
                    self.base_url,
                    listing_path(house)
                );
                log::info!("Fetching Parliament Hansard listing: {url}");
                let html = self
                    .client
                    .get(&url)
                    .send()
                    .await?
                    .error_for_status()?
                    .text()
                    .await?;
                let added = collector.add_page(parse_listing_rows(&html));
                if added == 0 || !has_next_page(&html) {
                    break;
                }
            }
        }
        Ok(collector.finish())
    }
}

/// The largest Hansard PDF read, in bytes.
const MAX_HANSARD_BYTES: usize = 50 * 1024 * 1024;
/// The largest other document read, in bytes. Committee reports are scans,
/// and a long one runs past 50 MB.
const MAX_DOCUMENT_BYTES: usize = 120 * 1024 * 1024;
/// How long a document download may take. The client's 30 seconds suit
/// pages, not a 100 MB scan.
const DOCUMENT_TIMEOUT: Duration = Duration::from_secs(300);

impl ParliamentScraper {
    /// Download a PDF from Parliament's own sites, such as a committee
    /// report, at most 120 MB. Its text is the caller's to read: a scanned
    /// report has none.
    pub async fn fetch_document(&self, url: &str) -> Result<Vec<u8>, ScraperError> {
        log::info!("Fetching Parliament document: {url}");
        self.download(url, MAX_DOCUMENT_BYTES, DOCUMENT_TIMEOUT)
            .await
    }

    /// Download a Hansard PDF from Parliament's own sites, at most 50 MB.
    async fn get_pdf(&self, pdf_url: &str) -> Result<Vec<u8>, ScraperError> {
        self.download(pdf_url, MAX_HANSARD_BYTES, Duration::from_secs(30))
            .await
    }

    /// Download a file from Parliament's own sites, at most `max_bytes`.
    async fn download(
        &self,
        pdf_url: &str,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<Vec<u8>, ScraperError> {
        let is_parliament = |url: &reqwest::Url| {
            url.scheme() == "https"
                && url.host_str().is_some_and(|host| {
                    ["parliament.go.ke", "senate.go.ke"]
                        .iter()
                        .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
                })
        };
        let parsed = reqwest::Url::parse(pdf_url)
            .map_err(|_| ScraperError::NotParliamentPdf(pdf_url.to_owned()))?;
        if !is_parliament(&parsed) {
            return Err(ScraperError::NotParliamentPdf(pdf_url.to_owned()));
        }
        let response = self
            .client
            .get(parsed)
            .timeout(timeout)
            .send()
            .await?
            .error_for_status()?;
        if !is_parliament(response.url()) {
            return Err(ScraperError::NotParliamentPdf(response.url().to_string()));
        }
        if response
            .content_length()
            .is_some_and(|length| length > max_bytes as u64)
        {
            return Err(ScraperError::PdfTooLarge(max_bytes));
        }
        let bytes = response.bytes().await?;
        if bytes.len() > max_bytes {
            return Err(ScraperError::PdfTooLarge(max_bytes));
        }
        Ok(bytes.to_vec())
    }

    /// Read the house, date and start time printed on a Hansard PDF's first
    /// page. Only PDFs on Parliament's own sites are read.
    pub async fn fetch_pdf_cover(&self, pdf_url: &str) -> Result<HansardPdfCover, ScraperError> {
        log::info!("Fetching Hansard PDF cover: {pdf_url}");
        let text = crate::hansard_pdf::extract_text(self.get_pdf(pdf_url).await?).await?;
        Ok(crate::hansard_pdf::parse_cover(&text)?)
    }

    /// A sitting's full transcript from Parliament's own Hansard PDF. The
    /// PDF carries no profile links or page summary; those come from the
    /// sitting's other sources.
    pub async fn fetch_transcript(&self, pdf_url: &str) -> Result<HansardSitting, ScraperError> {
        log::info!("Fetching Hansard PDF: {pdf_url}");
        let text = crate::hansard_pdf::extract_text(self.get_pdf(pdf_url).await?).await?;
        let sitting = crate::hansard_pdf::parse_sitting(&text, pdf_url)?;
        Ok(HansardSitting::from_parliament_pdf(
            sitting,
            pdf_url.to_owned(),
        ))
    }

    async fn get_page(&self, url: &str) -> Result<String, ScraperError> {
        Ok(self
            .client
            .get(url)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?)
    }

    /// Every committee on a House's committee menu, in menu order.
    ///
    /// The site shows only the sitting Parliament's committees, so asking for
    /// any other Parliament is an error rather than a request for pages that
    /// do not exist.
    pub async fn fetch_committees(
        &self,
        house: House,
        parliament: &str,
    ) -> Result<Vec<ParliamentCommittee>, ScraperError> {
        let current = super::current_parliament();
        if parliament != current {
            return Err(ScraperError::NotCurrentParliament {
                asked: parliament.to_string(),
                current: current.to_string(),
            });
        }
        // A joint sitting of both Houses has no committees of its own.
        let Some(path) = menu_path(house) else {
            return Ok(Vec::new());
        };
        let url = format!("{}{}", self.base_url, path);
        log::info!("Fetching Parliament committee menu: {url}");
        let committees = parse_committee_menu(&self.get_page(&url).await?, house, parliament);
        if committees.is_empty() {
            return Err(ScraperError::InvalidResponse(format!(
                "no committees on {url}"
            )));
        }
        Ok(committees)
    }

    /// One committee's page: its members and reports. Callers pace these
    /// requests; the menu has about 45 committees a House.
    pub async fn fetch_committee(
        &self,
        committee: &ParliamentCommittee,
    ) -> Result<CommitteeDetail, ScraperError> {
        log::info!("Fetching Parliament committee: {}", committee.url);
        let html = self.get_page(&committee.url).await?;
        Ok(parse_committee_page(&html, committee.clone()))
    }
}

impl ParliamentScraper {
    /// Every report in a House's Hansard repository, oldest first: since
    /// 1995 for the National Assembly, 2013 for the Senate. Sends one
    /// request at a time, forty reports each, a second apart.
    pub async fn fetch_repository_hansards(
        &self,
        house: House,
    ) -> Result<ParliamentHansardCrawl, ScraperError> {
        let mut pages = Vec::new();
        let mut total = PAGE_SIZE;
        let mut start = 0;
        while start < total {
            if start / PAGE_SIZE >= MAX_PAGES {
                return Err(ScraperError::TooManyPages(start / PAGE_SIZE));
            }
            if start > 0 {
                tokio::time::sleep(self.interval).await;
            }
            let page = self.fetch_repository_block(house, start, PAGE_SIZE).await?;
            total = page.total_reports;
            let empty = page.listings.is_empty() && page.skipped.is_empty();
            pages.push(page);
            if empty {
                break;
            }
            start += PAGE_SIZE;
        }
        Ok(merge_pages(pages))
    }

    /// The `size` reports from `start`. A block the repository keeps failing
    /// to answer is fetched as two halves, down to `MIN_PAGE_SIZE`.
    fn fetch_repository_block(
        &self,
        house: House,
        start: u32,
        size: u32,
    ) -> Pin<Box<dyn Future<Output = Result<RepositoryPage, ScraperError>> + Send + '_>> {
        Box::pin(async move {
            let url = search_url(house, start, size);
            log::info!("Fetching Hansard repository page: {url}");
            match self.get_repository_page(&url).await {
                Ok(json) => parse_search_page(house, &json).map_err(ScraperError::InvalidResponse),
                Err(error) if size > MIN_PAGE_SIZE => {
                    log::warn!("Splitting Hansard repository page {url}: {error}");
                    let half = size / 2;
                    let first = self.fetch_repository_block(house, start, half).await?;
                    tokio::time::sleep(self.interval).await;
                    let second = self
                        .fetch_repository_block(house, start + half, half)
                        .await?;
                    Ok(RepositoryPage {
                        total_reports: first.total_reports.max(second.total_reports),
                        listings: first.listings.into_iter().chain(second.listings).collect(),
                        skipped: first.skipped.into_iter().chain(second.skipped).collect(),
                    })
                }
                Err(error) => Err(error),
            }
        })
    }
}

impl ParliamentScraper {
    /// A repository search page. The repositories now and then take over a
    /// minute to answer, so a slow or failed request is tried once more
    /// after a pause.
    async fn get_repository_page(&self, url: &str) -> Result<String, ScraperError> {
        const ATTEMPTS: u32 = 2;
        let mut attempt = 1;
        loop {
            let result = async {
                self.client
                    .get(url)
                    .timeout(REQUEST_TIMEOUT)
                    .send()
                    .await?
                    .error_for_status()?
                    .text()
                    .await
            }
            .await;
            match result {
                Ok(json) => return Ok(json),
                Err(error) if attempt < ATTEMPTS => {
                    log::warn!("Hansard repository page failed (attempt {attempt}): {error}");
                    tokio::time::sleep(REPOSITORY_RETRY_PAUSE * attempt).await;
                    attempt += 1;
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
}

/// A House's Hansard listing. Each House lists the joint sittings on its own
/// listing, so a joint sitting has none of its own; asking for one reads the
/// National Assembly's.
fn listing_path(house: House) -> &'static str {
    match house {
        House::NationalAssembly | House::Joint => "/the-national-assembly/house-business/hansard",
        House::Senate => "/the-senate/Hansard",
    }
}

/// The listing's `field_parliament_value` filters that hold a parliament's
/// Hansards. Uploads from the 12th Parliament are spread over the years it
/// sat.
fn parliament_filter_values(parliament: &str) -> Option<&'static [&'static str]> {
    match parliament {
        "11th-parliament" => Some(&["2013"]),
        "12th-parliament" => Some(&["2017", "2018", "2019", "2020", "2021"]),
        "13th-parliament" => Some(&["2022"]),
        _ => None,
    }
}

/// Turns listing rows into listings, dropping rows already seen.
struct Collector {
    house: House,
    parliament: String,
    seen_urls: HashSet<String>,
    seen_files: HashSet<String>,
    crawl: ParliamentHansardCrawl,
}

impl Collector {
    fn new(house: House, parliament: &str) -> Self {
        Self {
            house,
            parliament: parliament.to_string(),
            seen_urls: HashSet::new(),
            seen_files: HashSet::new(),
            crawl: ParliamentHansardCrawl::default(),
        }
    }

    /// Add a page's rows and return how many were new.
    fn add_page(&mut self, rows: Vec<ListingRow>) -> usize {
        let mut added = 0;
        for row in rows {
            if !self.seen_urls.insert(row.pdf_url.clone()) {
                continue;
            }
            added += 1;
            let skip = |file_name: String, reason| SkippedHansardRow {
                pdf_url: row.pdf_url.clone(),
                file_name,
                reason,
            };
            match parse_file_name(&row.pdf_url) {
                FileName::NotHansard { name } => self
                    .crawl
                    .skipped
                    .push(skip(name, SkippedHansardReason::NotHansard)),
                FileName::Undated { name } => self
                    .crawl
                    .skipped
                    .push(skip(name, SkippedHansardReason::Undated)),
                FileName::Hansard {
                    name,
                    date,
                    session_type,
                    dedupe_key,
                } => {
                    if !self.seen_files.insert(dedupe_key) {
                        self.crawl
                            .skipped
                            .push(skip(name, SkippedHansardReason::Duplicate));
                        continue;
                    }
                    self.crawl.listings.push(ParliamentHansardListing {
                        house: self.house,
                        parliament: self.parliament.clone(),
                        date,
                        session_type: session_type.map(str::to_string),
                        pdf_url: row.pdf_url,
                        file_name: name,
                        youtube_url: row.youtube_url,
                    });
                }
            }
        }
        added
    }

    fn finish(self) -> ParliamentHansardCrawl {
        self.crawl
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;
    use std::fs;

    fn rows(name: &str) -> Vec<ListingRow> {
        parse_listing_rows(
            &fs::read_to_string(format!("fixtures/parliament/{name}")).expect("missing fixture"),
        )
    }

    #[test]
    fn collector_builds_listings_and_ignores_a_repeated_page() {
        let mut collector = Collector::new(House::Senate, "13th-parliament");
        assert_eq!(collector.add_page(rows("senate_hansard_listing")), 26);
        assert_eq!(collector.add_page(rows("senate_hansard_listing")), 0);
        let crawl = collector.finish();
        assert_eq!(crawl.listings.len(), 25);
        assert_eq!(crawl.skipped.len(), 1);
        assert_eq!(crawl.skipped[0].reason, SkippedHansardReason::Duplicate);
        assert!(crawl.skipped[0].pdf_url.ends_with("p.m_0.pdf"));
        let first = &crawl.listings[0];
        assert_eq!(first.house, House::Senate);
        assert_eq!(first.parliament, "13th-parliament");
        assert_eq!(first.date, NaiveDate::from_ymd_opt(2026, 12, 2).unwrap());
        assert_eq!(first.session_type.as_deref(), Some("Afternoon Sitting"));
        assert_eq!(
            first.file_name,
            "Wednesday, 2nd December, 2026 at 2.30 p.m."
        );
        assert_eq!(
            first.youtube_url.as_deref(),
            Some("https://www.youtube.com/watch?v=DW5OCrEnmcI")
        );
    }

    #[test]
    fn collector_records_re_uploads_as_duplicates() {
        let mut collector = Collector::new(House::NationalAssembly, "13th-parliament");
        let url = |suffix: &str| {
            format!(
                "https://www.parliament.go.ke/sites/default/files/2024-05/Hansard%20Report%20-%20Tuesday%2C%2014th%20May%202024%20%28P%29{suffix}.pdf"
            )
        };
        let row = |pdf_url: String| ListingRow {
            pdf_url,
            youtube_url: None,
        };
        assert_eq!(collector.add_page(vec![row(url("")), row(url("_1"))]), 2);
        let crawl = collector.finish();
        assert_eq!(crawl.listings.len(), 1);
        assert_eq!(crawl.skipped.len(), 1);
        assert_eq!(crawl.skipped[0].reason, SkippedHansardReason::Duplicate);
    }

    #[test]
    fn every_parliament_since_2013_has_a_listing_filter() {
        for parliament in ["11th-parliament", "12th-parliament", "13th-parliament"] {
            assert!(
                parliament_filter_values(parliament).is_some(),
                "{parliament}"
            );
        }
        assert!(parliament_filter_values("10th-parliament").is_none());
    }
}
