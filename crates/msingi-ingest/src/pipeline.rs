use std::collections::HashMap;
use std::sync::Arc;
use uuid::Uuid;

use msingi::{
    DataSource, HansardListing, HansardListingKind, HansardSitting, MzalendoHansardScraper,
    SittingListOptions,
};

use crate::{
    Result,
    bill_match::{BillMatcher, drop_ambiguous},
    bill_name::OfficialTitle,
    embed::{Embedder, sitting_text},
    extract::{extract_bills, extract_speakers, extract_topics},
    metrics::MetricsSink,
    store::{
        DataStore, IngestionRunCompletion, IngestionRunStatus, MemberRecord, SittingSourceIdentity,
        county_from_constituency,
    },
    summarize::Summarizer,
};

/// Orchestrates scraping → extraction → storage for a stream of sittings.
///
/// `S` is any [`DataStore`] implementation. An optional [`Embedder`] can be
/// attached with [`IngestPipeline::with_embedder`]; if none is provided the
/// embedding step is silently skipped.
pub struct IngestPipeline<S: DataStore> {
    scraper: MzalendoHansardScraper,
    store: S,
    embedder: Option<Arc<dyn Embedder>>,
    pub summarizer: Option<Arc<dyn Summarizer>>,
    pub metrics: Option<Arc<dyn MetricsSink>>,
    dry_run: bool,
    refresh_existing: bool,
}

impl<S: DataStore> IngestPipeline<S> {
    pub fn new(scraper: MzalendoHansardScraper, store: S) -> Self {
        Self {
            scraper,
            store,
            embedder: None,
            summarizer: None,
            metrics: None,
            dry_run: false,
            refresh_existing: false,
        }
    }

    pub fn with_embedder(mut self, embedder: impl Embedder + 'static) -> Self {
        self.embedder = Some(Arc::new(embedder));
        self
    }

    pub fn with_summarizer(mut self, summarizer: impl Summarizer + 'static) -> Self {
        self.summarizer = Some(Arc::new(summarizer));
        self
    }

    pub fn with_metrics(mut self, sink: impl MetricsSink + 'static) -> Self {
        self.metrics = Some(Arc::new(sink));
        self
    }

    pub fn with_dry_run(mut self, dry_run: bool) -> Self {
        self.dry_run = dry_run;
        self
    }

    pub fn with_refresh_existing(mut self, refresh_existing: bool) -> Self {
        self.refresh_existing = refresh_existing;
        self
    }

    pub fn store(&self) -> &S {
        &self.store
    }

    pub fn is_dry_run(&self) -> bool {
        self.dry_run
    }

    /// Ingest a single fully-fetched sitting. This is the core unit of work;
    /// all other ingest methods funnel through here.
    async fn ingest_sitting(
        &self,
        sitting: HansardSitting,
        parliament: &str,
    ) -> Result<IngestStats> {
        let mut stats = IngestStats::default();

        let speakers = extract_speakers(&sitting);
        stats.speakers_found = speakers.len() as u32;

        let mentions = extract_bills(&sitting);
        stats.bills_found = mentions.len() as u32;

        let extracted_topics = extract_topics(&sitting);
        stats.topics_found = extracted_topics.len() as u32;

        if self.dry_run {
            stats.ingested = 1;
            return Ok(stats);
        }

        let reconciliation = self
            .store
            .reconcile_sitting(
                &sitting,
                parliament,
                &speakers,
                &mentions,
                &extracted_topics,
            )
            .await?;
        stats.speakers_linked = reconciliation.speakers_linked as u32;

        // Generate and store embedding (if embedder is configured)
        if let Some(embedder) = &self.embedder {
            let text = sitting_text(&sitting);
            let embedding = embedder.embed(&text).await?;
            self.store
                .store_sitting_embedding(reconciliation.sitting_id, embedding)
                .await?;
        }

        stats.ingested = 1;
        Ok(stats)
    }

    /// Fetch all current-source sittings, skip those already ingested, and
    /// process the rest. Sittings are fetched and ingested in batches of
    /// `concurrency` at a time to avoid hammering the source.
    pub async fn ingest_all_sittings(
        &self,
        parliament: &str,
        concurrency: usize,
    ) -> Result<IngestStats> {
        self.ingest_sittings(
            SittingListOptions {
                all: true,
                ..Default::default()
            },
            parliament,
            concurrency,
        )
        .await
    }

    /// Ingest sittings within a date range, skipping already-stored ones.
    /// Either bound may be open: a start with no end runs up to the newest
    /// sitting, and an end with no start runs from the oldest.
    pub async fn ingest_sittings_in_range(
        &self,
        start: Option<chrono::NaiveDate>,
        end: Option<chrono::NaiveDate>,
        parliament: &str,
        concurrency: usize,
    ) -> Result<IngestStats> {
        self.ingest_sittings(
            SittingListOptions {
                start_date: start,
                end_date: end,
                all: true,
                ..Default::default()
            },
            parliament,
            concurrency,
        )
        .await
    }

    async fn ingest_sittings(
        &self,
        options: SittingListOptions,
        parliament: &str,
        concurrency: usize,
    ) -> Result<IngestStats> {
        let source_keys = sitting_source_keys(&options);
        let mut runs = Vec::new();
        for source_key in source_keys {
            let run_id = self
                .store
                .start_ingestion_run(
                    source_key,
                    serde_json::json!({
                        "operation": "sittings",
                        "dry_run": self.dry_run,
                        "refresh_existing": self.refresh_existing,
                        "start_date": options.start_date,
                        "end_date": options.end_date,
                    }),
                )
                .await?;
            runs.push((source_key, run_id, RunAccumulator::default()));
        }

        let listings = match self.scraper.list_sittings(options).await {
            Ok(listings) => listings,
            Err(error) => {
                for (_, run_id, _) in &runs {
                    self.store
                        .finish_ingestion_run(*run_id, &failed_before_discovery(&error.to_string()))
                        .await?;
                }
                return Err(error.into());
            }
        };
        let ingested_sources = match self.store.list_ingested_sitting_sources().await {
            Ok(sources) => sources,
            Err(error) => {
                for (_, run_id, _) in &runs {
                    self.store
                        .finish_ingestion_run(*run_id, &failed_before_discovery(&error.to_string()))
                        .await?;
                }
                return Err(error);
            }
        };

        // A refresh never takes a sitting back from Parliament's PDF.
        let parliament_held = if self.refresh_existing {
            match self.store.list_parliament_transcript_sources().await {
                Ok(sources) => sources,
                Err(error) => {
                    for (_, run_id, _) in &runs {
                        self.store
                            .finish_ingestion_run(
                                *run_id,
                                &failed_before_discovery(&error.to_string()),
                            )
                            .await?;
                    }
                    return Err(error);
                }
            }
        } else {
            Vec::new()
        };

        let mut actionable = Vec::new();
        for listing in listings {
            let source_key = source_key(listing.source);
            let accumulator = runs
                .iter_mut()
                .find(|(key, _, _)| *key == source_key)
                .map(|(_, _, accumulator)| accumulator)
                .expect("run created for routed source");
            accumulator.discovered += 1;
            if listing.kind == HansardListingKind::ExternalPdf {
                accumulator.record_unsupported(&listing);
            } else if (!self.refresh_existing && is_ingested_listing(&listing, &ingested_sources))
                || is_ingested_listing(&listing, &parliament_held)
            {
                accumulator.record_already_ingested();
            } else {
                actionable.push(listing);
            }
        }

        let mut total = IngestStats::default();
        for chunk in actionable.chunks(concurrency.max(1)) {
            let fetches = chunk
                .iter()
                .map(|listing| self.scraper.get_sitting(&listing.url));
            for (listing, result) in chunk.iter().zip(futures::future::join_all(fetches).await) {
                let accumulator = runs
                    .iter_mut()
                    .find(|(key, _, _)| *key == source_key(listing.source))
                    .map(|(_, _, accumulator)| accumulator)
                    .expect("run created for routed source");
                match result {
                    Ok(sitting) => match self.ingest_sitting(sitting, parliament).await {
                        Ok(stats) => {
                            accumulator.succeeded += 1;
                            accumulator.speakers_linked += stats.speakers_linked as u64;
                            total.add(&stats);
                            log::info!("ingested {}", listing.url);
                        }
                        Err(error) => accumulator.record_failure(&listing.url, "store", &error),
                    },
                    Err(error) => {
                        accumulator.record_failure(&listing.url, "fetch_or_parse", &error)
                    }
                }
            }
        }

        let mut incomplete = false;
        let mut unsupported = 0;
        for (_, run_id, accumulator) in runs {
            total.skipped += accumulator.skipped as u32;
            total.failed += accumulator.failed as u32;
            unsupported += accumulator.unsupported_count();
            incomplete |= accumulator.is_incomplete();
            self.store
                .finish_ingestion_run(run_id, &accumulator.completion())
                .await?;
        }
        if incomplete {
            return Err(crate::IngestError::Incomplete {
                operation: "sittings".to_owned(),
                details: format!("{} failed, {unsupported} unsupported", total.failed),
            });
        }
        Ok(total)
    }

    // XXX: limited to 2013-current (mzalendo.com)
    pub async fn ingest_members(&self, parliament: &str) -> Result<u64> {
        let run_id = self
            .store
            .start_ingestion_run(
                "mzalendo-current",
                serde_json::json!({
                    "operation": "members", "parliament": parliament, "dry_run": self.dry_run,
                }),
            )
            .await?;
        let members = match self.scraper.list_all_members_all_houses(parliament).await {
            Ok(members) => members,
            Err(error) => {
                self.store
                    .finish_ingestion_run(run_id, &failed_before_discovery(&error.to_string()))
                    .await?;
                return Err(error.into());
            }
        };
        log::info!("Importing {} members for {parliament}...", members.len());
        let mut run = RunAccumulator {
            discovered: members.len() as u64,
            ..Default::default()
        };
        for member in &members {
            let result = if self.dry_run {
                Ok(uuid::Uuid::nil())
            } else {
                self.store
                    .upsert_member(&MemberRecord {
                        name: member.name.clone(),
                        url: normalise_url(&member.url),
                        source: msingi::DataSource::MzalendoCurrent,
                        house: member.house.to_string(),
                        parliament: parliament.to_string(),
                        role: member.role.clone(),
                        constituency: member.constituency.clone(),
                        county: member
                            .constituency
                            .as_deref()
                            .and_then(county_from_constituency),
                    })
                    .await
            };
            match result {
                Ok(_) => run.succeeded += 1,
                Err(error) => run.record_failure(&member.url, "store", &error),
            }
        }
        let mut linked = 0;
        if !self.dry_run && run.failed == 0 {
            match self.store.link_speakers_to_members(Some(parliament)).await {
                Ok(count) => linked = count,
                Err(error) => run.operation_errors.push(error.to_string()),
            }
            if let Err(error) = self.store.link_bill_sponsors_to_members().await {
                run.operation_errors.push(error.to_string());
            }
        }
        let incomplete = run.is_incomplete();
        self.store
            .finish_ingestion_run(run_id, &run.completion())
            .await?;
        if incomplete {
            return Err(crate::IngestError::Incomplete {
                operation: "members".to_owned(),
                details: format!("{} member(s) failed", run.failed),
            });
        }
        Ok(linked)
    }

    /// Fetch individual profile pages for all stored members and enrich the DB
    /// with photo, biography, party, committees, and speech statistics.
    /// Safe to re-run since it uses COALESCE so existing values are not overwritten.
    pub async fn ingest_member_profiles(&self, concurrency: usize) -> Result<u64> {
        let run_id = self
            .store
            .start_ingestion_run(
                "mzalendo-current",
                serde_json::json!({
                    "operation": "member_profiles", "dry_run": self.dry_run,
                }),
            )
            .await?;
        let members = match self.store.list_member_urls().await {
            Ok(members) => members,
            Err(error) => {
                self.store
                    .finish_ingestion_run(run_id, &failed_before_discovery(&error.to_string()))
                    .await?;
                return Err(error);
            }
        };
        log::info!("Enriching {} member profiles...", members.len());
        let mut enriched = 0u64;
        let mut run = RunAccumulator {
            discovered: members.len() as u64,
            ..Default::default()
        };

        for chunk in members.chunks(concurrency.max(1)) {
            let fetches: Vec<_> = chunk
                .iter()
                .map(|(id, url)| async move {
                    let result = self
                        .scraper
                        .get_member_profile(&normalise_url(url), false, false)
                        .await;
                    (*id, result)
                })
                .collect();

            for (member_id, result) in futures::future::join_all(fetches).await {
                match result {
                    Ok(profile) => {
                        let result = if self.dry_run {
                            Ok(())
                        } else {
                            self.store
                                .update_member_profile(member_id, &profile.into())
                                .await
                        };
                        match result {
                            Ok(()) => {
                                enriched += 1;
                                run.succeeded += 1;
                            }
                            Err(error) => {
                                run.record_failure(&member_id.to_string(), "store", &error)
                            }
                        }
                    }
                    Err(error) => {
                        run.record_failure(&member_id.to_string(), "fetch_or_parse", &error)
                    }
                }
            }
        }
        let incomplete = run.is_incomplete();
        self.store
            .finish_ingestion_run(run_id, &run.completion())
            .await?;
        if incomplete {
            return Err(crate::IngestError::Incomplete {
                operation: "member profiles".to_owned(),
                details: format!("{} profile(s) failed", run.failed),
            });
        }
        Ok(enriched)
    }

    /// Re-check every stored member's profile for standing facts: deceased,
    /// resigned, recalled, or term ended. This covers members the roster no
    /// longer lists, because the exit is recorded only on the profile page.
    pub async fn ingest_member_standings(&self, concurrency: usize) -> Result<u64> {
        let run_id = self
            .store
            .start_ingestion_run(
                "mzalendo-current",
                serde_json::json!({
                    "operation": "member_standings", "dry_run": self.dry_run,
                }),
            )
            .await?;
        let members = match self.store.list_all_member_urls().await {
            Ok(members) => members,
            Err(error) => {
                self.store
                    .finish_ingestion_run(run_id, &failed_before_discovery(&error.to_string()))
                    .await?;
                return Err(error);
            }
        };
        log::info!("standings: checking {} member profiles...", members.len());
        let mut ended = 0u64;
        let mut run = RunAccumulator {
            discovered: members.len() as u64,
            ..Default::default()
        };

        for chunk in members.chunks(concurrency.max(1)) {
            let fetches: Vec<_> = chunk
                .iter()
                .map(|(id, url)| async move {
                    let result = self
                        .scraper
                        .get_member_profile(&normalise_url(url), false, false)
                        .await;
                    (*id, result)
                })
                .collect();

            for (member_id, result) in futures::future::join_all(fetches).await {
                match result {
                    Ok(profile) => {
                        if profile.standing_end.is_some() {
                            ended += 1;
                        }
                        let stored = if self.dry_run {
                            Ok(())
                        } else {
                            self.store
                                .update_member_profile(member_id, &profile.into())
                                .await
                        };
                        match stored {
                            Ok(()) => run.succeeded += 1,
                            Err(error) => {
                                run.record_failure(&member_id.to_string(), "store", &error)
                            }
                        }
                    }
                    Err(error) => {
                        run.record_failure(&member_id.to_string(), "fetch_or_parse", &error)
                    }
                }
            }
        }
        let incomplete = run.is_incomplete();
        self.store
            .finish_ingestion_run(run_id, &run.completion())
            .await?;
        log::info!(
            "standings: {} checked, {} with service ended, {} failed",
            run.succeeded,
            ended,
            run.failed
        );
        if incomplete {
            return Err(crate::IngestError::Incomplete {
                operation: "member standings".to_owned(),
                details: format!("{} profile(s) failed", run.failed),
            });
        }
        Ok(ended)
    }

    /// Make Parliament's own PDF the transcript of every held sitting it is
    /// attached to (#132).
    ///
    /// For each attached sitting the PDF is read and checked against the
    /// held House and date. What only the other source has is carried over:
    /// the session label, the page summary and the speakers' profile links.
    /// When the PDF reads the same as the held transcript, only the source is
    /// recorded, so summaries stay fresh. When it differs, the sitting is
    /// reconciled like any ingest. Sittings already read from Parliament are
    /// left alone.
    pub async fn ingest_parliament_transcripts<T>(
        &self,
        source: &T,
        parliament: &str,
        reparse: bool,
        skip: &std::collections::HashSet<String>,
    ) -> Result<ParliamentTranscriptStats>
    where
        T: msingi::source::TranscriptSource + ?Sized,
    {
        let run_id = self
            .store
            .start_ingestion_run(
                crate::parliament_sources::PARLIAMENT_SOURCE_KEY,
                serde_json::json!({
                    "operation": "parliament_transcripts",
                    "parliament": parliament,
                    "dry_run": self.dry_run,
                }),
            )
            .await?;
        let targets = match self.store.parliament_transcript_targets(parliament).await {
            Ok(targets) => targets,
            Err(error) => {
                self.store
                    .finish_ingestion_run(run_id, &failed_before_discovery(&error.to_string()))
                    .await?;
                return Err(error);
            }
        };
        let mut run = RunAccumulator {
            discovered: targets.len() as u64,
            ..Default::default()
        };
        let mut stats = ParliamentTranscriptStats::default();
        for target in targets {
            // Already read from Parliament's PDF: nothing to do, unless a
            // parser fix asks for every PDF to be read again. A PDF in
            // `skip` was read by a run that stopped part-way.
            if (target.from_parliament && !reparse) || skip.contains(&target.pdf_url) {
                stats.already += 1;
                run.record_already_ingested();
                continue;
            }
            let raw = match self.store.stored_sitting(target.sitting_id).await {
                Ok(Some((_, raw))) => raw,
                Ok(None) => {
                    run.record_failure(
                        &target.pdf_url,
                        "read_stored",
                        &"the sitting no longer holds a transcript",
                    );
                    continue;
                }
                Err(error) => {
                    run.record_failure(&target.pdf_url, "read_stored", &error);
                    continue;
                }
            };
            let held: HansardSitting = match serde_json::from_value(raw) {
                Ok(held) => held,
                Err(error) => {
                    run.record_failure(&target.pdf_url, "parse_stored", &error);
                    continue;
                }
            };
            if held.source == DataSource::Parliament && !reparse {
                stats.already += 1;
                run.record_already_ingested();
                continue;
            }
            let mut sitting = match source.transcript(&target.pdf_url).await {
                Ok(sitting) => sitting,
                Err(error) => {
                    run.record_failure(&target.pdf_url, "fetch_or_parse", &error);
                    continue;
                }
            };
            // A joint sitting held under one House (as mzalendo files it) is
            // relabelled joint when Parliament's PDF says it is.
            let house_agrees = sitting.house == held.house || sitting.house == msingi::House::Joint;
            if !house_agrees || sitting.date != held.date {
                let mismatch = format!(
                    "PDF records {} {}, the sitting is {} {}",
                    sitting.house, sitting.date, held.house, held.date
                );
                run.record_failure(&target.pdf_url, "validate", &mismatch);
                continue;
            }
            carry_over(&mut sitting, &held);
            if !same_transcript(&sitting, &held) {
                log::info!(
                    "parliament transcript differs for {} {} {}: {} speeches and {} words in the PDF, {} and {} held",
                    sitting.house,
                    sitting.date,
                    sitting.session_type,
                    contributions(&sitting).count(),
                    words(&sitting),
                    contributions(&held).count(),
                    words(&held),
                );
            }
            if self.dry_run {
                if same_transcript(&sitting, &held) {
                    stats.same += 1;
                } else {
                    stats.replaced += 1;
                }
                run.succeeded += 1;
                continue;
            }
            let stored = if same_transcript(&sitting, &held) {
                stats.same += 1;
                self.store
                    .record_parliament_transcript(target.sitting_id, &sitting)
                    .await
            } else {
                stats.replaced += 1;
                self.ingest_sitting(sitting, parliament).await.map(|_| ())
            };
            match stored {
                Ok(()) => run.succeeded += 1,
                Err(error) => run.record_failure(&target.pdf_url, "store", &error),
            }
        }
        stats.failed = run.failed;
        let incomplete = run.is_incomplete();
        self.store
            .finish_ingestion_run(run_id, &run.completion())
            .await?;
        if incomplete {
            return Err(crate::IngestError::Incomplete {
                operation: "parliament transcripts".to_owned(),
                details: format!("{} sitting(s) failed", run.failed),
            });
        }
        Ok(stats)
    }

    /// Add the sittings only Parliament lists: a Hansard PDF on a House's
    /// listing, in the date range, for a House and day we hold no sitting
    /// for, or for a session of a held day that we don't hold. Each is read
    /// from the PDF, checked against the listing's House and date, and
    /// stored as a new sitting whose identity is the PDF. A PDF dated before
    /// `parliament`'s first sitting is never added.
    ///
    /// A held session is left to `parliament-sources`, which attaches the
    /// PDF to the held sitting. On a held day, a new session is added only
    /// when the PDF's own start time gives it (mzalendo sometimes holds only
    /// one of a day's sittings, #202), never on the file name alone. Run
    /// `parliament-sources` afterwards to give the new sittings their videos.
    ///
    /// A joint sitting is listed by both Houses, each with its own PDF whose
    /// cover says joint. It is taken from whichever listing comes first,
    /// as one joint sitting, and the other House's PDF is then a held day.
    pub async fn add_parliament_sittings<T>(
        &self,
        source: &T,
        parliament: &str,
        start: Option<chrono::NaiveDate>,
        end: Option<chrono::NaiveDate>,
    ) -> Result<NewParliamentSittings>
    where
        T: msingi::source::HansardPdfSource + msingi::source::TranscriptSource + ?Sized,
    {
        let run_id = self
            .store
            .start_ingestion_run(
                crate::parliament_sources::PARLIAMENT_SOURCE_KEY,
                serde_json::json!({
                    "operation": "parliament_new_sittings",
                    "parliament": parliament,
                    "start_date": start,
                    "end_date": end,
                    "dry_run": self.dry_run,
                }),
            )
            .await?;
        let mut held_sessions = match self.store.held_sitting_sessions().await {
            Ok(rows) => rows.into_iter().collect::<std::collections::HashSet<_>>(),
            Err(error) => {
                self.store
                    .finish_ingestion_run(run_id, &failed_before_discovery(&error.to_string()))
                    .await?;
                return Err(error);
            }
        };
        let attached: std::collections::HashSet<String> =
            match self.store.attached_parliament_pdf_keys().await {
                Ok(keys) => keys.into_iter().collect(),
                Err(error) => {
                    self.store
                        .finish_ingestion_run(run_id, &failed_before_discovery(&error.to_string()))
                        .await?;
                    return Err(error);
                }
            };
        let mut held: std::collections::HashSet<(String, chrono::NaiveDate)> = held_sessions
            .iter()
            .map(|(house, date, _)| (house.clone(), *date))
            .collect();
        // Parliament's listing for a parliament also carries the previous
        // one's last PDFs (the 13th's lists May and June 2022): never add a
        // sitting from before the parliament began.
        let start = start.max(msingi::dates::parliament_first_sitting(parliament));
        let mut run = RunAccumulator::default();
        let mut stats = NewParliamentSittings::default();
        for house in [msingi::House::NationalAssembly, msingi::House::Senate] {
            let crawl = match source.hansard_pdfs(house, parliament).await {
                Ok(crawl) => crawl,
                Err(error) => {
                    run.record_failure(&format!("{house} listing"), "fetch", &error);
                    continue;
                }
            };
            for listing in crawl.listings {
                if start.is_some_and(|start| listing.date < start)
                    || end.is_some_and(|end| listing.date > end)
                {
                    continue;
                }
                run.discovered += 1;
                let key = SittingSourceIdentity::parliament_pdf(&listing.pdf_url).external_key;
                if key.is_some_and(|key| attached.contains(&key)) {
                    stats.attached += 1;
                    run.record_already_ingested();
                    continue;
                }
                // A held day is skipped unless the listing names a session we
                // don't hold for it: mzalendo sometimes has only one of a
                // day's sittings (#202).
                if held.contains(&(house.to_string(), listing.date))
                    && listing.session_type.as_ref().is_none_or(|session| {
                        held_sessions.contains(&(house.to_string(), listing.date, session.clone()))
                    })
                {
                    stats.held_day += 1;
                    run.record_already_ingested();
                    continue;
                }
                let mut sitting = match source.transcript(&listing.pdf_url).await {
                    Ok(sitting) => sitting,
                    Err(error) => {
                        run.record_failure(&listing.pdf_url, "fetch_or_parse", &error);
                        continue;
                    }
                };
                // A joint sitting is listed under each House, so its PDF may
                // name neither the listing's House nor any one House.
                let house_matches =
                    sitting.house == listing.house || sitting.house == msingi::House::Joint;
                if !house_matches || sitting.date != listing.date {
                    let mismatch = format!(
                        "PDF records {} {}, the listing {} {}",
                        sitting.house, sitting.date, listing.house, listing.date
                    );
                    run.record_failure(&listing.pdf_url, "validate", &mismatch);
                    continue;
                }
                let day = (sitting.house.to_string(), sitting.date);
                if sitting.house != listing.house && held.contains(&day) {
                    // The other House's copy of a joint sitting already held
                    // or added: `parliament-sources` attaches this PDF to it.
                    stats.held_day += 1;
                    run.record_already_ingested();
                    continue;
                }
                // The PDF's start time decides the session; the listing's file
                // name only fills in when the PDF gives none (#202).
                if sitting.start_time.is_none()
                    && let Some(session) = listing.session_type.as_deref()
                {
                    sitting.session_type = session.to_owned();
                }
                // On a held day, a sitting is added only for a session its own
                // start time gives and we don't hold: never on a label alone.
                if held.contains(&day)
                    && (sitting
                        .start_time
                        .is_none_or(|time| time < crate::sessions::EARLIEST_SITTING)
                        || held_sessions.contains(&(
                            day.0.clone(),
                            day.1,
                            sitting.session_type.clone(),
                        )))
                {
                    stats.held_day += 1;
                    run.record_already_ingested();
                    continue;
                }
                let session_key = (day.0.clone(), day.1, sitting.session_type.clone());
                if self.dry_run {
                    held_sessions.insert(session_key);
                    held.insert(day);
                    stats.added += 1;
                    run.succeeded += 1;
                    continue;
                }
                match self.ingest_sitting(sitting, parliament).await {
                    Ok(_) => {
                        held_sessions.insert(session_key);
                        held.insert(day);
                        stats.added += 1;
                        run.succeeded += 1;
                    }
                    Err(error) => run.record_failure(&listing.pdf_url, "store", &error),
                }
            }
        }
        stats.failed = run.failed;
        let incomplete = run.is_incomplete();
        self.store
            .finish_ingestion_run(run_id, &run.completion())
            .await?;
        if incomplete {
            return Err(crate::IngestError::Incomplete {
                operation: "new parliament sittings".to_owned(),
                details: format!("{} PDF(s) failed", run.failed),
            });
        }
        Ok(stats)
    }

    /// Rebuild the speakers, bill mentions and topics of stored sittings
    /// from the transcripts already held, without fetching anything. Use it
    /// after changing extraction. Each sitting goes through the same
    /// reconciliation as an ingest, so unchanged rows stay as they are and
    /// changed ones mark their summaries stale.
    pub async fn reextract_sittings(
        &self,
        start: Option<chrono::NaiveDate>,
        end: Option<chrono::NaiveDate>,
    ) -> Result<IngestStats> {
        let run_id = self
            .store
            .start_ingestion_run(
                "mzalendo-current",
                serde_json::json!({
                    "operation": "reextract",
                    "start_date": start,
                    "end_date": end,
                    "dry_run": self.dry_run,
                }),
            )
            .await?;
        let stored = match self.store.stored_sitting_ids(start, end).await {
            Ok(stored) => stored,
            Err(error) => {
                self.store
                    .finish_ingestion_run(run_id, &failed_before_discovery(&error.to_string()))
                    .await?;
                return Err(error);
            }
        };
        let mut run = RunAccumulator {
            discovered: stored.len() as u64,
            ..Default::default()
        };
        let mut stats = IngestStats::default();
        for sitting_id in stored {
            let (parliament, raw) = match self.store.stored_sitting(sitting_id).await {
                Ok(Some((Some(parliament), raw))) => (parliament, raw),
                // Changed or removed since the ids were read.
                Ok(Some((None, _))) | Ok(None) => {
                    run.record_failure(
                        &sitting_id.to_string(),
                        "read_stored",
                        &"the sitting no longer holds a transcript and parliament",
                    );
                    continue;
                }
                Err(error) => {
                    run.record_failure(&sitting_id.to_string(), "read_stored", &error);
                    continue;
                }
            };
            let url = raw
                .get("url")
                .and_then(|url| url.as_str())
                .unwrap_or("(no url)")
                .to_string();
            let sitting: HansardSitting = match serde_json::from_value(raw) {
                Ok(sitting) => sitting,
                Err(error) => {
                    run.record_failure(&url, "parse_stored", &error);
                    continue;
                }
            };
            match self.ingest_sitting(sitting, &parliament).await {
                Ok(one) => {
                    run.succeeded += 1;
                    stats.add(&one);
                }
                Err(error) => run.record_failure(&url, "store", &error),
            }
        }
        stats.failed = run.failed as u32;
        let incomplete = run.is_incomplete();
        self.store
            .finish_ingestion_run(run_id, &run.completion())
            .await?;
        if incomplete {
            return Err(crate::IngestError::Incomplete {
                operation: "reextract".to_owned(),
                details: format!("{} sitting(s) failed", run.failed),
            });
        }
        Ok(stats)
    }

    /// Refresh every bill's stage from mzalendo's bill tracker: whether it is
    /// still moving through the House, passed, withdrawn, or signed into law,
    /// with the date and the journey. Hansard only ever shows debate stages,
    /// so the tracker is the only source for a bill's fate.
    ///
    /// Tracker bills we never debated cannot be matched and are recorded as
    /// skipped, not failures: Hansard is the limit of what we ingest.
    pub async fn ingest_bill_stages(&self, concurrency: usize) -> Result<u64> {
        let run_id = self
            .store
            .start_ingestion_run(
                "mzalendo-current",
                serde_json::json!({
                    "operation": "bill_stages", "dry_run": self.dry_run,
                }),
            )
            .await?;
        let bills = match self.store.list_bill_identities().await {
            Ok(bills) => bills,
            Err(error) => {
                self.store
                    .finish_ingestion_run(run_id, &failed_before_discovery(&error.to_string()))
                    .await?;
                return Err(error);
            }
        };
        let matcher = BillMatcher::new(bills);
        log::info!(
            "bill stages: matching against {} stored bills...",
            matcher.len()
        );

        let mut run = RunAccumulator::default();

        // The listing tells us its last page; asking past the end is a 404.
        const MAX_TRACKER_PAGES: u32 = 200;
        let mut tracked = Vec::new();
        let mut listing_failures = 0u64;
        let mut last_page = 1u32;
        let mut page = 1u32;
        while page <= last_page && page <= MAX_TRACKER_PAGES {
            match self.scraper.list_tracker_bills(page).await {
                Ok(result) if result.entries.is_empty() => break,
                Ok(result) => {
                    last_page = result.last_page.max(page);
                    tracked.extend(result.entries);
                }
                Err(error) => {
                    run.record_failure(&format!("tracker page {page}"), "fetch", &error);
                    listing_failures += 1;
                }
            }
            page += 1;
        }
        run.discovered = tracked.len() as u64 + listing_failures;

        let mut matched = Vec::new();
        for entry in tracked {
            match matcher.find(entry.bill_number.as_deref(), &entry.name, entry.year) {
                Some(bill_id) => matched.push((bill_id, entry)),
                None => run.record_unmatched(&entry),
            }
        }

        // Two tracker rows can land on the same stored bill when our row has
        // no number and no year to tell two years' namesakes apart. Neither
        // row can be trusted then, so both are dropped and the bill keeps
        // whatever it had rather than borrowing a stranger's stage.
        let (matched, ambiguous) = drop_ambiguous(matched);
        for entry in &ambiguous {
            run.record_unmatched(entry);
        }

        log::info!(
            "bill stages: {} tracked, {} matched, {} not in Hansard",
            run.discovered,
            matched.len(),
            run.skipped
        );

        let mut kinds: std::collections::BTreeMap<&'static str, usize> =
            std::collections::BTreeMap::new();
        for chunk in matched.chunks(concurrency.max(1)) {
            let fetches: Vec<_> = chunk
                .iter()
                .map(|(bill_id, entry)| async move {
                    let result = self.scraper.get_tracker_bill(&entry.tracker_url).await;
                    (*bill_id, entry, result)
                })
                .collect();

            for (bill_id, listing, result) in futures::future::join_all(fetches).await {
                match result {
                    Ok(detail) => {
                        *kinds.entry(detail.stage_kind.as_str()).or_default() += 1;
                        let stored = if self.dry_run {
                            Ok(())
                        } else {
                            self.store.store_bill_tracker(bill_id, &detail).await
                        };
                        match stored {
                            Ok(()) => run.succeeded += 1,
                            Err(error) => run.record_failure(&detail.tracker_url, "store", &error),
                        }
                    }
                    Err(error) => {
                        run.record_failure(&listing.tracker_url, "fetch_or_parse", &error)
                    }
                }
            }
        }

        // Stage data is entirely tracker-derived, so anything this complete
        // walk did not refresh is gone from the tracker. A partial walk keeps
        // what it has rather than wiping rows it never looked at.
        let mut cleared = 0u64;
        if listing_failures == 0 && !self.dry_run {
            let keep: Vec<uuid::Uuid> = matched.iter().map(|(id, _)| *id).collect();
            match self.store.clear_stale_bill_stages(&keep).await {
                Ok(count) => cleared = count,
                Err(error) => run
                    .operation_errors
                    .push(format!("clear stale bill stages: {error}")),
            }
        }

        let incomplete = run.is_incomplete();
        self.store
            .finish_ingestion_run(run_id, &run.completion())
            .await?;
        log::info!(
            "bill stages: {} refreshed {:?}, {} unmatched, {} stale cleared, {} failed",
            run.succeeded,
            kinds,
            run.skipped,
            cleared,
            run.failed
        );
        if incomplete {
            return Err(crate::IngestError::Incomplete {
                operation: "bill stages".to_owned(),
                details: format!("{} tracker page(s) failed", run.failed),
            });
        }
        Ok(run.succeeded)
    }

    /// Record the parliament.go.ke file each bill's tracker page links: the
    /// bill's own text for most bills, the Bills Tracker PDF for the rest.
    ///
    /// Only bills whose link is missing or older than
    /// [`DOCUMENT_REFRESH_DAYS`] are fetched, so a nightly run after the first
    /// walk is cheap.
    pub async fn ingest_bill_documents(&self, concurrency: usize) -> Result<u64> {
        let run_id = self
            .store
            .start_ingestion_run(
                "mzalendo-current",
                serde_json::json!({
                    "operation": "bill_documents", "dry_run": self.dry_run,
                }),
            )
            .await?;
        let bills = match self
            .store
            .list_bills_needing_documents(DOCUMENT_REFRESH_DAYS)
            .await
        {
            Ok(bills) => bills,
            Err(error) => {
                self.store
                    .finish_ingestion_run(run_id, &failed_before_discovery(&error.to_string()))
                    .await?;
                return Err(error);
            }
        };
        let mut run = RunAccumulator {
            discovered: bills.len() as u64,
            ..RunAccumulator::default()
        };
        log::info!(
            "bill documents: checking {} bill(s) whose link is missing or stale...",
            bills.len()
        );

        let mut kinds: std::collections::BTreeMap<&'static str, usize> =
            std::collections::BTreeMap::new();
        for chunk in bills.chunks(concurrency.max(1)) {
            let fetches: Vec<_> = chunk
                .iter()
                .map(|(bill_id, tracker_url)| async move {
                    let result = self.scraper.get_tracker_bill(tracker_url).await;
                    (*bill_id, tracker_url, result)
                })
                .collect();

            for (bill_id, tracker_url, result) in futures::future::join_all(fetches).await {
                match result {
                    Ok(detail) => {
                        let kind = detail
                            .document
                            .as_ref()
                            .map(|document| document.kind.as_str())
                            .unwrap_or("none");
                        *kinds.entry(kind).or_default() += 1;
                        let stored = if self.dry_run {
                            Ok(())
                        } else {
                            self.store
                                .store_bill_document(bill_id, detail.document.as_ref())
                                .await
                        };
                        match stored {
                            Ok(()) => run.succeeded += 1,
                            Err(error) => run.record_failure(tracker_url, "store", &error),
                        }
                    }
                    Err(error) => run.record_failure(tracker_url, "fetch_or_parse", &error),
                }
            }
        }

        let incomplete = run.is_incomplete();
        self.store
            .finish_ingestion_run(run_id, &run.completion())
            .await?;
        log::info!(
            "bill documents: {} checked {:?}, {} failed",
            run.succeeded,
            kinds,
            run.failed
        );
        if incomplete {
            return Err(crate::IngestError::Incomplete {
                operation: "bill documents".to_owned(),
                details: format!("{} bill(s) failed", run.failed),
            });
        }
        Ok(run.succeeded)
    }

    /// Correct bill names that Hansard handed us as section headings, and fold
    /// the duplicate rows they created into one bill each.
    ///
    /// The transcript names a bill by the day's agenda ("Message Passage Of The
    /// Finance Bill"), so one bill arrives under several names. The tracker
    /// page states the official title; where it agrees with what we have, it
    /// wins. A name only changes when the cleaner can explain it, and two rows
    /// only merge when nothing contradicts them being one bill, so a bad plan
    /// leaves names alone rather than inventing them.
    pub async fn ingest_bill_names(&self, concurrency: usize) -> Result<u64> {
        let run_id = self
            .store
            .start_ingestion_run(
                "mzalendo-current",
                serde_json::json!({
                    "operation": "bill_names", "dry_run": self.dry_run,
                }),
            )
            .await?;
        let bills = match self.store.list_bills_for_naming().await {
            Ok(bills) => bills,
            Err(error) => {
                self.store
                    .finish_ingestion_run(run_id, &failed_before_discovery(&error.to_string()))
                    .await?;
                return Err(error);
            }
        };

        // A bill's title comes from its own tracker page. Bills without one
        // still take part in the plan, but only their transcript name can be
        // cleaned.
        let due: Vec<_> = bills
            .iter()
            .filter(|bill| {
                bill.tracker_url.is_some()
                    && bill.name_checked_at.is_none_or(|checked| {
                        checked < chrono::Utc::now() - chrono::Duration::days(NAME_REFRESH_DAYS)
                    })
            })
            .collect();

        let mut run = RunAccumulator {
            discovered: bills.len() as u64,
            ..RunAccumulator::default()
        };
        log::info!(
            "bill names: {} bill(s) on record, reading {} tracker page(s)...",
            bills.len(),
            due.len()
        );

        let mut official: std::collections::HashMap<Uuid, OfficialTitle> =
            std::collections::HashMap::new();
        let mut checked: Vec<Uuid> = Vec::with_capacity(due.len());
        for chunk in due.chunks(concurrency.max(1)) {
            let fetches: Vec<_> = chunk
                .iter()
                .map(|bill| async move {
                    let url = bill.tracker_url.clone().unwrap_or_default();
                    let result = self.scraper.get_tracker_bill(&url).await;
                    (bill.id, url, result)
                })
                .collect();

            for (bill_id, tracker_url, result) in futures::future::join_all(fetches).await {
                match result {
                    Ok(entry) => {
                        checked.push(bill_id);
                        official.insert(
                            bill_id,
                            OfficialTitle {
                                name: entry.name,
                                number: entry.bill_number,
                            },
                        );
                    }
                    Err(error) => run.record_failure(&tracker_url, "fetch_or_parse", &error),
                }
            }
        }

        // A title missing from the plan could let two bills merge on a name
        // that was only a heading, so a failed page stops the run.
        if run.failed > 0 {
            run.skipped = run.discovered.saturating_sub(run.failed);
            self.store
                .finish_ingestion_run(run_id, &run.completion())
                .await?;
            return Err(crate::IngestError::Incomplete {
                operation: "bill names".to_owned(),
                details: format!("{} tracker page(s) failed; no names changed", run.failed),
            });
        }

        let plan = crate::bill_name::plan_names(&bills, &official);
        for (current, wanted) in &plan.unresolved {
            log::warn!("bill names: cannot rename '{current}' to '{wanted}': name taken");
        }

        if self.dry_run {
            for rename in &plan.renames {
                log::info!(
                    "bill names: would rename {} -> {}",
                    bills
                        .iter()
                        .find(|bill| bill.id == rename.bill_id)
                        .map(|bill| bill.name.as_str())
                        .unwrap_or("?"),
                    rename.name
                );
            }
            for merge in &plan.merges {
                log::info!(
                    "bill names: would merge {} into {}",
                    bills
                        .iter()
                        .find(|bill| bill.id == merge.duplicate)
                        .map(|bill| bill.name.as_str())
                        .unwrap_or("?"),
                    bills
                        .iter()
                        .find(|bill| bill.id == merge.survivor)
                        .map(|bill| bill.name.as_str())
                        .unwrap_or("?")
                );
            }
            log::info!(
                "bill names: dry run, would rename {} and merge {} of {} bill(s)",
                plan.renames.len(),
                plan.merges.len(),
                bills.len()
            );
        } else {
            // The plan is applied in one transaction, so a failure leaves
            // every bill as it was and the whole run failed.
            let (renamed, merged) = match self.store.apply_bill_names(&plan, &checked).await {
                Ok(counts) => counts,
                Err(error) => {
                    run.record_failure("bill names plan", "apply", &error);
                    run.failed = run.discovered;
                    self.store
                        .finish_ingestion_run(run_id, &run.completion())
                        .await?;
                    return Err(error);
                }
            };
            log::info!(
                "bill names: {} renamed, {} merged, {} bill(s) on record",
                renamed,
                merged,
                bills.len() as u64 - merged
            );
        }

        run.succeeded = run.discovered;
        self.store
            .finish_ingestion_run(run_id, &run.completion())
            .await?;
        Ok(run.succeeded)
    }
}

/// How long a stored document link is trusted before it is looked up again.
/// A bill's page rarely changes, so this is a cheap periodic refresh.
const DOCUMENT_REFRESH_DAYS: i64 = 30;

/// How long a tracker title is trusted before the page is read again. Names
/// change less often than stages, so the check is cheap and infrequent.
const NAME_REFRESH_DAYS: i64 = 30;

/// What `add_parliament_sittings` did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct NewParliamentSittings {
    /// New sittings read from Parliament's PDFs.
    pub added: u64,
    /// PDFs already attached to a sitting.
    pub attached: u64,
    /// PDFs for a House and day we hold a sitting for, left to
    /// `parliament-sources`.
    pub held_day: u64,
    pub failed: u64,
}

impl std::fmt::Display for NewParliamentSittings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "added={} attached={} held_day={} failed={}",
            self.added, self.attached, self.held_day, self.failed
        )
    }
}

/// What `ingest_parliament_transcripts` did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ParliamentTranscriptStats {
    /// The PDF read the same as the held transcript; only the source changed.
    pub same: u64,
    /// The PDF's transcript replaced a different held one.
    pub replaced: u64,
    /// Already read from Parliament.
    pub already: u64,
    pub failed: u64,
}

impl std::fmt::Display for ParliamentTranscriptStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "same={} replaced={} already={} failed={}",
            self.same, self.replaced, self.already, self.failed
        )
    }
}

/// Give a transcript read from Parliament's PDF what only the held one
/// has: the session label the listing gave, the page summary, and the
/// speakers' profile links from mzalendo's page.
fn carry_over(sitting: &mut HansardSitting, held: &HansardSitting) {
    if !held.session_type.trim().is_empty() {
        sitting.session_type = held.session_type.clone();
    }
    if sitting.summary.is_none() {
        sitting.summary = held.summary.clone();
    }
    if sitting.sentiment.is_none() {
        sitting.sentiment = held.sentiment.clone();
    }
    let mut links: HashMap<&str, &str> = HashMap::new();
    for contribution in contributions(held) {
        if let Some(url) = contribution.speaker_url.as_deref() {
            links
                .entry(contribution.speaker_name.as_str())
                .or_insert(url);
        }
    }
    for section in &mut sitting.sections {
        let subsections = section
            .subsections
            .iter_mut()
            .flat_map(|subsection| subsection.contributions.iter_mut());
        for contribution in section.contributions.iter_mut().chain(subsections) {
            if contribution.speaker_url.is_none()
                && let Some(url) = links.get(contribution.speaker_name.as_str())
            {
                contribution.speaker_url = Some((*url).to_owned());
            }
        }
    }
}

fn contributions(sitting: &HansardSitting) -> impl Iterator<Item = &msingi::Contribution> {
    sitting.sections.iter().flat_map(|section| {
        section.contributions.iter().chain(
            section
                .subsections
                .iter()
                .flat_map(|subsection| subsection.contributions.iter()),
        )
    })
}

fn words(sitting: &HansardSitting) -> usize {
    contributions(sitting)
        .map(|contribution| contribution.content.split_whitespace().count())
        .sum()
}

/// Whether two transcripts say the same thing, section by section.
fn same_transcript(a: &HansardSitting, b: &HansardSitting) -> bool {
    serde_json::to_value(&a.sections).ok() == serde_json::to_value(&b.sections).ok()
}

#[derive(Debug, Default)]
struct RunAccumulator {
    discovered: u64,
    succeeded: u64,
    skipped: u64,
    failed: u64,
    already_ingested: u64,
    unsupported: Vec<serde_json::Value>,
    unmatched: Vec<serde_json::Value>,
    failures: Vec<serde_json::Value>,
    operation_errors: Vec<String>,
    speakers_linked: u64,
}

impl RunAccumulator {
    fn record_already_ingested(&mut self) {
        self.skipped += 1;
        self.already_ingested += 1;
    }

    fn record_unsupported(&mut self, listing: &HansardListing) {
        self.skipped += 1;
        self.unsupported.push(serde_json::json!({
            "reason": "unsupported_external_pdf",
            "url": listing.url,
            "title": listing.title,
        }));
    }

    fn unsupported_count(&self) -> u64 {
        self.unsupported.len() as u64
    }

    /// A bill the tracker knows but Hansard never debated. Expected, so it is
    /// skipped rather than failed, and the name is kept for audit.
    fn record_unmatched(&mut self, entry: &msingi::BillTrackerEntry) {
        self.skipped += 1;
        self.unmatched.push(serde_json::json!({
            "reason": "not_in_hansard",
            "name": entry.name,
            "bill_number": entry.bill_number,
            "tracker_url": entry.tracker_url,
        }));
    }

    fn record_failure(&mut self, item: &str, stage: &str, error: &impl std::fmt::Display) {
        // Logged as it happens: the run row only shows failures once the run
        // finishes, and a long run can fail every item for hours unseen.
        log::warn!("{stage} failed for {item}: {error}");
        self.failed += 1;
        self.failures.push(serde_json::json!({
            "item": item,
            "stage": stage,
            "error": error.to_string(),
        }));
    }

    fn is_incomplete(&self) -> bool {
        self.failed > 0 || !self.unsupported.is_empty() || !self.operation_errors.is_empty()
    }

    fn completion(&self) -> IngestionRunCompletion {
        let status = if !self.is_incomplete() {
            IngestionRunStatus::Succeeded
        } else if self.discovered > 0 && self.failed == self.discovered {
            IngestionRunStatus::Failed
        } else {
            IngestionRunStatus::Partial
        };
        let error_message = self.is_incomplete().then(|| {
            format!(
                "{} failed, {} unsupported, {} operation errors",
                self.failed,
                self.unsupported.len(),
                self.operation_errors.len()
            )
        });
        IngestionRunCompletion {
            status,
            discovered: self.discovered,
            processed: self.succeeded + self.skipped + self.failed,
            succeeded: self.succeeded,
            skipped: self.skipped,
            failed: self.failed,
            error_message,
            error_metadata: serde_json::json!({
                "already_ingested_count": self.already_ingested,
                "unsupported_count": self.unsupported_count(),
                "unsupported": self.unsupported,
                "unmatched_count": self.unmatched.len(),
                "unmatched": self.unmatched,
                "failures": self.failures,
                "operation_errors": self.operation_errors,
                "speakers_linked_count": self.speakers_linked,
            }),
        }
    }
}

fn failed_before_discovery(error: &str) -> IngestionRunCompletion {
    IngestionRunCompletion {
        status: IngestionRunStatus::Failed,
        discovered: 0,
        processed: 0,
        succeeded: 0,
        skipped: 0,
        failed: 0,
        error_message: Some(error.to_owned()),
        error_metadata: serde_json::json!({ "failures": [{
            "stage": "discovery",
            "error": error,
        }]}),
    }
}

fn source_key(source: DataSource) -> &'static str {
    match source {
        DataSource::MzalendoCurrent => "mzalendo-current",
        DataSource::MzalendoArchive => "mzalendo-archive",
        DataSource::Parliament => crate::parliament_sources::PARLIAMENT_SOURCE_KEY,
    }
}

fn sitting_source_keys(options: &SittingListOptions) -> Vec<&'static str> {
    let cutoff = chrono::NaiveDate::from_ymd_opt(2013, 3, 28).expect("valid cutoff");
    match (options.start_date, options.end_date) {
        (_, Some(end)) if end < cutoff => vec!["mzalendo-archive"],
        (Some(start), _) if start >= cutoff => vec!["mzalendo-current"],
        (None, None) => vec!["mzalendo-current"],
        _ => vec!["mzalendo-archive", "mzalendo-current"],
    }
}

fn is_ingested_listing(listing: &HansardListing, ingested: &[SittingSourceIdentity]) -> bool {
    let identity = SittingSourceIdentity::from_observation(listing.source, &listing.url);
    ingested.iter().any(|stored| {
        stored.source_key == identity.source_key
            && (identity.external_key.is_some() && stored.external_key == identity.external_key
                || stored.normalized_url == identity.normalized_url)
    })
}

#[cfg(test)]
fn filter_ingested_listings(
    listings: Vec<HansardListing>,
    ingested: &[SittingSourceIdentity],
) -> Vec<HansardListing> {
    listings
        .into_iter()
        .filter(|listing| !is_ingested_listing(listing, ingested))
        .collect()
}

#[derive(Debug, Default)]
pub struct IngestStats {
    pub ingested: u32,
    pub skipped: u32,
    pub failed: u32,
    pub bills_found: u32,
    pub topics_found: u32,
    pub speakers_found: u32,
    pub speakers_linked: u32,
}

impl IngestStats {
    fn add(&mut self, other: &Self) {
        self.ingested += other.ingested;
        self.skipped += other.skipped;
        self.failed += other.failed;
        self.bills_found += other.bills_found;
        self.topics_found += other.topics_found;
        self.speakers_found += other.speakers_found;
        self.speakers_linked += other.speakers_linked;
    }
}

impl std::fmt::Display for IngestStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ingested={} skipped={} failed={} bills={} topics={} speakers={} speakers_linked={}",
            self.ingested,
            self.skipped,
            self.failed,
            self.bills_found,
            self.topics_found,
            self.speakers_found,
            self.speakers_linked
        )
    }
}

fn normalise_url(url: &str) -> String {
    let u = url.trim();
    if u.ends_with('/') {
        u.to_string()
    } else {
        format!("{u}/")
    }
}

#[cfg(test)]
mod tests {
    use chrono::NaiveDate;
    use msingi::{DataSource, HansardListing, HansardListingKind, HansardSitting, House};

    use super::{
        RunAccumulator, SittingSourceIdentity, carry_over, filter_ingested_listings,
        same_transcript,
    };

    fn listing(source: DataSource, url: &str) -> HansardListing {
        HansardListing {
            house: House::NationalAssembly,
            date: NaiveDate::from_ymd_opt(2026, 2, 12).unwrap(),
            url: url.to_owned(),
            title: "Sitting".to_owned(),
            session_type: Some("Afternoon Sitting".to_owned()),
            start_time: None,
            end_time: None,
            source,
            kind: HansardListingKind::Transcript,
        }
    }

    #[test]
    fn skip_logic_matches_current_alias_by_external_key_before_url() {
        let ingested = [SittingSourceIdentity::from_observation(
            DataSource::MzalendoCurrent,
            "https://mzalendo.com/democracy-tools/hansard/thursday-12th-february-2026-afternoon-sitting-2438/",
        )];
        let listings = vec![
            listing(
                DataSource::MzalendoCurrent,
                "/democracy-tools/hansard/document/2438/",
            ),
            listing(
                DataSource::MzalendoCurrent,
                "/democracy-tools/hansard/document/3096/",
            ),
        ];

        let remaining = filter_ingested_listings(listings, &ingested);
        assert_eq!(remaining.len(), 1);
        assert!(remaining[0].url.contains("3096"));
    }

    #[test]
    fn skip_logic_keeps_source_namespaces_separate() {
        let ingested = [SittingSourceIdentity::from_observation(
            DataSource::MzalendoArchive,
            "https://info.mzalendo.com/hansard/sitting/senate/2020-12-29-14-30-00",
        )];
        let listings = vec![listing(
            DataSource::MzalendoCurrent,
            "/democracy-tools/hansard/document/00/",
        )];

        assert_eq!(filter_ingested_listings(listings, &ingested).len(), 1);
    }

    fn pdf_sitting(sections: serde_json::Value) -> HansardSitting {
        serde_json::from_value(serde_json::json!({
            "house": "national_assembly",
            "date": "2026-10-22",
            "url": "https://www.parliament.go.ke/sites/default/files/2026-10/x.pdf",
            "session_type": "",
            "sections": sections,
            "source": "https://www.parliament.go.ke",
            "day_of_week": null, "start_time": null, "end_time": null,
            "parliament_number": null, "session_number": null,
            "speaker_in_chair": null, "summary": null, "sentiment": null,
            "pdf_url": null
        }))
        .expect("valid sitting")
    }

    fn one_speech(url: Option<&str>) -> serde_json::Value {
        serde_json::json!([{
            "section_type": "BILLS",
            "subsections": [{"title": "THE X BILL", "contributions": [{
                "speaker_name": "Hon. Junet Mohamed (Suna East, ODM)",
                "speaker_role": null,
                "speaker_url": url,
                "content": "I beg to move.",
                "procedural_notes": []
            }]}],
            "contributions": []
        }])
    }

    #[test]
    fn parliament_transcripts_keep_what_only_mzalendo_has() {
        let mut held = pdf_sitting(one_speech(Some("/mps-performance/x/junet-mohamed/")));
        held.source = DataSource::MzalendoCurrent;
        held.session_type = "Afternoon Sitting".to_owned();
        held.summary = Some("page summary".to_owned());
        let mut from_pdf = pdf_sitting(one_speech(None));
        carry_over(&mut from_pdf, &held);
        assert_eq!(from_pdf.session_type, "Afternoon Sitting");
        assert_eq!(from_pdf.summary.as_deref(), Some("page summary"));
        assert_eq!(from_pdf.source, DataSource::Parliament);
        // With the links carried over, the two transcripts are the same.
        assert!(same_transcript(&from_pdf, &held));
    }

    #[test]
    fn a_different_pdf_transcript_is_not_the_same() {
        let held = pdf_sitting(one_speech(None));
        let mut from_pdf = pdf_sitting(one_speech(None));
        from_pdf.sections[0].subsections[0].contributions[0].content = "I second.".to_owned();
        assert!(!same_transcript(&from_pdf, &held));
    }

    #[test]
    fn already_ingested_and_unsupported_outcomes_are_not_conflated() {
        let mut run = RunAccumulator {
            discovered: 910,
            ..Default::default()
        };
        for _ in 0..909 {
            run.record_already_ingested();
        }
        let mut pdf = listing(
            DataSource::MzalendoCurrent,
            "https://www.parliament.go.ke/hansard.pdf",
        );
        pdf.kind = HansardListingKind::ExternalPdf;
        run.record_unsupported(&pdf);

        let completion = run.completion();
        assert_eq!(completion.status.as_str(), "partial");
        assert_eq!(completion.processed, 910);
        assert_eq!(completion.skipped, 910);
        assert_eq!(
            completion.error_message.as_deref(),
            Some("0 failed, 1 unsupported, 0 operation errors")
        );
        assert_eq!(completion.error_metadata["already_ingested_count"], 909);
        assert_eq!(completion.error_metadata["unsupported_count"], 1);
        assert!(completion.validate().is_ok());
    }

    #[test]
    fn all_already_ingested_outcomes_succeed() {
        let mut run = RunAccumulator {
            discovered: 909,
            ..Default::default()
        };
        for _ in 0..909 {
            run.record_already_ingested();
        }

        let completion = run.completion();
        assert_eq!(completion.status.as_str(), "succeeded");
        assert_eq!(completion.processed, 909);
        assert_eq!(completion.skipped, 909);
        assert_eq!(completion.succeeded, 0);
        assert_eq!(completion.error_message, None);
        assert_eq!(completion.error_metadata["already_ingested_count"], 909);
        assert_eq!(completion.error_metadata["unsupported_count"], 0);
        assert!(completion.validate().is_ok());
    }
}
