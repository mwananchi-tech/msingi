#![doc = include_str!("../README.md")]

pub mod dates;
pub mod hansard_pdf;
pub mod kenya_law;
pub mod mzalendo;
pub mod parliament;
pub mod slug;
pub mod source;
pub mod types;

pub use hansard_pdf::HansardPdfCover;
pub use kenya_law::types::KenyaLawBill;
pub use mzalendo::unified::scraper::{MzalendoHansardScraper, MzalendoScraperError};
pub use mzalendo::unified::types::{
    Bill, BillDocument, BillDocumentKind, BillStage, BillStageKind, BillTrackerEntry,
    BillTrackerPage, MemberProfile, ParliamentaryActivity, SittingListOptions, StandingEnd,
    VoteRecord,
};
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
