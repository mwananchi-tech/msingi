//! The base URLs of the sites msingi reads.
//!
//! They live outside the source modules because the shared [`crate::types::DataSource`]
//! names a site even when that source's feature is off.

pub(crate) const MZALENDO_ARCHIVE: &str = "https://info.mzalendo.com";
pub(crate) const MZALENDO_CURRENT: &str = "https://mzalendo.com";
pub(crate) const PARLIAMENT: &str = "https://www.parliament.go.ke";
