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
