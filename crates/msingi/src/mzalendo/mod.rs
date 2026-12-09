//! mzalendo.com, the Hansard and member data Mzalendo publishes.
//!
//! - `archive`: info.mzalendo.com, the old site, for sittings before
//!   2013-03-28.
//! - `current`: mzalendo.com, for sittings since, members, profiles and the
//!   bill tracker, with in-process PDF extraction.
//! - `unified`: the `MzalendoHansardScraper` facade that routes between the two and
//!   merges their results. It needs both sites, so it is only built when the
//!   `archive` and `current` features are both on.
//!
//! `MzalendoHansardScraper` implements the transcript trait; member lists, profiles
//! and the bill tracker are read through its own methods. It and its error are
//! re-exported here.

// The facade is the only caller of either half. With the other half off there
// is no facade, so the half's internals are compiled but not reachable yet;
// don't report them as dead code in that build.
#[cfg(feature = "archive")]
#[cfg_attr(not(all(feature = "archive", feature = "current")), allow(dead_code))]
pub(crate) mod archive;
#[cfg(feature = "current")]
#[cfg_attr(not(all(feature = "archive", feature = "current")), allow(dead_code))]
pub(crate) mod current;
#[cfg(all(feature = "archive", feature = "current"))]
pub mod unified;

#[cfg(all(feature = "archive", feature = "current"))]
pub use unified::{MzalendoHansardScraper, MzalendoScraperError};

#[cfg(all(feature = "archive", feature = "current"))]
mod facade {
    use async_trait::async_trait;

    use crate::source::{SourceError, TranscriptSource};

    #[async_trait]
    impl TranscriptSource for super::unified::MzalendoHansardScraper {
        async fn transcript(&self, url: &str) -> Result<crate::types::HansardSitting, SourceError> {
            Ok(self.get_sitting(url).await?)
        }
    }
}
