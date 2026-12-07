//! What each source offers, as traits.
//!
//! Every source has its own scraper: mzalendo's [`crate::mzalendo::unified::HansardScraper`],
//! Parliament's [`crate::parliament::ParliamentScraper`] and Kenya Law's [`crate::kenya_law::KenyaLawScraper`].
//! Each implements the traits for the data it has, and returns the shared
//! types, so ingest code can take "anything that lists bills" rather than one
//! site. Two sources can offer the same data: both mzalendo's bill tracker
//! and Kenya Law list bills.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// Any source's error.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    #[error(transparent)]
    Mzalendo(#[from] crate::mzalendo::unified::ScraperError),
    #[error(transparent)]
    Parliament(#[from] crate::parliament::ScraperError),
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
    async fn transcript(
        &self,
        url: &str,
    ) -> Result<crate::mzalendo::unified::types::HansardSitting, SourceError>;
}

/// Lists a House's committees, with their members and reports.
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
    ) -> Result<Vec<crate::mzalendo::unified::types::Member>, SourceError>;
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

fn house_from_number(number: &str) -> Option<crate::types::House> {
    let lower = number.to_lowercase();
    if lower.contains("national assembly") {
        Some(crate::types::House::NationalAssembly)
    } else if lower.contains("senate") {
        Some(crate::types::House::Senate)
    } else {
        None
    }
}

impl Source for crate::mzalendo::unified::HansardScraper {
    fn key(&self) -> &'static str {
        "mzalendo-unified"
    }
    fn name(&self) -> &'static str {
        "Mzalendo"
    }
}

#[async_trait]
impl TranscriptSource for crate::mzalendo::unified::HansardScraper {
    async fn transcript(
        &self,
        url: &str,
    ) -> Result<crate::mzalendo::unified::types::HansardSitting, SourceError> {
        Ok(self.get_sitting(url).await?)
    }
}

#[async_trait]
impl MemberSource for crate::mzalendo::unified::HansardScraper {
    async fn members(
        &self,
        house: crate::types::House,
        parliament: &str,
    ) -> Result<Vec<crate::mzalendo::unified::types::Member>, SourceError> {
        Ok(self.list_all_members(house, parliament).await?)
    }
}

#[async_trait]
impl BillListSource for crate::mzalendo::unified::HansardScraper {
    /// Every bill on mzalendo's bill tracker, page by page.
    async fn listed_bills(&self) -> Result<Vec<ListedBill>, SourceError> {
        const MAX_PAGES: u32 = 200;
        let mut bills = Vec::new();
        let mut page = 1;
        let mut last_page = 1;
        while page <= last_page && page <= MAX_PAGES {
            let listing = self.list_tracker_bills(page).await?;
            if listing.entries.is_empty() {
                break;
            }
            last_page = listing.last_page.max(page);
            bills.extend(listing.entries.into_iter().map(|entry| ListedBill {
                house: entry.bill_number.as_deref().and_then(house_from_number),
                title: entry.name,
                year: entry.year,
                bill_number: entry.bill_number,
                url: entry.tracker_url,
            }));
            page += 1;
        }
        Ok(bills)
    }
}

impl Source for crate::parliament::ParliamentScraper {
    fn key(&self) -> &'static str {
        "parliament-go-ke"
    }
    fn name(&self) -> &'static str {
        "Parliament of Kenya"
    }
}

#[async_trait]
impl HansardPdfSource for crate::parliament::ParliamentScraper {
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
impl TranscriptSource for crate::parliament::ParliamentScraper {
    async fn transcript(
        &self,
        url: &str,
    ) -> Result<crate::mzalendo::unified::types::HansardSitting, SourceError> {
        Ok(self.fetch_transcript(url).await?)
    }
}

#[async_trait]
impl CommitteeSource for crate::parliament::ParliamentScraper {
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

impl Source for crate::kenya_law::KenyaLawScraper {
    fn key(&self) -> &'static str {
        "kenya-law"
    }
    fn name(&self) -> &'static str {
        "Kenya Law"
    }
}

#[async_trait]
impl BillListSource for crate::kenya_law::KenyaLawScraper {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_scraper_names_its_source() {
        let mzalendo = crate::mzalendo::unified::HansardScraper::new().unwrap();
        let parliament = crate::parliament::ParliamentScraper::new().unwrap();
        let kenya_law = crate::kenya_law::KenyaLawScraper::new().unwrap();
        let sources: [&dyn Source; 3] = [&mzalendo, &parliament, &kenya_law];
        let keys: Vec<&str> = sources.iter().map(|source| source.key()).collect();
        assert_eq!(keys, ["mzalendo-unified", "parliament-go-ke", "kenya-law"]);
    }

    #[test]
    fn tracker_numbers_name_the_house() {
        assert_eq!(
            house_from_number("Senate Bill No. 4 of 2026"),
            Some(crate::types::House::Senate)
        );
        assert_eq!(
            house_from_number("National Assembly Bill No.14 of 2024"),
            Some(crate::types::House::NationalAssembly)
        );
        assert_eq!(house_from_number("Bill No. 4"), None);
    }
}
