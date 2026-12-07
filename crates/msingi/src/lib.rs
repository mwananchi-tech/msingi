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
