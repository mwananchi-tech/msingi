use std::{fmt::Display, str::FromStr};

use chrono::{NaiveDate, NaiveTime};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, thiserror::Error)]
#[error("Invalid house '{0}'. Accepted values: 'senate', 'national_assembly', 'na'")]
pub struct HouseParseError(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
#[ts(rename_all = "snake_case")]
pub enum House {
    Senate,
    NationalAssembly,
}

impl House {
    pub fn slug(&self) -> &'static str {
        match self {
            House::Senate => "senate",
            House::NationalAssembly => "national-assembly",
        }
    }
}

impl FromStr for House {
    type Err = HouseParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "senate" => Ok(House::Senate),
            "national_assembly" | "na" => Ok(House::NationalAssembly),
            _ => Err(HouseParseError(s.to_string())),
        }
    }
}

impl Display for House {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            House::Senate => write!(f, "Senate"),
            House::NationalAssembly => write!(f, "National Assembly"),
        }
    }
}

// Shared shapes every source produces: a sitting's transcript and listing,
// and a member. Each source converts its own pages into these, so ingest
// code and the source traits never name a source's module.

/// Where a sitting's transcript was read from. Serialized as the site's base URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataSource {
    /// mzalendo's old site, info.mzalendo.com, for sittings before
    /// 2013-03-28.
    MzalendoArchive,
    /// mzalendo's current site, mzalendo.com.
    MzalendoCurrent,
    /// Parliament's own Hansard PDF on parliament.go.ke.
    Parliament,
}

impl Display for DataSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DataSource::MzalendoArchive => write!(f, "{}", crate::mzalendo::archive::BASE_URL),
            DataSource::MzalendoCurrent => write!(f, "{}", crate::mzalendo::current::BASE_URL),
            DataSource::Parliament => write!(f, "{}", crate::parliament::BASE_URL),
        }
    }
}

impl Serialize for DataSource {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> serde::Deserialize<'de> for DataSource {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        match s.as_str() {
            "archive" | "https://info.mzalendo.com" => Ok(DataSource::MzalendoArchive),
            "current" | "https://mzalendo.com" => Ok(DataSource::MzalendoCurrent),
            "parliament" | "https://www.parliament.go.ke" => Ok(DataSource::Parliament),
            other => Err(serde::de::Error::unknown_variant(
                other,
                &[
                    "archive",
                    "current",
                    "parliament",
                    "https://info.mzalendo.com",
                    "https://mzalendo.com",
                    "https://www.parliament.go.ke",
                ],
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HansardListing {
    pub house: House,
    pub date: NaiveDate,
    pub url: String,
    pub title: String,
    pub session_type: Option<String>,
    pub start_time: Option<NaiveTime>,
    pub end_time: Option<NaiveTime>,
    pub source: DataSource,
    pub kind: HansardListingKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HansardListingKind {
    Transcript,
    ExternalPdf,
}

/// The shape Bunge Hub consumes: sittings.raw_json, serialised by serde
/// (snake_case keys) and deep-transformed to camelCase by the app's
/// postgres.js `transform: postgres.camel` when read. The generated
/// bindings are the camelCase form the app code operates on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[ts(rename_all = "camelCase")]
pub struct HansardSitting {
    pub house: House,
    pub date: NaiveDate,
    pub url: String,
    pub session_type: String,
    pub sections: Vec<HansardSection>,
    /// Serialises as the source's base URL; not worth a TypeScript union.
    #[ts(type = "string")]
    pub source: DataSource,
    pub day_of_week: Option<String>,
    pub start_time: Option<NaiveTime>,
    pub end_time: Option<NaiveTime>,
    pub parliament_number: Option<String>,
    pub session_number: Option<String>,
    pub speaker_in_chair: Option<String>,
    pub summary: Option<String>,
    pub sentiment: Option<String>,
    pub pdf_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[ts(rename_all = "camelCase")]
pub struct HansardSection {
    pub section_type: String,
    pub subsections: Vec<HansardSubsection>,
    pub contributions: Vec<Contribution>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[ts(rename_all = "camelCase")]
pub struct HansardSubsection {
    pub title: String,
    pub contributions: Vec<Contribution>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[ts(rename_all = "camelCase")]
pub struct Contribution {
    pub speaker_name: String,
    pub speaker_role: Option<String>,
    pub speaker_url: Option<String>,
    pub content: String,
    pub procedural_notes: Vec<String>,
}

/// A member of a House as a members list gives them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub name: String,
    pub url: String,
    pub house: House,
    pub role: Option<String>,
    pub constituency: Option<String>,
}
