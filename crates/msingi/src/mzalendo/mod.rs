//! mzalendo.com, the Hansard and member data Mzalendo publishes.
//!
//! - `archive`: info.mzalendo.com, the old site, for sittings before
//!   2013-03-28.
//! - `current`: mzalendo.com, for sittings since, members, profiles and the
//!   bill tracker, with in-process PDF extraction.
//! - `unified`: the `HansardScraper` facade that routes between the two and
//!   merges their results. It also fronts Parliament's own sites
//!   (`crate::parliament`).

pub(crate) mod archive;
pub(crate) mod current;
pub mod unified;
