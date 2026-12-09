//! What each source offers, as traits.
//!
//! Every source has its own scraper: `MzalendoHansardScraper`, `ParliamentScraper`
//! and `KenyaLawScraper`. Each implements the traits for the data it has, in its
//! own module, and returns the shared types, so ingest code can take "anything
//! that reads a transcript" rather than one site.
//!
//! A trait earns its place only when something is substituted for it: a second
//! source, or a test double. Member lists, the bill tracker and Kenya Law's
//! listing are called on their concrete scrapers, because a trait with one
//! caller and no substitute is indirection, not a seam.
//!
//! Each trait is only as available as the sources that implement it: a build
//! with the `parliament` feature off has no `HansardPdfSource` or
//! `CommitteeSource`, and `SourceError` has no variant for that source.

use async_trait::async_trait;

/// Any source's error.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    #[cfg(feature = "mzalendo")]
    #[error(transparent)]
    Mzalendo(#[from] crate::mzalendo::unified::MzalendoScraperError),
    #[cfg(feature = "parliament")]
    #[error(transparent)]
    Parliament(#[from] crate::parliament::ScraperError),
}

/// Lists Hansard PDFs and reads their cover pages.
#[cfg(feature = "parliament")]
#[async_trait]
pub trait HansardPdfSource: Sync {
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
pub trait TranscriptSource: Sync {
    /// The transcript at `url`: a sitting page or PDF this source serves.
    async fn transcript(&self, url: &str) -> Result<crate::types::HansardSitting, SourceError>;
}

/// Lists a House's committees, with their members and reports.
#[cfg(feature = "parliament")]
#[async_trait]
pub trait CommitteeSource: Sync {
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
