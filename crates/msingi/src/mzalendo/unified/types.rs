use chrono::NaiveDate;

/// Options for [`crate::mzalendo::unified::MzalendoHansardScraper::list_sittings`].
///
/// The data source is chosen automatically:
/// - No dates → current source, paged via `page`/`all`.
/// - `end_date` before 2013-03-28 → archive only.
/// - `start_date` on or after 2013-03-28 → current only, paged via `page`/`all`.
/// - Range spans the cutoff (or one bound is absent while the other crosses it)
///   → both sources fetched in parallel and merged; `page`/`all` are ignored.
///
/// `limit` and `offset` are applied client-side after any merging and sorting.
#[derive(Debug, Clone, Default)]
pub struct SittingListOptions {
    pub start_date: Option<NaiveDate>,
    pub end_date: Option<NaiveDate>,
    pub house: Option<House>,
    /// Page number for current-source pagination (default: 1). Ignored for cross-source queries.
    pub page: u32,
    /// Fetch all pages at once from the current source. Ignored for cross-source queries.
    pub all: bool,
    /// Maximum results to return (applied after merging and sorting).
    pub limit: Option<usize>,
    /// Results to skip (applied after merging and sorting).
    pub offset: Option<usize>,
}

pub use crate::mzalendo::current::types::{
    Bill, BillDocument, BillDocumentKind, BillStage, BillStageKind, BillTrackerEntry,
    BillTrackerPage, MemberProfile, ParliamentaryActivity, StandingEnd, VoteRecord,
};
use crate::types::{
    Contribution, DataSource, HansardListing, HansardListingKind, HansardSection, HansardSitting,
    HansardSubsection, House,
};

impl From<crate::mzalendo::archive::types::HansardListing> for HansardListing {
    fn from(l: crate::mzalendo::archive::types::HansardListing) -> Self {
        Self {
            house: l.house,
            date: l.date,
            url: l.url,
            title: l.display_text,
            session_type: None,
            start_time: l.start_time,
            end_time: l.end_time,
            source: DataSource::MzalendoArchive,
            kind: HansardListingKind::Transcript,
        }
    }
}

impl From<crate::mzalendo::current::types::HansardListing> for HansardListing {
    fn from(l: crate::mzalendo::current::types::HansardListing) -> Self {
        Self {
            house: l.house,
            date: l.date,
            url: l.url,
            title: l.title,
            session_type: Some(l.session_type),
            start_time: None,
            end_time: None,
            source: DataSource::MzalendoCurrent,
            kind: match l.kind {
                crate::mzalendo::current::types::HansardListingKind::Transcript => {
                    HansardListingKind::Transcript
                }
                crate::mzalendo::current::types::HansardListingKind::ExternalPdf => {
                    HansardListingKind::ExternalPdf
                }
            },
        }
    }
}

impl HansardSitting {
    pub(crate) fn from_archive(
        sitting: crate::mzalendo::archive::types::HansardSitting,
        url: String,
    ) -> Self {
        Self {
            house: sitting.house,
            date: sitting.date,
            url,
            session_type: sitting.session_type,
            sections: sitting
                .sections
                .into_iter()
                .map(HansardSection::from)
                .collect(),
            source: DataSource::MzalendoArchive,
            day_of_week: None,
            start_time: sitting.start_time,
            end_time: sitting.end_time,
            parliament_number: Some(sitting.parliament_number),
            session_number: Some(sitting.session_number),
            speaker_in_chair: Some(sitting.speaker_in_chair),
            summary: None,
            sentiment: None,
            pdf_url: None,
        }
    }

    /// A sitting read from Parliament's own Hansard PDF.
    pub(crate) fn from_parliament_pdf(
        sitting: crate::mzalendo::current::types::HansardSitting,
        pdf_url: String,
    ) -> Self {
        let mut sitting = Self::from_current(sitting, pdf_url.clone());
        sitting.source = DataSource::Parliament;
        sitting.pdf_url = Some(pdf_url);
        sitting
    }

    pub(crate) fn from_current(
        sitting: crate::mzalendo::current::types::HansardSitting,
        url: String,
    ) -> Self {
        Self {
            house: sitting.house,
            date: sitting.date,
            url,
            session_type: sitting.session_type,
            sections: sitting
                .sections
                .into_iter()
                .map(HansardSection::from)
                .collect(),
            source: DataSource::MzalendoCurrent,
            day_of_week: Some(sitting.day_of_week),
            start_time: sitting.time,
            end_time: None,
            parliament_number: None,
            session_number: None,
            speaker_in_chair: None,
            summary: sitting.summary,
            sentiment: sitting.sentiment,
            pdf_url: sitting.pdf_url,
        }
    }
}

impl From<crate::mzalendo::archive::types::HansardSection> for HansardSection {
    fn from(s: crate::mzalendo::archive::types::HansardSection) -> Self {
        let section_type = match s.title {
            Some(title) => format!("{}: {}", s.section_type, title),
            None => s.section_type,
        };
        Self {
            section_type,
            subsections: vec![],
            contributions: s
                .contributions
                .into_iter()
                .map(Contribution::from)
                .collect(),
        }
    }
}

impl From<crate::mzalendo::current::types::HansardSection> for HansardSection {
    fn from(s: crate::mzalendo::current::types::HansardSection) -> Self {
        Self {
            section_type: s.section_type,
            subsections: s
                .subsections
                .into_iter()
                .map(HansardSubsection::from)
                .collect(),
            contributions: s
                .contributions
                .into_iter()
                .map(Contribution::from)
                .collect(),
        }
    }
}

impl From<crate::mzalendo::current::types::HansardSubsection> for HansardSubsection {
    fn from(s: crate::mzalendo::current::types::HansardSubsection) -> Self {
        Self {
            title: s.title,
            contributions: s
                .contributions
                .into_iter()
                .map(Contribution::from)
                .collect(),
        }
    }
}

impl From<crate::mzalendo::archive::types::Contribution> for Contribution {
    fn from(c: crate::mzalendo::archive::types::Contribution) -> Self {
        Self {
            speaker_name: c.speaker_name,
            speaker_role: c.speaker_role,
            speaker_url: c.speaker_url,
            content: c.content,
            procedural_notes: c.procedural_notes,
        }
    }
}

impl From<crate::mzalendo::current::types::Contribution> for Contribution {
    fn from(c: crate::mzalendo::current::types::Contribution) -> Self {
        Self {
            speaker_name: c.speaker_name,
            speaker_role: None,
            speaker_url: c.speaker_url,
            content: c.content,
            procedural_notes: c.procedural_notes,
        }
    }
}
