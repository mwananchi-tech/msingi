use chrono::NaiveDate;
use futures::future;

use crate::{
    mzalendo::{archive::scraper::ArchiveScraper, current::scraper::CurrentScraper},
    slug,
    types::House,
};

use super::types::{
    Bill, BillTrackerEntry, BillTrackerPage, MemberProfile, ParliamentaryActivity,
    SittingListOptions,
};
use crate::types::{DataSource, HansardListing, HansardSitting, Member};

fn current_cutoff() -> NaiveDate {
    NaiveDate::from_ymd_opt(2013, 3, 28).expect("valid date")
}

enum ListingRoute {
    /// Only the archive covers this range.
    Archive,
    /// Only the current source covers this range.
    Current,
    /// The range spans the cutoff — fetch from both and merge.
    Both,
}

impl ListingRoute {
    /// Choose the route from a date range.
    ///
    /// | start_date  | end_date    | Route   |
    /// |-------------|-------------|---------|
    /// | any         | none        | Current (or Both if start < cutoff) |
    /// | —           | —           | Current |
    /// | —           | < cutoff    | Archive |
    /// | ≥ cutoff    | any         | Current |
    /// | < cutoff    | ≥ cutoff    | Both    |
    /// | < cutoff    | none        | Both    |
    fn from_dates(start_date: Option<NaiveDate>, end_date: Option<NaiveDate>) -> Self {
        let cutoff = current_cutoff();
        match (start_date, end_date) {
            (None, None) => ListingRoute::Current,
            (_, Some(end)) if end < cutoff => ListingRoute::Archive,
            (Some(start), _) if start >= cutoff => ListingRoute::Current,
            _ => ListingRoute::Both,
        }
    }
}

impl SittingListOptions {
    /// Apply `offset` (skip) then `limit` (truncate) to `listings` in place.
    fn apply_slice(&self, listings: &mut Vec<HansardListing>) {
        if let Some(off) = self.offset {
            *listings = listings.drain(off..).collect();
        }
        if let Some(lim) = self.limit {
            listings.truncate(lim);
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MzalendoScraperError {
    #[error(transparent)]
    Archive(#[from] crate::mzalendo::archive::scraper::ScraperError),
    #[error(transparent)]
    Current(#[from] crate::mzalendo::current::scraper::ScraperError),
}

#[derive(Debug, Clone)]
pub struct MzalendoHansardScraper {
    archive: ArchiveScraper,
    current: CurrentScraper,
}

impl MzalendoHansardScraper {
    pub fn new() -> Result<Self, MzalendoScraperError> {
        Ok(Self {
            archive: ArchiveScraper::new()?,
            current: CurrentScraper::new()?,
        })
    }

    /// List parliamentary sittings with automatic source routing.
    ///
    /// | Date range                              | Source          |
    /// |-----------------------------------------|-----------------|
    /// | No dates                                | Current (paged) |
    /// | `end_date` before 2013-03-28            | Archive         |
    /// | `start_date` on or after 2013-03-28     | Current         |
    /// | Spans the cutoff (or one bound missing) | Both, merged    |
    ///
    /// When both sources are queried they are fetched in parallel. Results are
    /// merged and sorted by date descending before `limit`/`offset` are applied.
    /// `page`/`all` apply only when the route is Current-only.
    pub async fn list_sittings(
        &self,
        opts: SittingListOptions,
    ) -> Result<Vec<HansardListing>, MzalendoScraperError> {
        match ListingRoute::from_dates(opts.start_date, opts.end_date) {
            ListingRoute::Archive => {
                let mut listings = self
                    .fetch_archive_listings(opts.start_date, opts.end_date, opts.house)
                    .await?;
                opts.apply_slice(&mut listings);
                Ok(listings)
            }

            ListingRoute::Current => {
                let has_date_filter = opts.start_date.is_some() || opts.end_date.is_some();
                let raw = if opts.all || has_date_filter {
                    self.current.fetch_all_sittings(opts.house).await?
                } else {
                    self.current
                        .fetch_hansard_list(opts.page.max(1), opts.house)
                        .await?
                };
                let mut listings: Vec<HansardListing> =
                    raw.into_iter().map(HansardListing::from).collect();
                if let Some(start) = opts.start_date {
                    listings.retain(|l| l.date >= start);
                }
                if let Some(end) = opts.end_date {
                    listings.retain(|l| l.date <= end);
                }
                opts.apply_slice(&mut listings);
                Ok(listings)
            }

            ListingRoute::Both => {
                log::info!(
                    "Date range spans the 2013-03-28 cutoff — querying archive and current source in parallel"
                );
                let cutoff = current_cutoff();

                let (archive_result, current_result) = future::join(
                    self.fetch_archive_listings(
                        opts.start_date,
                        Some(cutoff - chrono::Days::new(1)),
                        opts.house,
                    ),
                    self.current.fetch_all_sittings(opts.house),
                )
                .await;

                let mut listings = archive_result?;
                let mut current_listings: Vec<HansardListing> = current_result?
                    .into_iter()
                    .map(HansardListing::from)
                    .collect();
                if let Some(end) = opts.end_date {
                    current_listings.retain(|l| l.date <= end);
                }
                listings.extend(current_listings);

                listings.sort_by_key(|l| std::cmp::Reverse(l.date));
                opts.apply_slice(&mut listings);
                Ok(listings)
            }
        }
    }

    /// Fetch the full transcript of a sitting by URL or slug.
    /// The data source is detected automatically from the URL shape.
    pub async fn get_sitting(
        &self,
        url_or_slug: &str,
    ) -> Result<HansardSitting, MzalendoScraperError> {
        let source = slug::sitting_source(url_or_slug);
        let url = slug::sitting_url(source, url_or_slug);
        match source {
            DataSource::MzalendoArchive => {
                let sitting = self.archive.fetch_hansard_sitting(&url, false).await?;
                Ok(HansardSitting::from_archive(sitting, url))
            }
            // `sitting_source` never answers Parliament: its PDFs are read by
            // `ParliamentScraper`. A Parliament URL given here goes to the
            // current site's reader, which accepts Parliament's PDF hosts.
            DataSource::MzalendoCurrent | DataSource::Parliament => {
                let sitting = self.current.fetch_hansard_sitting(&url).await?;
                Ok(HansardSitting::from_current(sitting, url))
            }
        }
    }

    pub async fn list_members(
        &self,
        house: House,
        parliament: &str,
        page: u32,
    ) -> Result<Vec<Member>, MzalendoScraperError> {
        Ok(self.current.fetch_members(house, parliament, page).await?)
    }

    pub async fn list_all_members(
        &self,
        house: House,
        parliament: &str,
    ) -> Result<Vec<Member>, MzalendoScraperError> {
        Ok(self.current.fetch_all_members(house, parliament).await?)
    }

    pub async fn list_all_members_all_houses(
        &self,
        parliament: &str,
    ) -> Result<Vec<Member>, MzalendoScraperError> {
        Ok(self
            .current
            .fetch_all_members_all_houses(parliament)
            .await?)
    }

    pub async fn get_member_profile(
        &self,
        url_or_slug: &str,
        all_activity: bool,
        all_bills: bool,
    ) -> Result<MemberProfile, MzalendoScraperError> {
        Ok(self
            .current
            .fetch_member_profile(
                &slug::member_profile_target(url_or_slug),
                all_activity,
                all_bills,
            )
            .await?)
    }

    pub async fn get_member_activity(
        &self,
        url_or_slug: &str,
        page: u32,
    ) -> Result<Vec<ParliamentaryActivity>, MzalendoScraperError> {
        Ok(self
            .current
            .fetch_member_activity(&slug::member_profile_target(url_or_slug), page)
            .await?)
    }

    pub async fn get_member_bills(
        &self,
        url_or_slug: &str,
        page: u32,
    ) -> Result<Vec<Bill>, MzalendoScraperError> {
        Ok(self
            .current
            .fetch_member_bills(&slug::member_profile_target(url_or_slug), page)
            .await?)
    }

    /// One page of the mzalendo bill tracker listing.
    pub async fn list_tracker_bills(
        &self,
        page: u32,
    ) -> Result<BillTrackerPage, MzalendoScraperError> {
        Ok(self.current.fetch_bill_tracker_page(page).await?)
    }

    /// A bill's tracker page: current stage, date, and journey.
    pub async fn get_tracker_bill(
        &self,
        url_or_slug: &str,
    ) -> Result<BillTrackerEntry, MzalendoScraperError> {
        Ok(self.current.fetch_bill_tracker_entry(url_or_slug).await?)
    }

    /// Fetch archive listings and apply date-range and house filters client-side.
    async fn fetch_archive_listings(
        &self,
        start_date: Option<NaiveDate>,
        end_date: Option<NaiveDate>,
        house: Option<House>,
    ) -> Result<Vec<HansardListing>, MzalendoScraperError> {
        let mut listings: Vec<HansardListing> = self
            .archive
            .fetch_hansard_list()
            .await?
            .into_iter()
            .map(HansardListing::from)
            .collect();

        if let Some(start) = start_date {
            listings.retain(|l| l.date >= start);
        }
        if let Some(end) = end_date {
            listings.retain(|l| l.date <= end);
        }
        if let Some(h) = house {
            listings.retain(|l| l.house == h);
        }

        Ok(listings)
    }
}
