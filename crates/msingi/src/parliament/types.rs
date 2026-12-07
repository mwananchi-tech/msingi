use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::types::House;

/// One Hansard PDF on a parliament.go.ke listing.
///
/// The date and session come from the PDF's file name, which Parliament's
/// staff type by hand. Treat them as a hint: the PDF's cover page is the
/// authority on which sitting it records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ParliamentHansardListing {
    pub house: House,
    /// The parliament whose listing it came from, such as `13th-parliament`.
    pub parliament: String,
    pub date: NaiveDate,
    /// "Morning Sitting", "Afternoon Sitting" or "Evening Sitting", when the
    /// file name says which.
    pub session_type: Option<String>,
    pub pdf_url: String,
    /// The PDF's file name, decoded and without `.pdf`.
    pub file_name: String,
    /// The sitting's video, when the listing links one.
    pub youtube_url: Option<String>,
}

/// Why a listing row did not become a [`ParliamentHansardListing`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkippedHansardReason {
    /// An order paper or other document that is not a Hansard.
    NotHansard,
    /// No sitting date could be read from the file name.
    Undated,
    /// A re-upload of a file already listed, such as `..._1.pdf`.
    Duplicate,
    /// A repository record with no PDF attached.
    NoPdf,
}

/// A listing row that was left out, kept so callers can report it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct SkippedHansardRow {
    pub pdf_url: String,
    pub file_name: String,
    pub reason: SkippedHansardReason,
}

/// Everything one House lists for one parliament.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ParliamentHansardCrawl {
    /// Newest first, in the listing's order.
    pub listings: Vec<ParliamentHansardListing>,
    pub skipped: Vec<SkippedHansardRow>,
}

/// A committee on a House's committee menu on parliament.go.ke.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ParliamentCommittee {
    pub house: House,
    /// The Parliament the committee sits in, such as `13th-parliament`.
    /// Parliament's site shows only the sitting Parliament's committees.
    pub parliament: String,
    /// The name the menu gives, such as "Health" or "Public Accounts
    /// Committee".
    pub name: String,
    /// The menu group it sits under, such as "Departmental Committees" or
    /// "Standing Committees".
    pub category: Option<String>,
    /// The committee's page.
    pub url: String,
    /// The page's Drupal node, such as `node/10155`. It stays the same when
    /// the page's path changes, so it identifies the committee.
    pub node: Option<String>,
}

/// A member's place on a committee.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommitteeRole {
    Chairperson,
    ViceChairperson,
    Member,
}

impl CommitteeRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chairperson => "chairperson",
            Self::ViceChairperson => "vice_chairperson",
            Self::Member => "member",
        }
    }
}

/// A member as a committee page lists them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct CommitteeMember {
    /// The name as printed: "HON. NYIKAL WAMBURA JAMES", "Hon. Owino,
    /// Martin Peters", "Sen. Olekina Ledama".
    pub name: String,
    pub role: CommitteeRole,
    /// The member's page on parliament.go.ke, when the name links one.
    pub profile_url: Option<String>,
}

/// A report a committee page links.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct CommitteeReport {
    /// The link's text. Parliament cuts long titles at about 128
    /// characters; `file_name` then has the rest.
    pub title: String,
    pub url: String,
    /// The file's name, decoded and without its extension.
    pub file_name: Option<String>,
    /// The month the file was uploaded, from its `/files/YYYY-MM/` folder,
    /// as the first of that month.
    pub uploaded: Option<NaiveDate>,
}

/// One committee's page: who sits on it and what it has reported.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct CommitteeDetail {
    pub committee: ParliamentCommittee,
    pub members: Vec<CommitteeMember>,
    pub reports: Vec<CommitteeReport>,
}
