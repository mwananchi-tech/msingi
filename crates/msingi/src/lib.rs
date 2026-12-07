#![cfg_attr(
    all(feature = "mzalendo", feature = "parliament", feature = "kenya-law"),
    doc = include_str!("../README.md")
)]
//! Scrapers and parsers for Kenyan parliamentary records, from mzalendo,
//! Parliament and Kenya Law.
//!
//! The full crate documentation is the README, which is included when every
//! source feature is on (the default). A build with sources turned off leaves
//! it out: its examples name all three scrapers. See the modules the features
//! you chose enable, or the README in the repository.

pub mod dates;
#[cfg(any(feature = "current", feature = "parliament"))]
pub mod hansard_pdf;
#[cfg(feature = "kenya-law")]
pub mod kenya_law;
#[cfg(any(feature = "mzalendo", feature = "archive", feature = "current"))]
pub mod mzalendo;
#[cfg(feature = "parliament")]
pub mod parliament;
pub mod slug;
pub mod source;
pub mod transcript;
pub mod types;
mod urls;

#[cfg(any(feature = "current", feature = "parliament"))]
pub use hansard_pdf::HansardPdfCover;
#[cfg(feature = "kenya-law")]
pub use kenya_law::types::KenyaLawBill;
#[cfg(all(feature = "archive", feature = "current"))]
pub use mzalendo::unified::scraper::{MzalendoHansardScraper, MzalendoScraperError};
#[cfg(all(feature = "archive", feature = "current"))]
pub use mzalendo::unified::types::{
    Bill, BillDocument, BillDocumentKind, BillStage, BillStageKind, BillTrackerEntry,
    BillTrackerPage, MemberProfile, ParliamentaryActivity, SittingListOptions, StandingEnd,
    VoteRecord,
};
#[cfg(feature = "parliament")]
pub use parliament::types::{
    CommitteeDetail, CommitteeMember, CommitteeReport, CommitteeRole, ParliamentCommittee,
    ParliamentHansardCrawl, ParliamentHansardListing, SkippedHansardReason, SkippedHansardRow,
};
pub use types::{
    Contribution, DataSource, HansardListing, HansardListingKind, HansardSection, HansardSitting,
    HansardSubsection, House, Member,
};

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    /// Fixtures are plain text: an HTML page is saved under a descriptive name
    /// with no `.html` extension. This keeps `fixtures/` free of files that
    /// look like pages to a browser or an editor's HTML mode.
    #[test]
    fn fixtures_are_plain_text() {
        fn named_html(dir: &Path, found: &mut Vec<String>) {
            for entry in fs::read_dir(dir).expect("fixtures must be readable") {
                let path = entry.expect("readable fixture").path();
                if path.is_dir() {
                    named_html(&path, found);
                } else if let Some(extension) = path.extension()
                    && (extension.eq_ignore_ascii_case("html")
                        || extension.eq_ignore_ascii_case("htm"))
                {
                    found.push(path.display().to_string());
                }
            }
        }

        let mut found = Vec::new();
        named_html(Path::new("fixtures"), &mut found);
        assert!(
            found.is_empty(),
            "save HTML fixtures as plain text, with no .html extension: {found:?}"
        );
    }
}
