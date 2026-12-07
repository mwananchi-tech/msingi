//! mzalendo.com, the Hansard and member data Mzalendo publishes.
//!
//! - `archive`: info.mzalendo.com, the old site, for sittings before
//!   2013-03-28.
//! - `current`: mzalendo.com, for sittings since, members, profiles and the
//!   bill tracker, with in-process PDF extraction.
//! - `unified`: the `MzalendoHansardScraper` facade that routes between the two and
//!   merges their results.
//!
//! `MzalendoHansardScraper` implements the source traits for transcripts, members and
//! the bill tracker. It and its error are re-exported here.

pub(crate) mod archive;
pub(crate) mod current;
pub mod unified;

pub use unified::{MzalendoHansardScraper, MzalendoScraperError};

use async_trait::async_trait;

use crate::source::{
    BillListSource, ListedBill, MemberSource, Source, SourceError, TranscriptSource,
};

impl Source for unified::MzalendoHansardScraper {
    fn key(&self) -> &'static str {
        "mzalendo-unified"
    }
    fn name(&self) -> &'static str {
        "Mzalendo"
    }
}

#[async_trait]
impl TranscriptSource for unified::MzalendoHansardScraper {
    async fn transcript(&self, url: &str) -> Result<crate::types::HansardSitting, SourceError> {
        Ok(self.get_sitting(url).await?)
    }
}

#[async_trait]
impl MemberSource for unified::MzalendoHansardScraper {
    async fn members(
        &self,
        house: crate::types::House,
        parliament: &str,
    ) -> Result<Vec<crate::types::Member>, SourceError> {
        Ok(self.list_all_members(house, parliament).await?)
    }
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

#[async_trait]
impl BillListSource for unified::MzalendoHansardScraper {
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

#[cfg(test)]
mod tests {
    use super::*;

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
