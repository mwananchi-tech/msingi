//! Matching Parliament's Hansard PDFs to the sittings already held.
//!
//! A PDF listed on parliament.go.ke for a sitting we hold must attach to that
//! sitting as another source, never become a second sitting (architecture
//! invariant 2). The listing gives a date and, usually, a session from the
//! file name; when a day has several sittings and the file name names no
//! session, the PDF's first page says when the House met.
//!
//! Nothing here guesses. A PDF whose sitting cannot be told apart is
//! reported, not attached.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;
use std::time::Duration;

use chrono::{NaiveDate, NaiveTime};
use msingi::dates::month_number;
use msingi::source::HansardPdfSource;
use msingi::{House, ParliamentHansardListing, SkippedHansardRow};
use regex::Regex;
use serde::Serialize;
use uuid::Uuid;

use crate::Result;
use crate::postgres::PostgresStore;
use crate::store::{IngestionRunCompletion, IngestionRunStatus, SittingSourceIdentity};

/// The `data_sources` key Parliament's PDFs are recorded under.
pub const PARLIAMENT_SOURCE_KEY: &str = "parliament-go-ke";

/// How far either side of a Parliament date to look for a sitting that
/// mzalendo may have dated differently.
const NEARBY_DAYS: i64 = 3;

/// A sitting already held, as the matcher sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldSitting {
    pub id: Uuid,
    pub house: House,
    pub date: NaiveDate,
    /// "Morning Sitting", "Afternoon Sitting" or "Evening Sitting"; `None`
    /// when the source gave no session.
    pub session_type: Option<String>,
    pub pdf_url: Option<String>,
    pub youtube_url: Option<String>,
    /// When the transcript says the House met, if it says.
    pub start_time: Option<NaiveTime>,
    /// The day the transcript itself records. mzalendo now and then files a
    /// sitting under the next day.
    pub recorded_date: Option<NaiveDate>,
}

/// What the session of a listed PDF is known from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionSource {
    FileName,
    Cover,
}

/// Why a PDF was attached to a sitting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchBasis {
    /// The sitting was already transcribed from this very PDF.
    SamePdf,
    /// The only sitting that day with the session the file name gives.
    FileNameSession,
    /// The only sitting that day with the session the PDF's first page gives.
    CoverSession,
    /// The only sitting held that day, with no session to contradict it.
    OnlySitting,
    /// Several held sittings had the PDF's session, and Parliament lists
    /// only this PDF for it: they were copies or fragments of one sitting,
    /// folded into one before attaching (`--fold-copies`, #202).
    FoldedCopies,
}

impl MatchBasis {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SamePdf => "same_pdf",
            Self::FileNameSession => "file_name_session",
            Self::CoverSession => "cover_session",
            Self::OnlySitting => "only_sitting",
            Self::FoldedCopies => "folded_copies",
        }
    }
}

/// The result of matching one listed PDF.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchOutcome {
    Matched {
        sitting_id: Uuid,
        basis: MatchBasis,
    },
    /// Several sittings that day and no session yet: read the PDF's cover.
    NeedsCover,
    /// More than one sitting fits.
    Ambiguous {
        sitting_ids: Vec<Uuid>,
    },
    /// Sittings are held that day, but none has the PDF's session.
    SessionConflict {
        held: Vec<Option<String>>,
    },
    /// No sitting is held that day.
    Unmatched,
}

/// Match a listed PDF against the sittings held on its house and date.
///
/// `sittings_that_day` must hold only sittings of the PDF's house on the
/// PDF's date.
pub fn match_listing(
    pdf_url: &str,
    session: Option<(&str, SessionSource)>,
    sittings_that_day: &[&HeldSitting],
) -> MatchOutcome {
    let same_pdf: Vec<Uuid> = sittings_that_day
        .iter()
        .filter(|s| {
            s.pdf_url
                .as_deref()
                .is_some_and(|url| same_document(url, pdf_url))
        })
        .map(|s| s.id)
        .collect();
    match same_pdf.as_slice() {
        [id] => {
            return MatchOutcome::Matched {
                sitting_id: *id,
                basis: MatchBasis::SamePdf,
            };
        }
        [] => {}
        _ => {
            return MatchOutcome::Ambiguous {
                sitting_ids: same_pdf,
            };
        }
    }

    match sittings_that_day {
        [] => return MatchOutcome::Unmatched,
        [only] if only.session_type.is_none() => {
            return MatchOutcome::Matched {
                sitting_id: only.id,
                basis: MatchBasis::OnlySitting,
            };
        }
        _ => {}
    }

    let Some((session, from)) = session else {
        return match sittings_that_day {
            [only] => MatchOutcome::Matched {
                sitting_id: only.id,
                basis: MatchBasis::OnlySitting,
            },
            _ => MatchOutcome::NeedsCover,
        };
    };

    let same_session: Vec<Uuid> = sittings_that_day
        .iter()
        .filter(|s| s.session_type.as_deref() == Some(session))
        .map(|s| s.id)
        .collect();
    match same_session.as_slice() {
        [id] => MatchOutcome::Matched {
            sitting_id: *id,
            basis: match from {
                SessionSource::FileName => MatchBasis::FileNameSession,
                SessionSource::Cover => MatchBasis::CoverSession,
            },
        },
        [] => MatchOutcome::SessionConflict {
            held: sittings_that_day
                .iter()
                .map(|s| s.session_type.clone())
                .collect(),
        },
        _ => MatchOutcome::Ambiguous {
            sitting_ids: same_session,
        },
    }
}

/// Whether `listing` is the only PDF Parliament lists for its House and day
/// with `session`, counting PDFs whose file name gives no session as
/// possibly that session. Only then are several held sittings with that
/// session copies of the one sitting it records: a day with a special
/// sitting lists two PDFs.
fn sole_listing(
    listings: &[ParliamentHansardListing],
    listing: &ParliamentHansardListing,
    session: &str,
) -> bool {
    listings
        .iter()
        .filter(|other| other.house == listing.house && other.date == listing.date)
        .filter(|other| other.session_type.as_deref().is_none_or(|s| s == session))
        .count()
        == 1
}

/// Whether every one of `copies` says it met in `session` on `date`. A label
/// alone is not enough: mzalendo labels the National Assembly's 9.30 a.m.
/// sittings "Afternoon Sitting", and folding on that label would fold the
/// morning into the afternoon. It also files a sitting under the next day
/// now and then (31 July 2024's afternoon under 1 August). A sitting with no
/// start time, one too early to be real, or one recording another day keeps
/// the group apart.
fn all_met_in(copies: &[&HeldSitting], session: &str, date: NaiveDate) -> bool {
    copies.iter().all(|copy| {
        copy.recorded_date == Some(date)
            && copy.start_time.is_some_and(|time| {
                time >= crate::sessions::EARLIEST_SITTING
                    && session_from_start_time(time) == session
            })
    })
}

/// The session a sitting that met at `time` is filed under.
pub fn session_from_start_time(time: NaiveTime) -> &'static str {
    msingi::hansard_pdf::session_from_start_time(time)
}

/// A held session in canonical form. Sources label sessions loosely
/// ("Afternoon Sitting · Mzalendo", "Sitting"); a label naming no part of
/// the day reads as no session.
pub fn known_session(session_type: Option<&str>) -> Option<String> {
    let session = session_type?.to_lowercase();
    let canonical = if session.contains("morning") {
        "Morning Sitting"
    } else if session.contains("afternoon") {
        "Afternoon Sitting"
    } else if session.contains("evening") {
        "Evening Sitting"
    } else {
        return None;
    };
    Some(canonical.to_owned())
}

/// Dates within a few days of `date` on which `house` has a sitting that
/// Parliament's listing does not date. Mzalendo and Parliament sometimes
/// date the same sitting differently; these are the candidates.
pub fn nearby_unlisted_dates(
    house: House,
    date: NaiveDate,
    held: &[HeldSitting],
    listed_days: &HashSet<(House, NaiveDate)>,
) -> Vec<NaiveDate> {
    let mut dates: Vec<NaiveDate> = held
        .iter()
        .filter(|s| s.house == house && s.date != date)
        .filter(|s| (s.date - date).num_days().abs() <= NEARBY_DAYS)
        .filter(|s| !listed_days.contains(&(s.house, s.date)))
        .map(|s| s.date)
        .collect();
    dates.sort();
    dates.dedup();
    dates
}

/// The video a YouTube link points to, in any of the forms Parliament's
/// listing uses: `youtu.be/ID`, `youtube.com/watch?v=ID` (with other
/// parameters in any order), `/live/ID` and `/embed/ID`.
pub fn youtube_video_id(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url.trim()).ok()?;
    let host = parsed
        .host_str()?
        .trim_start_matches("www.")
        .trim_start_matches("m.");
    let candidate = match host {
        "youtu.be" => parsed.path_segments()?.next()?.to_owned(),
        "youtube.com" => {
            let mut segments = parsed.path_segments()?;
            match segments.next()? {
                "watch" => parsed
                    .query_pairs()
                    .find(|(key, _)| key == "v")
                    .map(|(_, value)| value.into_owned())?,
                "live" | "embed" | "shorts" => segments.next()?.to_owned(),
                _ => return None,
            }
        }
        _ => return None,
    };
    let valid = candidate.len() == 11
        && candidate
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    valid.then_some(candidate)
}

/// A YouTube link in the form `sittings.youtube_url` stores.
pub fn canonical_youtube_url(url: &str) -> Option<String> {
    youtube_video_id(url).map(|id| format!("https://www.youtube.com/watch?v={id}"))
}

/// What a video's title says about the sitting it records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoTitle {
    /// The title names this sitting's House and date.
    Names,
    /// The title names another House or date.
    NamesAnother,
    /// The title names no sitting the matcher can read.
    Unclear,
}

/// Check a video title against a sitting: which House it names, and the
/// first date in it, in either order ("NOVEMBER 05, 2026", "3rd NOVEMBER
/// 2026", "Wednesday 18th February 2026"). Weekdays and sessions are left
/// out: the channel's titles drop them as often as not.
///
/// A joint sitting's video is titled for the occasion as often as for a
/// House: "JOINT SITTING OF THE PARLIAMENT OF KENYA", "STATE OF THE NATION
/// ADDRESS", or a House's proceedings with "JOINT SITTING" added. Its date
/// alone confirms it, whichever House the title names, if any.
pub fn title_names_sitting(title: &str, house: House, date: NaiveDate) -> VideoTitle {
    static MONTH_DAY_YEAR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\b(January|February|March|April|May|June|July|August|September|October|November|December)[\s,.]+(\d{1,2})(?:st|nd|rd|th)?[\s,.]+(\d{4})(?:\D|$)",
        )
        .expect("invalid month-day-year regex")
    });
    static DAY_MONTH_YEAR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\b(\d{1,2})(?:st|nd|rd|th)?[\s,.]+(January|February|March|April|May|June|July|August|September|October|November|December)[\s,.]+(\d{4})(?:\D|$)",
        )
        .expect("invalid day-month-year regex")
    });
    let upper = title.to_uppercase();
    let named_house = if upper.contains("NATIONAL ASSEMBLY") {
        Some(House::NationalAssembly)
    } else if upper.contains("SENATE") {
        Some(House::Senate)
    } else {
        None
    };
    if named_house.is_none() && house != House::Joint {
        return VideoTitle::Unclear;
    }
    let month_day = MONTH_DAY_YEAR.captures(title).and_then(|c| {
        let at = c.get(0)?.start();
        let date =
            NaiveDate::from_ymd_opt(c[3].parse().ok()?, month_number(&c[1])?, c[2].parse().ok()?)?;
        Some((at, date))
    });
    let day_month = DAY_MONTH_YEAR.captures(title).and_then(|c| {
        let at = c.get(0)?.start();
        let date =
            NaiveDate::from_ymd_opt(c[3].parse().ok()?, month_number(&c[2])?, c[1].parse().ok()?)?;
        Some((at, date))
    });
    let Some((_, named_date)) = [month_day, day_month].into_iter().flatten().min() else {
        return VideoTitle::Unclear;
    };
    let house_matches = house == House::Joint || named_house == Some(house);
    if house_matches && named_date == date {
        VideoTitle::Names
    } else {
        VideoTitle::NamesAnother
    }
}

/// A video's title from YouTube's oEmbed endpoint, which answers without
/// the bot checks that stop the channel scrape. `None` when unavailable.
async fn videos_title(watch_url: &str) -> Option<String> {
    static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .user_agent(concat!("msingi/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("valid oEmbed client")
    });
    #[derive(serde::Deserialize)]
    struct OEmbed {
        title: String,
    }
    tokio::time::sleep(OEMBED_INTERVAL).await;
    let endpoint = url::Url::parse_with_params(
        "https://www.youtube.com/oembed",
        &[("format", "json"), ("url", watch_url)],
    )
    .ok()?;
    let response = CLIENT
        .get(endpoint)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    response.json::<OEmbed>().await.ok().map(|o| o.title)
}

/// Whether two URLs name the same PDF, ignoring scheme, `www.` and case.
fn same_document(a: &str, b: &str) -> bool {
    fn key(url: &str) -> Option<(String, String)> {
        let parsed = url::Url::parse(url).ok()?;
        let host = parsed.host_str()?.trim_start_matches("www.").to_lowercase();
        Some((host, parsed.path().to_lowercase()))
    }
    matches!((key(a), key(b)), (Some(a), Some(b)) if a == b)
}

/// Pause between PDF cover downloads, so they reach Parliament's site at
/// most once a second.
const COVER_INTERVAL: Duration = Duration::from_secs(1);

/// Pause before each oEmbed title lookup.
const OEMBED_INTERVAL: Duration = Duration::from_millis(250);

/// One listed PDF in a [`ParliamentSourcesReport`].
#[derive(Debug, Clone, Serialize)]
pub struct ReportRow {
    pub house: House,
    pub date: NaiveDate,
    pub session_type: Option<String>,
    pub file_name: String,
    pub pdf_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// For an unmatched PDF: nearby dates with a held sitting that
    /// Parliament's listing does not date.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub nearby_held_dates: Vec<NaiveDate>,
}

impl ReportRow {
    fn new(listing: &ParliamentHansardListing) -> Self {
        Self {
            house: listing.house,
            date: listing.date,
            session_type: listing.session_type.clone(),
            file_name: listing.file_name.clone(),
            pdf_url: listing.pdf_url.clone(),
            detail: None,
            nearby_held_dates: Vec::new(),
        }
    }

    fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

/// What [`attach_parliament_pdfs`] did, and everything it left alone.
#[derive(Debug, Default, Serialize)]
pub struct ParliamentSourcesReport {
    pub parliament: String,
    pub dry_run: bool,
    /// Rows on the listings, including those skipped before matching.
    pub listed: u64,
    /// PDFs attached on this run, by why they matched.
    pub attached: BTreeMap<&'static str, u64>,
    /// PDFs attached on an earlier run.
    pub already_attached: u64,
    pub unmatched: Vec<ReportRow>,
    pub ambiguous: Vec<ReportRow>,
    /// Ambiguous PDFs whose sittings were folded into one and the PDF
    /// attached to it (`--fold-copies`). A dry run lists them unfolded.
    pub folded: Vec<ReportRow>,
    pub session_conflicts: Vec<ReportRow>,
    pub cover_errors: Vec<ReportRow>,
    /// PDFs that matched a sitting but could not be attached because the
    /// write failed (a dropped pooled connection, say). A rerun attaches
    /// them; one failure no longer stops the rest.
    pub store_errors: Vec<ReportRow>,
    /// Listed videos that were confirmed but could not be written.
    pub video_errors: Vec<ReportRow>,
    /// PDFs whose first page dates the sitting differently from the file
    /// name. The first page's date was used.
    pub cover_dates_differ: Vec<ReportRow>,
    pub skipped_rows: Vec<SkippedHansardRow>,
    /// Days with a held sitting that Parliament's listing does not date.
    pub only_held_days: Vec<(House, NaiveDate)>,
    /// Sittings given the video Parliament's listing links, having none.
    pub videos_set: u64,
    /// Sittings whose video already was the one the listing links.
    pub videos_already: u64,
    /// Sittings whose video differs from the one the listing links. The
    /// held video is kept: its transcript and timestamps belong to it.
    pub videos_differ: Vec<ReportRow>,
    /// Listed videos left unset because their YouTube title names another
    /// sitting, or could not be read. The listing links the wrong day's
    /// video now and then.
    pub videos_unconfirmed: Vec<ReportRow>,
}

impl ParliamentSourcesReport {
    pub fn attached_total(&self) -> u64 {
        self.attached.values().sum()
    }

    /// The run's accounting. Every listed row is one outcome: attached
    /// (now or before), failed (its cover could not be read) or skipped.
    pub fn completion(&self) -> IngestionRunCompletion {
        let succeeded = self.attached_total() + self.already_attached;
        let failed = (self.cover_errors.len() + self.store_errors.len()) as u64;
        let skipped = self.listed - succeeded - failed;
        let left_out = self.unmatched.len()
            + self.ambiguous.len()
            + self.session_conflicts.len()
            + self.cover_errors.len()
            + self.store_errors.len();
        let status = if left_out == 0 && self.video_errors.is_empty() {
            IngestionRunStatus::Succeeded
        } else {
            IngestionRunStatus::Partial
        };
        IngestionRunCompletion {
            status,
            discovered: self.listed,
            processed: self.listed,
            succeeded,
            skipped,
            failed,
            error_message: (left_out > 0 || !self.video_errors.is_empty()).then(|| {
                format!(
                    "{left_out} Parliament PDF(s) were not attached to a sitting, {} video(s) not written",
                    self.video_errors.len()
                )
            }),
            error_metadata: if left_out > 0 || !self.video_errors.is_empty() {
                serde_json::json!({
                    "unmatched": self.unmatched,
                    "ambiguous": self.ambiguous,
                    "session_conflicts": self.session_conflicts,
                    "cover_errors": self.cover_errors,
                    "store_errors": self.store_errors,
                    "video_errors": self.video_errors,
                    "cover_dates_differ": self.cover_dates_differ,
                    "videos_differ": self.videos_differ,
                    "videos_unconfirmed": self.videos_unconfirmed,
                })
            } else {
                serde_json::json!({})
            },
        }
    }
}

/// Crawl Parliament's Hansard listings for `houses` in `parliament` and
/// attach each PDF to the sitting it records. A dry run reports the same
/// outcomes without attaching anything.
pub async fn attach_parliament_pdfs<S: HansardPdfSource + ?Sized>(
    scraper: &S,
    store: &PostgresStore,
    parliament: &str,
    houses: &[House],
    dry_run: bool,
    fold_copies: bool,
) -> Result<ParliamentSourcesReport> {
    let held = store.held_sittings(parliament).await?;
    let mut attached_before = store.parliament_pdf_sittings().await?;
    let mut by_day: HashMap<(House, NaiveDate), Vec<&HeldSitting>> = HashMap::new();
    for sitting in &held {
        // Each House lists a joint sitting of both on its own listing, and a
        // joint cover names neither: a joint sitting is a candidate under
        // either House, and under Joint.
        let houses: &[House] = if sitting.house == House::Joint {
            &[House::Joint, House::NationalAssembly, House::Senate]
        } else {
            std::slice::from_ref(&sitting.house)
        };
        for house in houses {
            by_day
                .entry((*house, sitting.date))
                .or_default()
                .push(sitting);
        }
    }

    let mut videos: HashMap<Uuid, Option<String>> =
        held.iter().map(|s| (s.id, s.youtube_url.clone())).collect();
    let sitting_days: HashMap<Uuid, (House, NaiveDate)> =
        held.iter().map(|s| (s.id, (s.house, s.date))).collect();

    let mut report = ParliamentSourcesReport {
        parliament: parliament.to_owned(),
        dry_run,
        ..Default::default()
    };
    let mut listings = Vec::new();
    for &house in houses {
        let crawl = scraper.hansard_pdfs(house, parliament).await?;
        log::info!(
            "parliament-sources: {house}: {} PDF(s) listed, {} row(s) skipped",
            crawl.listings.len(),
            crawl.skipped.len()
        );
        report.listed += (crawl.listings.len() + crawl.skipped.len()) as u64;
        report.skipped_rows.extend(crawl.skipped);
        listings.extend(crawl.listings);
    }
    let listed_days: HashSet<(House, NaiveDate)> =
        listings.iter().map(|l| (l.house, l.date)).collect();

    let mut covers_read = 0u32;
    let mut folded_away: HashSet<Uuid> = HashSet::new();
    for listing in &listings {
        let identity = SittingSourceIdentity::parliament_pdf(&listing.pdf_url);
        if let Some(&sitting_id) = identity
            .external_key
            .as_ref()
            .and_then(|key| attached_before.get(key))
        {
            report.already_attached += 1;
            record_video(
                store,
                &sitting_days,
                &mut videos,
                &mut report,
                sitting_id,
                listing,
                dry_run,
            )
            .await;
            continue;
        }

        let day = |house: House, date| -> Vec<&HeldSitting> {
            // A joint cover could be any sitting held that day until its
            // copies are merged into one joint sitting: look at every House,
            // so several copies come out ambiguous rather than unmatched.
            let houses: &[House] = if house == House::Joint {
                &[House::Joint, House::NationalAssembly, House::Senate]
            } else {
                std::slice::from_ref(&house)
            };
            let mut found: Vec<&HeldSitting> = Vec::new();
            for house in houses {
                for sitting in by_day.get(&(*house, date)).into_iter().flatten() {
                    if !folded_away.contains(&sitting.id)
                        && !found.iter().any(|seen| seen.id == sitting.id)
                    {
                        found.push(sitting);
                    }
                }
            }
            found
        };
        let session = listing
            .session_type
            .as_deref()
            .map(|s| (s, SessionSource::FileName));
        let mut outcome =
            match_listing(&listing.pdf_url, session, &day(listing.house, listing.date));
        let mut matched_session = listing.session_type.clone();
        let mut cover_date = None;
        // A file name's session that no held sitting has may be the file
        // name's mistake: the first page says when the House really met.
        let file_name_conflict = matches!(outcome, MatchOutcome::SessionConflict { .. });
        if outcome == MatchOutcome::NeedsCover || file_name_conflict {
            if covers_read > 0 {
                tokio::time::sleep(COVER_INTERVAL).await;
            }
            covers_read += 1;
            let cover = match scraper.pdf_cover(&listing.pdf_url).await {
                Ok(cover) => cover,
                Err(error) => {
                    log::warn!("parliament-sources: {}: {error}", listing.file_name);
                    report
                        .cover_errors
                        .push(ReportRow::new(listing).with_detail(error.to_string()));
                    continue;
                }
            };
            if cover.date != listing.date
                || (cover.house != listing.house && cover.house != House::Joint)
            {
                report.cover_dates_differ.push(
                    ReportRow::new(listing)
                        .with_detail(format!("first page: {} {}", cover.house, cover.date)),
                );
                cover_date = Some(cover.date);
            }
            let session = cover.start_time.map(session_from_start_time);
            matched_session = session.map(str::to_owned);
            if file_name_conflict && session.is_none() {
                // Nothing new to go on; keep the conflict.
            } else {
                outcome = match match_listing(
                    &listing.pdf_url,
                    session.map(|s| (s, SessionSource::Cover)),
                    &day(cover.house, cover.date),
                ) {
                    MatchOutcome::NeedsCover => MatchOutcome::Ambiguous {
                        sitting_ids: day(cover.house, cover.date).iter().map(|s| s.id).collect(),
                    },
                    other => other,
                };
            }
        }

        if fold_copies
            && let MatchOutcome::Ambiguous { sitting_ids } = &outcome
            && let Some(session) = matched_session.as_deref()
            && sole_listing(&listings, listing, session)
            && let copies = day(listing.house, listing.date)
                .into_iter()
                .filter(|s| sitting_ids.contains(&s.id))
                .collect::<Vec<_>>()
            && all_met_in(&copies, session, listing.date)
        {
            let mut copies = copies;
            // Keep the copy with a video: its captions and timestamps are
            // tied to its sections. The transcript is Parliament's either way.
            copies.sort_by_key(|s| (s.youtube_url.is_none(), s.id));
            let survivor = copies[0].id;
            let duplicates: Vec<Uuid> = copies[1..].iter().map(|s| s.id).collect();
            let row = ReportRow::new(listing).with_detail(format!(
                "{survivor} keeps, folds in {}",
                duplicates
                    .iter()
                    .map(Uuid::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            if dry_run {
                report.folded.push(row);
                report.ambiguous.push(
                    ReportRow::new(listing)
                        .with_detail(format!("{} sittings fit", sitting_ids.len())),
                );
                continue;
            }
            if let Err(error) = store.fold_sittings_into(survivor, &duplicates).await {
                log::warn!(
                    "parliament-sources: could not fold the copies for {}: {error}",
                    listing.file_name
                );
                report
                    .store_errors
                    .push(ReportRow::new(listing).with_detail(error.to_string()));
                continue;
            }
            folded_away.extend(duplicates.iter().copied());
            report.folded.push(row);
            outcome = MatchOutcome::Matched {
                sitting_id: survivor,
                basis: MatchBasis::FoldedCopies,
            };
        }

        match outcome {
            MatchOutcome::Matched { sitting_id, basis } => {
                if !dry_run {
                    let metadata = serde_json::json!({
                        "file_name": listing.file_name,
                        "listing_date": listing.date,
                        "listing_session_type": listing.session_type,
                        "cover_date": cover_date,
                        "youtube_url": listing.youtube_url,
                        "match": basis.as_str(),
                    });
                    if let Err(error) = store
                        .attach_parliament_pdf(sitting_id, &listing.pdf_url, &metadata)
                        .await
                    {
                        log::warn!(
                            "parliament-sources: could not attach {}: {error}",
                            listing.file_name
                        );
                        report
                            .store_errors
                            .push(ReportRow::new(listing).with_detail(error.to_string()));
                        continue;
                    }
                }
                if let Some(key) = identity.external_key {
                    attached_before.insert(key, sitting_id);
                }
                *report.attached.entry(basis.as_str()).or_default() += 1;
                record_video(
                    store,
                    &sitting_days,
                    &mut videos,
                    &mut report,
                    sitting_id,
                    listing,
                    dry_run,
                )
                .await;
            }
            MatchOutcome::Unmatched => {
                let mut row = ReportRow::new(listing);
                row.nearby_held_dates =
                    nearby_unlisted_dates(listing.house, listing.date, &held, &listed_days);
                report.unmatched.push(row);
            }
            MatchOutcome::Ambiguous { sitting_ids } => report.ambiguous.push(
                ReportRow::new(listing).with_detail(format!("{} sittings fit", sitting_ids.len())),
            ),
            MatchOutcome::SessionConflict { held } => {
                let held: Vec<&str> = held
                    .iter()
                    .map(|s| s.as_deref().unwrap_or("no session"))
                    .collect();
                report.session_conflicts.push(
                    ReportRow::new(listing).with_detail(format!("held: {}", held.join(", "))),
                );
            }
            MatchOutcome::NeedsCover => unreachable!("cover outcomes are resolved above"),
        }
    }

    let mut only_held: Vec<(House, NaiveDate)> = held
        .iter()
        .filter(|s| houses.contains(&s.house))
        .map(|s| (s.house, s.date))
        .filter(|day| !listed_days.contains(day))
        .collect();
    only_held.sort_by_key(|(house, date)| (*date, house.to_string()));
    only_held.dedup();
    report.only_held_days = only_held;
    Ok(report)
}

/// Give a matched sitting the video Parliament's listing links, unless it
/// already has one. A different held video is reported, not replaced.
async fn record_video(
    store: &PostgresStore,
    sitting_days: &HashMap<Uuid, (House, NaiveDate)>,
    videos: &mut HashMap<Uuid, Option<String>>,
    report: &mut ParliamentSourcesReport,
    sitting_id: Uuid,
    listing: &ParliamentHansardListing,
    dry_run: bool,
) {
    let Some(listed) = listing
        .youtube_url
        .as_deref()
        .and_then(canonical_youtube_url)
    else {
        return;
    };
    let Some((house, date)) = sitting_days.get(&sitting_id).copied() else {
        return;
    };
    let Some(held) = videos.get_mut(&sitting_id) else {
        return;
    };
    match held {
        None => {
            let title = videos_title(&listed).await;
            match title
                .as_deref()
                .map(|t| title_names_sitting(t, house, date))
            {
                Some(VideoTitle::Names) => {
                    if !dry_run
                        && let Err(error) = store.set_sitting_youtube_url(sitting_id, &listed).await
                    {
                        log::warn!("parliament-sources: could not set video {listed}: {error}");
                        report
                            .video_errors
                            .push(ReportRow::new(listing).with_detail(error.to_string()));
                        return;
                    }
                    *held = Some(listed);
                    report.videos_set += 1;
                }
                Some(VideoTitle::NamesAnother) | Some(VideoTitle::Unclear) | None => {
                    report
                        .videos_unconfirmed
                        .push(ReportRow::new(listing).with_detail(format!(
                            "{listed}: {}",
                            title.as_deref().unwrap_or("title unavailable")
                        )));
                }
            }
        }
        Some(held) if youtube_video_id(held) == youtube_video_id(&listed) => {
            report.videos_already += 1;
        }
        Some(held) => report
            .videos_differ
            .push(ReportRow::new(listing).with_detail(format!("held: {held}; listed: {listed}"))),
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_failed_write_is_a_failed_row_and_the_run_is_partial() {
        let row = ReportRow::new(&ParliamentHansardListing {
            house: House::Senate,
            parliament: "13th-parliament".into(),
            date: NaiveDate::from_ymd_opt(2026, 11, 25).unwrap(),
            session_type: Some("Afternoon Sitting".into()),
            pdf_url: "https://www.parliament.go.ke/sites/default/files/2026-11/x.pdf".into(),
            file_name: "x".into(),
            youtube_url: None,
        });
        let mut report = ParliamentSourcesReport {
            parliament: "13th-parliament".into(),
            listed: 3,
            already_attached: 1,
            ..Default::default()
        };
        report.attached.insert("only_sitting", 1);
        report.store_errors.push(row.clone());
        let completion = report.completion();
        assert_eq!(completion.succeeded, 2);
        assert_eq!(completion.failed, 1);
        assert_eq!(completion.skipped, 0);
        assert_eq!(completion.status, IngestionRunStatus::Partial);
        assert!(completion.validate().is_ok());

        // A video that could not be written leaves the PDF attached but
        // still makes the run partial.
        let mut report = ParliamentSourcesReport {
            parliament: "13th-parliament".into(),
            listed: 1,
            ..Default::default()
        };
        report.attached.insert("only_sitting", 1);
        report.video_errors.push(row);
        let completion = report.completion();
        assert_eq!(completion.failed, 0);
        assert_eq!(completion.status, IngestionRunStatus::Partial);
        assert!(completion.validate().is_ok());
    }
    use super::*;

    const PDF: &str = "https://www.parliament.go.ke/sites/default/files/2026-11/The%20Hansard%20-%20Wednesday%2C%2025%20November%202026%20%28A%29.pdf";

    fn sitting(n: u128, session: Option<&str>) -> HeldSitting {
        HeldSitting {
            id: Uuid::from_u128(n),
            house: House::NationalAssembly,
            date: NaiveDate::from_ymd_opt(2026, 11, 25).unwrap(),
            session_type: session.map(str::to_owned),
            pdf_url: None,
            youtube_url: None,
            start_time: None,
            recorded_date: NaiveDate::from_ymd_opt(2026, 11, 25),
        }
    }

    fn day(sittings: &[HeldSitting]) -> Vec<&HeldSitting> {
        sittings.iter().collect()
    }

    #[test]
    fn a_file_name_session_picks_one_of_a_morning_and_afternoon_pair() {
        let held = [
            sitting(1, Some("Morning Sitting")),
            sitting(2, Some("Afternoon Sitting")),
        ];
        assert_eq!(
            match_listing(
                PDF,
                Some(("Morning Sitting", SessionSource::FileName)),
                &day(&held)
            ),
            MatchOutcome::Matched {
                sitting_id: Uuid::from_u128(1),
                basis: MatchBasis::FileNameSession,
            }
        );
    }

    #[test]
    fn a_pair_without_a_session_needs_the_cover() {
        let held = [
            sitting(1, Some("Morning Sitting")),
            sitting(2, Some("Afternoon Sitting")),
        ];
        assert_eq!(
            match_listing(PDF, None, &day(&held)),
            MatchOutcome::NeedsCover
        );
        assert_eq!(
            match_listing(
                PDF,
                Some(("Afternoon Sitting", SessionSource::Cover)),
                &day(&held)
            ),
            MatchOutcome::Matched {
                sitting_id: Uuid::from_u128(2),
                basis: MatchBasis::CoverSession,
            }
        );
    }

    #[test]
    fn the_only_sitting_that_day_matches_without_a_session() {
        let held = [sitting(1, Some("Afternoon Sitting"))];
        assert_eq!(
            match_listing(PDF, None, &day(&held)),
            MatchOutcome::Matched {
                sitting_id: Uuid::from_u128(1),
                basis: MatchBasis::OnlySitting,
            }
        );
        // A sitting held without a session takes a PDF with one.
        let held = [sitting(1, None)];
        assert_eq!(
            match_listing(
                PDF,
                Some(("Morning Sitting", SessionSource::FileName)),
                &day(&held)
            ),
            MatchOutcome::Matched {
                sitting_id: Uuid::from_u128(1),
                basis: MatchBasis::OnlySitting,
            }
        );
    }

    #[test]
    fn a_session_nobody_holds_is_a_conflict_not_a_guess() {
        let held = [sitting(1, Some("Afternoon Sitting"))];
        assert_eq!(
            match_listing(
                PDF,
                Some(("Morning Sitting", SessionSource::FileName)),
                &day(&held)
            ),
            MatchOutcome::SessionConflict {
                held: vec![Some("Afternoon Sitting".to_owned())],
            }
        );
    }

    fn listed(
        house: House,
        day: u32,
        session: Option<&str>,
        name: &str,
    ) -> ParliamentHansardListing {
        ParliamentHansardListing {
            house,
            parliament: "13th-parliament".to_owned(),
            date: NaiveDate::from_ymd_opt(2025, 6, day).unwrap(),
            session_type: session.map(str::to_owned),
            pdf_url: format!("https://parliament.go.ke/{name}.pdf"),
            file_name: name.to_owned(),
            youtube_url: None,
        }
    }

    #[test]
    fn copies_fold_only_under_the_days_sole_pdf_for_their_session() {
        const PM: &str = "Afternoon Sitting";
        let listings = [
            listed(
                House::NationalAssembly,
                18,
                Some("Morning Sitting"),
                "18 June (A)",
            ),
            listed(House::NationalAssembly, 18, Some(PM), "18 June (P)"),
            // The Senate listed the same 2.30 p.m. sitting twice.
            listed(House::Senate, 11, None, "Wednesday 11th June at 2.30 p.m."),
            listed(
                House::Senate,
                11,
                None,
                "Senate Meeting - Wednesday 11th June at 2.30 p.m.",
            ),
        ];
        // Another session's PDF that day does not count against it.
        assert!(sole_listing(&listings, &listings[1], PM));
        // Two PDFs that may both be the afternoon: nothing is folded.
        assert!(!sole_listing(&listings, &listings[2], PM));
    }

    #[test]
    fn copies_fold_only_when_each_says_it_met_in_the_session() {
        const PM: &str = "Afternoon Sitting";
        let met = |n, h, m| HeldSitting {
            start_time: NaiveTime::from_hms_opt(h, m, 0),
            ..sitting(n, Some(PM))
        };
        let day = NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
        assert!(all_met_in(&[&met(1, 14, 30), &met(2, 14, 30)], PM, day));
        // A 9.30 a.m. sitting labelled "Afternoon" by mzalendo.
        assert!(!all_met_in(&[&met(1, 14, 30), &met(2, 9, 30)], PM, day));
        // A misread start, or none at all.
        assert!(!all_met_in(&[&met(1, 14, 30), &met(2, 7, 50)], PM, day));
        assert!(!all_met_in(
            &[&met(1, 14, 30), &sitting(2, Some(PM))],
            PM,
            day
        ));
        // The day before's afternoon, filed under this day.
        let filed_late = HeldSitting {
            recorded_date: day.pred_opt(),
            ..met(2, 14, 30)
        };
        assert!(!all_met_in(&[&met(1, 14, 30), &filed_late], PM, day));
    }

    #[test]
    fn two_sittings_with_the_same_session_are_ambiguous() {
        // Mzalendo lists 12 February 2026 twice, as documents 2438 and 2444.
        let held = [
            sitting(1, Some("Afternoon Sitting")),
            sitting(2, Some("Afternoon Sitting")),
        ];
        assert_eq!(
            match_listing(
                PDF,
                Some(("Afternoon Sitting", SessionSource::FileName)),
                &day(&held)
            ),
            MatchOutcome::Ambiguous {
                sitting_ids: vec![Uuid::from_u128(1), Uuid::from_u128(2)],
            }
        );
    }

    #[test]
    fn a_sitting_transcribed_from_the_same_pdf_wins() {
        let mut morning = sitting(1, Some("Morning Sitting"));
        morning.pdf_url = Some(PDF.replace("https://www.", "http://"));
        let held = [morning, sitting(2, Some("Afternoon Sitting"))];
        assert_eq!(
            match_listing(
                PDF,
                Some(("Afternoon Sitting", SessionSource::FileName)),
                &day(&held)
            ),
            MatchOutcome::Matched {
                sitting_id: Uuid::from_u128(1),
                basis: MatchBasis::SamePdf,
            }
        );
    }

    #[test]
    fn a_day_with_no_sitting_is_unmatched() {
        assert_eq!(match_listing(PDF, None, &[]), MatchOutcome::Unmatched);
    }

    #[test]
    fn youtube_links_in_every_listed_form_name_the_video() {
        for url in [
            "https://youtu.be/SsFSBx8Duu0",
            "https://www.youtube.com/watch?v=SsFSBx8Duu0",
            "https://www.youtube.com/watch?reload=9&v=SsFSBx8Duu0",
            "https://m.youtube.com/watch?v=SsFSBx8Duu0&t=120s",
            "https://www.youtube.com/live/SsFSBx8Duu0?si=abc",
            "http://youtube.com/embed/SsFSBx8Duu0",
        ] {
            assert_eq!(
                canonical_youtube_url(url).as_deref(),
                Some("https://www.youtube.com/watch?v=SsFSBx8Duu0"),
                "{url}"
            );
        }
        for url in [
            "https://www.youtube.com/@ParliamentofKenyaChannel",
            "https://www.youtube.com/watch?v=short",
            "https://example.com/watch?v=SsFSBx8Duu0",
            "not a url",
        ] {
            assert_eq!(canonical_youtube_url(url), None, "{url}");
        }
    }

    #[test]
    fn a_video_title_confirms_or_contradicts_the_sitting() {
        let date = |d| NaiveDate::from_ymd_opt(2026, 2, d).unwrap();
        let title = "THE NATIONAL ASSEMBLY PROCEEDING WEDNESDAY,  FEBRUARY 25, 2026 MORNING";
        assert_eq!(
            title_names_sitting(title, House::NationalAssembly, date(25)),
            VideoTitle::Names
        );
        // The listing's row for 24 February links this video.
        assert_eq!(
            title_names_sitting(title, House::NationalAssembly, date(24)),
            VideoTitle::NamesAnother
        );
        assert_eq!(
            title_names_sitting(title, House::Senate, date(25)),
            VideoTitle::NamesAnother
        );
        assert_eq!(
            title_names_sitting("Speaker's retreat, Naivasha", House::Senate, date(25)),
            VideoTitle::Unclear
        );
        // Titles without a weekday or session, month first or day first,
        // with the channel's loose punctuation.
        let day = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap();
        for (title, house, date) in [
            (
                "THE NATIONAL ASSEMBLY  PROCEEDINGS THURSDAY, NOVEMBER 05, 2026",
                House::NationalAssembly,
                day(2026, 11, 5),
            ),
            (
                "THE NATIONAL ASSEMBLY PROCEEDINGS, 3rd NOVEMBER 2026",
                House::NationalAssembly,
                day(2026, 11, 3),
            ),
            (
                "THE NATIONAL ASSEMBLY PROCEEDING TUESDAY, NOVEMBER 18TH ,2025 | AFTERNOON SESSION",
                House::NationalAssembly,
                day(2025, 11, 18),
            ),
            (
                "THE NATIONAL ASSEMBLY PROCEEDINGS TUESDAY 9TH, JUNE 2026 AFTERNOON",
                House::NationalAssembly,
                day(2026, 6, 9),
            ),
            (
                "THE NATIONAL ASSEMBLY PROCEEDING WEDNESDAY,  APRIL 15TH, 2026AFTERNOON",
                House::NationalAssembly,
                day(2026, 4, 15),
            ),
            (
                "The Senate Plenary || Wednesday 19th November 2025 || Morning Session",
                House::Senate,
                day(2025, 11, 19),
            ),
        ] {
            assert_eq!(
                title_names_sitting(title, house, date),
                VideoTitle::Names,
                "{title}"
            );
        }
    }

    #[test]
    fn a_joint_sittings_video_is_confirmed_by_its_date() {
        let day = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap();
        // The titles Parliament's channel gave the 13th Parliament's joint
        // sittings, each linked from the listing row of its Hansard.
        for (title, date) in [
            (
                "JOINT SITTING OF THE PARLIAMENT OF KENYA , THURSDAY, SEPTEMBER 29, 2022 AT 2.30PM",
                day(2022, 9, 29),
            ),
            (
                "NATIONAL ASSEMBLY PROCEEDINGS, THURSDAY 9TH NOVEMBER 2023, JOINT SITTING OF PARLIAMENT",
                day(2023, 11, 9),
            ),
            (
                "\u{1d412}\u{1d413}\u{1d400}\u{1d413}\u{1d404} OF THE NATION ADDRESS 2024 | THURSDAY, 21ST NOVEMBER, 2024",
                day(2024, 11, 21),
            ),
            (
                "STATE OF THE NATION ADDRESS 20TH NOVEMBER, 2025",
                day(2025, 11, 20),
            ),
        ] {
            assert_eq!(
                title_names_sitting(title, House::Joint, date),
                VideoTitle::Names,
                "{title}"
            );
        }
        // Another day's video is still caught.
        assert_eq!(
            title_names_sitting(
                "STATE OF THE NATION ADDRESS 20TH NOVEMBER, 2025",
                House::Joint,
                day(2024, 11, 21)
            ),
            VideoTitle::NamesAnother
        );
        assert_eq!(
            title_names_sitting(
                "State of the Nation highlights",
                House::Joint,
                day(2025, 11, 20)
            ),
            VideoTitle::Unclear
        );
        // A House's own sitting still needs its House named.
        assert_eq!(
            title_names_sitting(
                "STATE OF THE NATION ADDRESS 20TH NOVEMBER, 2025",
                House::NationalAssembly,
                day(2025, 11, 20)
            ),
            VideoTitle::Unclear
        );
    }

    #[test]
    fn start_times_map_to_sessions() {
        let at = |h, m| NaiveTime::from_hms_opt(h, m, 0).unwrap();
        assert_eq!(session_from_start_time(at(9, 30)), "Morning Sitting");
        assert_eq!(session_from_start_time(at(14, 30)), "Afternoon Sitting");
        assert_eq!(session_from_start_time(at(18, 30)), "Evening Sitting");
    }

    #[test]
    fn placeholder_sessions_read_as_none() {
        assert_eq!(known_session(Some("Sitting")), None);
        assert_eq!(known_session(Some("")), None);
        assert_eq!(known_session(None), None);
        assert_eq!(
            known_session(Some("Morning Sitting")).as_deref(),
            Some("Morning Sitting")
        );
        assert_eq!(
            known_session(Some("Afternoon Sitting · Mzalendo")).as_deref(),
            Some("Afternoon Sitting")
        );
    }

    #[test]
    fn nearby_dates_are_sittings_parliament_does_not_date() {
        let date = |d| NaiveDate::from_ymd_opt(2026, 11, d).unwrap();
        let at = |n, d| HeldSitting {
            date: date(d),
            ..sitting(n, None)
        };
        let held = [at(1, 24), at(2, 26), at(3, 30), at(4, 25)];
        let listed = HashSet::from([(House::NationalAssembly, date(24))]);
        assert_eq!(
            nearby_unlisted_dates(House::NationalAssembly, date(25), &held, &listed),
            vec![date(26)]
        );
    }
}
