//! Parliament of Kenya's own site, parliament.go.ke.
//!
//! Each House publishes its Hansard as a paged list of PDFs, most with a link
//! to the sitting's video. This module finds the sittings on those lists.
//! Reading the PDFs is left to `crate::hansard_pdf`.
//!
//! Parliament also keeps every Hansard since 1995 in two DSpace
//! repositories, one per House, which `parser::repository` reads.
//!
//! `ParliamentScraper` implements the source traits for Hansard PDF listings,
//! transcripts and committees.

mod parser;
pub(crate) mod scraper;
pub mod types;

use async_trait::async_trait;

use crate::source::{CommitteeSource, HansardPdfSource, Source, SourceError, TranscriptSource};

pub(crate) const BASE_URL: &str = "https://www.parliament.go.ke";

pub use scraper::{ScraperError, WebScraper as ParliamentScraper};

/// The Parliament sitting today, such as `13th-parliament`. Parliament's
/// site shows only the sitting Parliament's committees, so committees are
/// read for this one alone.
pub fn current_parliament() -> &'static str {
    crate::dates::parliament_for_date(chrono::Utc::now().date_naive())
}

impl Source for ParliamentScraper {
    fn key(&self) -> &'static str {
        "parliament-go-ke"
    }
    fn name(&self) -> &'static str {
        "Parliament of Kenya"
    }
}

#[async_trait]
impl HansardPdfSource for ParliamentScraper {
    async fn hansard_pdfs(
        &self,
        house: crate::types::House,
        parliament: &str,
    ) -> Result<crate::parliament::types::ParliamentHansardCrawl, SourceError> {
        Ok(self.fetch_hansard_listings(house, parliament).await?)
    }

    async fn pdf_cover(
        &self,
        pdf_url: &str,
    ) -> Result<crate::hansard_pdf::HansardPdfCover, SourceError> {
        Ok(self.fetch_pdf_cover(pdf_url).await?)
    }
}

#[async_trait]
impl TranscriptSource for ParliamentScraper {
    async fn transcript(&self, url: &str) -> Result<crate::types::HansardSitting, SourceError> {
        Ok(self.fetch_transcript(url).await?)
    }
}

#[async_trait]
impl CommitteeSource for ParliamentScraper {
    async fn committees(
        &self,
        house: crate::types::House,
        parliament: &str,
    ) -> Result<Vec<crate::parliament::types::ParliamentCommittee>, SourceError> {
        Ok(self.fetch_committees(house, parliament).await?)
    }

    async fn committee(
        &self,
        committee: &crate::parliament::types::ParliamentCommittee,
    ) -> Result<crate::parliament::types::CommitteeDetail, SourceError> {
        Ok(self.fetch_committee(committee).await?)
    }
}
