//! YouTube enrichment: confirms the stream Parliament's Hansard listing links
//! for a sitting, and stores its auto-generated transcript.
//!
//! The link itself comes from Parliament: `parliament-sources` stores the
//! listing's video on each sitting when the video's title names the sitting,
//! and keeps the listing's link in the source's metadata either way. The
//! youtube target picks up the links whose title was unclear and confirms
//! them by the stream's exact live-start time from its watch page, so a link
//! is never stored on a guess (#170). Transcripts are the auto-generated
//! caption tracks, fetched through yt-dlp (YouTube's timedtext endpoint is
//! pot-gated against scraping contexts).

pub mod align;
pub mod transcript;
pub mod watch;

use chrono::NaiveDate;

pub use align::SectionAnchor;
pub use transcript::TranscriptSegment;

/// A streamed sitting, as `sittings.house` and `sittings.session_type` store
/// it: what a stream's live-start time is checked against.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SittingKey {
    pub house: &'static str,
    pub date: NaiveDate,
    pub session_type: &'static str,
}

impl SittingKey {
    /// Build a key from stored `sittings` row values. `None` when the house
    /// or session type does not map onto a streamed sitting (archive-era
    /// rows, sessions without a morning/afternoon marker). A source label
    /// suffix ("Afternoon Sitting · Mzalendo") is tolerated — some stored
    /// rows predate the canonicalisation at the parser.
    pub fn from_row(house: &str, date: NaiveDate, session_type: &str) -> Option<Self> {
        let house = match house {
            "National Assembly" => "National Assembly",
            "Senate" => "Senate",
            "Joint Sitting" => "Joint Sitting",
            _ => return None,
        };
        let session_type = session_type.split('·').next().unwrap_or_default().trim();
        let session_type = match session_type {
            "Morning Sitting" => "Morning Sitting",
            "Afternoon Sitting" => "Afternoon Sitting",
            _ => return None,
        };
        Some(Self {
            house,
            date,
            session_type,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_come_from_stored_rows() {
        let date = NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
        assert_eq!(
            SittingKey::from_row("Senate", date, "Afternoon Sitting · Mzalendo"),
            Some(SittingKey {
                house: "Senate",
                date,
                session_type: "Afternoon Sitting"
            })
        );
        assert_eq!(
            SittingKey::from_row("Senate", date, "Evening Sitting"),
            None
        );
        assert_eq!(
            SittingKey::from_row("County Assembly", date, "Morning Sitting"),
            None
        );
    }
}
