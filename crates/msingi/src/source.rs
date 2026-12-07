//! What each source offers, as traits.
//!
//! Every source has its own scraper: `MzalendoHansardScraper`, `ParliamentScraper`
//! and `KenyaLawScraper`. Each implements the traits for the data it has, in its
//! own module, and returns the shared types, so ingest code can take "anything
//! that lists bills" rather than one site. Two sources can offer the same data:
//! both mzalendo's bill tracker and Kenya Law list bills.
//!
//! Each trait is only as available as the sources that implement it: a build
//! with the `parliament` feature off has no `HansardPdfSource` or
//! `CommitteeSource`, and `SourceError` has no variant for that source.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// Any source's error.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    #[cfg(feature = "mzalendo")]
    #[error(transparent)]
    Mzalendo(#[from] crate::mzalendo::unified::MzalendoScraperError),
    #[cfg(feature = "parliament")]
    #[error(transparent)]
    Parliament(#[from] crate::parliament::ScraperError),
    #[cfg(feature = "kenya-law")]
    #[error(transparent)]
    KenyaLaw(#[from] crate::kenya_law::ScraperError),
}

/// A source of data, named for logs and run records.
pub trait Source {
    /// A key naming the scraper. For Parliament and Kenya Law it is also the
    /// `data_sources` key their records are kept under. mzalendo's scraper
    /// covers two sites, so its records go under `mzalendo-current` or
    /// `mzalendo-archive` by the site that served them.
    fn key(&self) -> &'static str;
    /// A name for people.
    fn name(&self) -> &'static str;
}

/// Lists Hansard PDFs and reads their cover pages.
#[cfg(feature = "parliament")]
#[async_trait]
pub trait HansardPdfSource: Source + Sync {
    /// Every Hansard PDF one House lists for one parliament.
    async fn hansard_pdfs(
        &self,
        house: crate::types::House,
        parliament: &str,
    ) -> Result<crate::parliament::types::ParliamentHansardCrawl, SourceError>;

    /// The house, date and start time a Hansard PDF's first page gives.
    async fn pdf_cover(
        &self,
        pdf_url: &str,
    ) -> Result<crate::hansard_pdf::HansardPdfCover, SourceError>;
}

/// Reads a sitting's full transcript.
#[async_trait]
pub trait TranscriptSource: Source + Sync {
    /// The transcript at `url`: a sitting page or PDF this source serves.
    async fn transcript(&self, url: &str) -> Result<crate::types::HansardSitting, SourceError>;
}

/// Lists a House's committees, with their members and reports.
#[cfg(feature = "parliament")]
#[async_trait]
pub trait CommitteeSource: Source + Sync {
    /// The committees of a House in a parliament.
    async fn committees(
        &self,
        house: crate::types::House,
        parliament: &str,
    ) -> Result<Vec<crate::parliament::types::ParliamentCommittee>, SourceError>;

    /// A committee's members and reports.
    async fn committee(
        &self,
        committee: &crate::parliament::types::ParliamentCommittee,
    ) -> Result<crate::parliament::types::CommitteeDetail, SourceError>;
}

/// Lists a House's members for a parliament.
#[async_trait]
pub trait MemberSource: Source + Sync {
    async fn members(
        &self,
        house: crate::types::House,
        parliament: &str,
    ) -> Result<Vec<crate::types::Member>, SourceError>;
}

/// A bill as a listing of bills gives it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ListedBill {
    /// The title as the source prints it.
    pub title: String,
    /// The House it was published in, when the source says.
    pub house: Option<crate::types::House>,
    pub year: Option<i32>,
    /// "National Assembly Bill No. 45 of 2024", when the source gives it.
    pub bill_number: Option<String>,
    /// The bill's page on the source.
    pub url: String,
}

/// Lists bills.
#[async_trait]
pub trait BillListSource: Source + Sync {
    async fn listed_bills(&self) -> Result<Vec<ListedBill>, SourceError>;
}

#[cfg(all(
    test,
    feature = "mzalendo",
    feature = "parliament",
    feature = "kenya-law"
))]
mod tests {
    use super::*;

    #[test]
    fn each_scraper_names_its_source() {
        let mzalendo = crate::mzalendo::unified::MzalendoHansardScraper::new().unwrap();
        let parliament = crate::parliament::ParliamentScraper::new().unwrap();
        let kenya_law = crate::kenya_law::KenyaLawScraper::new().unwrap();
        let sources: [&dyn Source; 3] = [&mzalendo, &parliament, &kenya_law];
        let keys: Vec<&str> = sources.iter().map(|source| source.key()).collect();
        assert_eq!(keys, ["mzalendo-unified", "parliament-go-ke", "kenya-law"]);
    }
}
