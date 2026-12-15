use chrono::{NaiveDate, Timelike};
use clap::{Args, Parser, Subcommand, ValueEnum};
use futures::future;
use msingi::MzalendoHansardScraper;
use msingi_ingest::{
    DataStore, IngestPipeline, StorageVerdict,
    enricher::{
        ChatCompletionsSummarizer,
        guard::{BatchGuard, StopReason, fetch_with_retry},
        prompts,
    },
    metrics::{MetricsSink, NoopSink, prometheus::PrometheusPushSink},
    postgres::PostgresStore,
    summarize::{Summarizer, SummaryContext},
};
use std::sync::Arc;
use std::{fmt::Display, process};

#[derive(Parser)]
#[command(
    name = "msingi-pipeline",
    about = "msingi data pipeline for ingesting and enriching hansard data"
)]
struct Cli {
    #[arg(
        long,
        default_value = "postgres://msingi:msingi@localhost:5432/msingi",
        env = "DATABASE_URL",
        help = "PostgreSQL connection string"
    )]
    database_url: String,

    /// Prometheus pushgateway URL. When set, pipeline metrics are pushed after
    /// each batch. Omitting this flag disables metrics; ingestion is unaffected.
    #[arg(long, env = "METRICS_URL")]
    metrics_url: Option<String>,

    /// The database plan's disk limit in megabytes (500 on Supabase's free
    /// plan). From 80% of it, every run logs a warning, as a GitHub Actions
    /// annotation too, so the database is not found full when writes stop.
    /// Empty means unset, as an unset Actions variable passes it.
    #[arg(long, env = "DB_SIZE_LIMIT_MB")]
    db_size_limit_mb: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Scrape and store parliamentary sittings and members
    Ingest(IngestCmd),
    /// Generate AI summaries for bills, topics, and sittings
    Enrich(EnrichCmd),
    /// Attach the Hansard PDFs Parliament lists on parliament.go.ke to the
    /// sittings they record. Needs no LLM.
    ParliamentSources(ParliamentSourcesCmd),
    /// Rebuild speakers, bill mentions and topics from the transcripts
    /// already stored, without fetching anything. Use after changing
    /// extraction.
    Reextract(ReextractCmd),
    /// Make Parliament's own PDF the transcript of each held sitting it is
    /// attached to (run parliament-sources first). Needs no LLM.
    ParliamentTranscripts(ParliamentTranscriptsCmd),
    /// Fold each joint sitting's copies (mzalendo files one under each
    /// House) into one sitting per day, labelled joint. Needs no LLM.
    MergeJointSittings(MergeJointSittingsCmd),
    /// Relabel each sitting's session from its start time, and fold the
    /// sittings that then share a House, day and session into one (#202).
    /// Needs no LLM.
    FixSessions(FixSessionsCmd),
    /// Give every bill its own page and every page one bill: split pages
    /// that held several bills of one name, gather a bill spread over
    /// several pages, and take each sponsor from the bill's movers (#213).
    /// Reads the stored transcripts; needs no LLM.
    FixBills(FixBillsCmd),
    /// Link each committee report to the bill its title names (#221).
    /// The committees refresh does this too; run it after bills change.
    /// Needs no LLM.
    LinkCommitteeReports(LinkCommitteeReportsCmd),
}

#[derive(Args)]
struct LinkCommitteeReportsCmd {
    /// Count what would change without changing anything
    #[arg(long)]
    dry_run: bool,
}

impl LinkCommitteeReportsCmd {
    async fn run(&self, store: &PostgresStore) {
        match store.link_committee_reports(self.dry_run).await {
            Ok(links) => log::info!("link-committee-reports: {links}"),
            Err(error) => {
                log::error!("link-committee-reports failed: {error}");
                process::exit(1);
            }
        }
    }
}

#[derive(Args)]
struct FixBillsCmd {
    /// List what would change without changing anything
    #[arg(long)]
    dry_run: bool,
}

impl FixBillsCmd {
    async fn run(&self, store: &PostgresStore) {
        match store.fix_bills(self.dry_run).await {
            Ok(report) => {
                for line in &report.details {
                    log::info!("fix-bills: {line}");
                }
                log::info!("fix-bills: {report}");
            }
            Err(error) => {
                log::error!("fix-bills failed: {error}");
                process::exit(1);
            }
        }
    }
}

#[derive(Args)]
struct FixSessionsCmd {
    /// List what would change without changing anything
    #[arg(long)]
    dry_run: bool,
}

impl FixSessionsCmd {
    async fn run(&self, store: &PostgresStore) {
        let mut held = match store.held_sessions().await {
            Ok(held) => held,
            Err(error) => {
                log::error!("fix-sessions failed: {error}");
                process::exit(1);
            }
        };
        let candidates = msingi_ingest::sessions::fold_candidates(&held);
        let openings = match store.opening_fingerprints(&candidates).await {
            Ok(openings) => openings,
            Err(error) => {
                log::error!("fix-sessions failed: {error}");
                process::exit(1);
            }
        };
        for row in &mut held {
            row.opening = openings.get(&row.id).cloned();
        }
        let plan = msingi_ingest::sessions::plan_session_repairs(&held);
        for fold in &plan.folds {
            log::info!(
                "fix-sessions: {} {} {} keeps {}, folds in {:?}",
                fold.date,
                fold.house,
                fold.session_type,
                fold.survivor,
                fold.duplicates
            );
        }
        for relabel in &plan.relabels {
            log::info!(
                "fix-sessions: {} {} {}: {} -> {}",
                relabel.date,
                relabel.house,
                relabel.id,
                relabel.from,
                relabel.to
            );
        }
        for review in &plan.review {
            log::warn!(
                "fix-sessions: {} {} {}: {} and {:?} share a session but open differently; left apart for review",
                review.date,
                review.house,
                review.session_type,
                review.survivor,
                review.duplicates
            );
        }
        for id in &plan.unclear {
            log::warn!("fix-sessions: {id} has a start time too early to be real; left as it is");
        }
        let folded: usize = plan.folds.iter().map(|fold| fold.duplicates.len()).sum();
        let summary = format!(
            "fix-sessions: {} relabelled, {folded} copie(s) folded into {} sitting(s), {} to review, {} unclear",
            plan.relabels.len(),
            plan.folds.len(),
            plan.review.len(),
            plan.unclear.len()
        );
        if self.dry_run {
            log::info!("{summary} (dry run, nothing changed)");
            return;
        }
        if let Err(error) = store.apply_session_repairs(&plan).await {
            log::error!("fix-sessions failed: {error}");
            process::exit(1);
        }
        log::info!("{summary}");
    }
}

#[derive(Args)]
struct MergeJointSittingsCmd {
    /// List what would be merged without changing anything
    #[arg(long)]
    dry_run: bool,
}

impl MergeJointSittingsCmd {
    async fn run(&self, store: &PostgresStore) {
        match store.merge_joint_sittings(self.dry_run).await {
            Ok(merges) => {
                for merge in &merges {
                    log::info!(
                        "merge-joint-sittings: {} keeps {}, folds in {:?}",
                        merge.date,
                        merge.survivor,
                        merge.duplicates
                    );
                }
                let folded: usize = merges.iter().map(|merge| merge.duplicates.len()).sum();
                log::info!(
                    "merge-joint-sittings: {} joint sitting(s), {folded} copie(s) folded in{}",
                    merges.len(),
                    if self.dry_run {
                        " (dry run, nothing changed)"
                    } else {
                        ""
                    }
                );
            }
            Err(error) => {
                log::error!("merge-joint-sittings failed: {error}");
                process::exit(1);
            }
        }
    }
}

#[derive(Args)]
struct ParliamentTranscriptsCmd {
    /// Parliament whose sittings to read
    #[arg(long, default_value = "13th-parliament")]
    parliament: String,

    /// Also add the sittings only Parliament lists: PDFs for a House and day
    /// we hold no sitting for. Limit it with --start-date and --end-date.
    #[arg(long)]
    add_missing: bool,

    /// With --add-missing, only PDFs from this date (YYYY-MM-DD)
    #[arg(long)]
    start_date: Option<NaiveDate>,

    /// With --add-missing, only PDFs up to this date (YYYY-MM-DD)
    #[arg(long)]
    end_date: Option<NaiveDate>,

    /// Read again the sittings already taken from Parliament's PDF, after
    /// a parser fix
    #[arg(long)]
    reparse: bool,

    /// A file of PDF URLs to leave out, one per line (lines starting with #
    /// are ignored): those a stopped --reparse already read, so a restart
    /// carries on where it stopped, or PDFs the parser can't read yet
    /// (crates/msingi-ingest/known-unreadable-pdfs.txt)
    #[arg(long, value_name = "FILE")]
    skip: Option<std::path::PathBuf>,

    /// Read and compare without writing
    #[arg(long)]
    dry_run: bool,
}

impl ParliamentTranscriptsCmd {
    /// Read each held sitting's transcript from Parliament's PDF, and with
    /// `--add-missing` add the sittings only Parliament lists. Exits non-zero
    /// if either step fails.
    async fn run(&self, pipeline: &IngestPipeline<PostgresStore>) {
        let scraper = msingi::parliament::ParliamentScraper::new().unwrap_or_else(|e| {
            log::error!("parliament-transcripts: could not build the scraper: {e}");
            process::exit(1);
        });
        let skip: std::collections::HashSet<String> = match &self.skip {
            None => Default::default(),
            Some(path) => match std::fs::read_to_string(path) {
                Ok(text) => text
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty() && !line.starts_with('#'))
                    .map(str::to_owned)
                    .collect(),
                Err(e) => {
                    log::error!(
                        "parliament-transcripts: could not read {}: {e}",
                        path.display()
                    );
                    process::exit(1);
                }
            },
        };
        let mut failed = false;
        match pipeline
            .ingest_parliament_transcripts(&scraper, &self.parliament, self.reparse, &skip)
            .await
        {
            Ok(stats) => log::info!("parliament-transcripts: {stats}"),
            Err(error) => {
                log::error!("parliament-transcripts failed: {error}");
                failed = true;
            }
        }
        if self.add_missing {
            match pipeline
                .add_parliament_sittings(&scraper, &self.parliament, self.start_date, self.end_date)
                .await
            {
                Ok(stats) => log::info!("parliament-transcripts: new sittings: {stats}"),
                Err(error) => {
                    log::error!("parliament-transcripts: new sittings failed: {error}");
                    failed = true;
                }
            }
        }
        if failed {
            process::exit(1);
        }
    }
}

#[derive(Args)]
struct ReextractCmd {
    /// Only sittings from this date (YYYY-MM-DD)
    #[arg(long)]
    start_date: Option<NaiveDate>,

    /// Only sittings up to this date (YYYY-MM-DD)
    #[arg(long)]
    end_date: Option<NaiveDate>,

    /// Extract and report without writing
    #[arg(long)]
    dry_run: bool,
}

impl ReextractCmd {
    /// Rebuild speakers, bill mentions and topics from the stored transcripts,
    /// fetching nothing. Exits non-zero on failure.
    async fn run(&self, pipeline: &IngestPipeline<PostgresStore>) {
        match pipeline
            .reextract_sittings(self.start_date, self.end_date)
            .await
        {
            Ok(stats) => log::info!("Reextract: {stats}"),
            Err(error) => {
                log::error!("Reextract failed: {error}");
                process::exit(1);
            }
        }
    }
}

#[derive(Args)]
struct ParliamentSourcesCmd {
    /// Parliament whose listings to read
    #[arg(long, default_value = "13th-parliament")]
    parliament: String,

    /// Only this House (default: both)
    #[arg(long, value_enum)]
    house: Option<HouseArg>,

    /// Match and report without attaching anything
    #[arg(long)]
    dry_run: bool,

    /// Write the full report as JSON to this file
    #[arg(long)]
    report: Option<std::path::PathBuf>,

    /// When several held sittings fit a PDF and Parliament lists only that
    /// PDF for their House, day and session, fold them into one and attach
    /// it. Deletes the copies: dry-run first. Off on the scheduled runs.
    #[arg(long)]
    fold_copies: bool,
}

#[derive(ValueEnum, Clone, Copy)]
enum HouseArg {
    Na,
    Senate,
}

impl ParliamentSourcesCmd {
    /// Attach Parliament's listed Hansard PDFs to the sittings they record,
    /// recording the run either way. Exits non-zero if the crawl fails.
    async fn run(&self, store: &PostgresStore) {
        use msingi::House;
        use msingi_ingest::parliament_sources::{PARLIAMENT_SOURCE_KEY, attach_parliament_pdfs};
        use msingi_ingest::store::{IngestionRunCompletion, IngestionRunStatus};

        let houses = match self.house {
            Some(HouseArg::Na) => vec![House::NationalAssembly],
            Some(HouseArg::Senate) => vec![House::Senate],
            None => vec![House::NationalAssembly, House::Senate],
        };
        let scraper = msingi::parliament::ParliamentScraper::new().unwrap_or_else(|e| {
            log::error!("parliament-sources: could not build the scraper: {e}");
            process::exit(1);
        });
        let scraper = &scraper;
        let run_id = store
            .start_ingestion_run(
                PARLIAMENT_SOURCE_KEY,
                serde_json::json!({
                    "operation": "parliament_sources",
                    "parliament": self.parliament,
                    "dry_run": self.dry_run,
                }),
            )
            .await
            .unwrap_or_else(|e| {
                log::error!("parliament-sources: could not record the run: {e}");
                process::exit(1);
            });

        let report = match attach_parliament_pdfs(
            scraper,
            store,
            &self.parliament,
            &houses,
            self.dry_run,
            self.fold_copies,
        )
        .await
        {
            Ok(report) => report,
            Err(error) => {
                log::error!("parliament-sources failed: {error}");
                let completion = IngestionRunCompletion {
                    status: IngestionRunStatus::Failed,
                    discovered: 0,
                    processed: 0,
                    succeeded: 0,
                    skipped: 0,
                    failed: 0,
                    error_message: Some(error.to_string()),
                    error_metadata: serde_json::json!({}),
                };
                if let Err(e) = store.finish_ingestion_run(run_id, &completion).await {
                    log::error!("parliament-sources: could not finish the run: {e}");
                }
                process::exit(1);
            }
        };

        log::info!(
            "parliament-sources: {} listed; attached {} now ({:?}) and {} before; {} unmatched, {} ambiguous, {} folded, {} session conflicts, {} cover errors, {} write errors, {} skipped rows; {} held day(s) Parliament does not list; videos: {} set, {} already, {} differ, {} unconfirmed, {} write errors",
            report.listed,
            report.attached_total(),
            report.attached,
            report.already_attached,
            report.unmatched.len(),
            report.ambiguous.len(),
            report.folded.len(),
            report.session_conflicts.len(),
            report.cover_errors.len(),
            report.store_errors.len(),
            report.skipped_rows.len(),
            report.only_held_days.len(),
            report.videos_set,
            report.videos_already,
            report.videos_differ.len(),
            report.videos_unconfirmed.len(),
            report.video_errors.len(),
        );
        if let Some(path) = &self.report {
            match serde_json::to_vec_pretty(&report) {
                Ok(json) => {
                    if let Err(e) = std::fs::write(path, json) {
                        log::error!(
                            "parliament-sources: could not write {}: {e}",
                            path.display()
                        );
                    }
                }
                Err(e) => log::error!("parliament-sources: could not encode the report: {e}"),
            }
        }
        let completion = report.completion();
        if let Err(e) = store.finish_ingestion_run(run_id, &completion).await {
            log::error!("parliament-sources: could not finish the run: {e}");
            process::exit(1);
        }
    }
}

#[derive(Args)]
struct IngestCmd {
    /// Only ingest sittings from this date (YYYY-MM-DD)
    #[arg(long, value_parser = parse_date)]
    start_date: Option<NaiveDate>,

    /// Only ingest sittings up to this date (YYYY-MM-DD)
    #[arg(long, value_parser = parse_date)]
    end_date: Option<NaiveDate>,

    /// Number of concurrent scrape requests
    #[arg(long, default_value_t = 4)]
    concurrency: usize,

    /// Parliament session to import members from
    #[arg(long, default_value = "13th-parliament")]
    parliament: String,

    /// Skip scraping sittings
    #[arg(long)]
    skip_sittings: bool,

    /// Skip importing members
    #[arg(long)]
    skip_members: bool,

    /// Fetch individual member profile pages (photos, bio, party, committees)
    #[arg(long)]
    import_profiles: bool,

    /// Scrape, resolve, and report outcomes without canonical or derived writes
    #[arg(long)]
    dry_run: bool,

    /// Re-fetch and transactionally reconcile sittings already in the database
    #[arg(long)]
    refresh_existing: bool,
}

impl IngestCmd {
    /// Runs each step even when an earlier one fails, so one sitting that
    /// times out does not leave the members unimported. Exits non-zero at
    /// the end if any step failed.
    async fn run(&self, pipeline: &IngestPipeline<PostgresStore>) {
        let mut failed = false;
        if !self.skip_sittings {
            let result = match (self.start_date, self.end_date) {
                (None, None) => {
                    log::info!(
                        "Ingesting all current sittings (concurrency={})",
                        self.concurrency
                    );
                    pipeline
                        .ingest_all_sittings(&self.parliament, self.concurrency)
                        .await
                }
                (start, end) => {
                    let bound =
                        |d: Option<NaiveDate>| d.map_or("open".to_string(), |d| d.to_string());
                    log::info!(
                        "Ingesting range {} to {} (concurrency={})",
                        bound(start),
                        bound(end),
                        self.concurrency
                    );
                    pipeline
                        .ingest_sittings_in_range(start, end, &self.parliament, self.concurrency)
                        .await
                }
            };
            match result {
                Ok(stats) => log::info!("Sittings: {stats}"),
                Err(e) => {
                    log::error!("Pipeline error: {e}");
                    failed = true;
                }
            }
        } else {
            log::info!("Sittings ingest skipped");
        }

        if !self.skip_members {
            match pipeline.ingest_members(&self.parliament).await {
                Ok(linked) => log::info!("Members: {linked} speaker-member links created"),
                Err(e) => {
                    log::error!("Member import error: {e}");
                    failed = true;
                }
            }
        }

        if self.import_profiles {
            match pipeline.ingest_member_profiles(self.concurrency).await {
                Ok(updated) => log::info!("Member profiles: {updated} updated"),
                Err(e) => {
                    log::error!("Member profile import error: {e}");
                    failed = true;
                }
            }
        }

        if failed {
            process::exit(1);
        }
    }
}

#[derive(Args)]
struct EnrichCmd {
    /// What to summarise
    target: EnrichTarget,

    /// Chat-completions provider base URL (LM Studio, OpenRouter, OpenAI,
    /// Groq, OpenCode Go, …). See docs/enrichment.md for endpoint shapes.
    #[arg(long, default_value = "http://127.0.0.1:1234")]
    llm_url: String,

    /// Model identifier(s) as the provider names them. Comma-separated for
    /// an automatic fallback order, e.g. "a,b" tries a, then b when a fails
    #[arg(long, default_value = "google/gemma-4-e4b")]
    model: String,

    /// API key for the provider. Optional: local servers (LM Studio) need none.
    #[arg(long, env = "LLM_API_KEY")]
    api_key: Option<String>,

    /// Last-resort provider base URL, tried only after the primary provider's
    /// whole model chain fails. Requires --fallback-model; the key is only
    /// needed for endpoints that demand one.
    #[arg(long, env = "LLM_FALLBACK_URL")]
    fallback_llm_url: Option<String>,

    /// Model identifier(s) for the fallback provider
    #[arg(long, env = "LLM_FALLBACK_MODEL")]
    fallback_model: Option<String>,

    /// API key for the fallback provider (env: LLM_FALLBACK_API_KEY)
    #[arg(long, env = "LLM_FALLBACK_API_KEY")]
    fallback_api_key: Option<String>,

    /// Sampling temperature
    #[arg(long, default_value_t = 0.3)]
    temperature: f32,

    /// Walk the youtube backlog oldest-first instead of newest-first, so two
    /// runs can cover it from both ends. One-off for the November 2026
    /// backfill; the nightly cron only ever needs newest-first.
    #[arg(long)]
    oldest_first: bool,

    /// Number of items to fetch per DB query
    #[arg(long, default_value_t = 10)]
    batch: u32,

    /// Number of concurrent LLM requests
    #[arg(long, default_value_t = 4)]
    concurrency: usize,

    /// Stop each summary target after this many minutes; what is left stays
    /// pending for the next run. Keeps one large backlog from using the whole
    /// nightly job. Unset means no limit.
    #[arg(long, env = "ENRICH_TIME_BUDGET_MINS")]
    time_budget_mins: Option<u64>,

    /// Set when a target stopped early on a failing provider or database,
    /// so the run exits non-zero.
    #[arg(skip)]
    target_failed: std::sync::atomic::AtomicBool,

    /// Most bills and topics the news target matches in one run. Only those
    /// with matching stories cost a model call.
    #[arg(long, default_value_t = 300)]
    news_limit: u32,

    /// Read and plan, but write nothing. Supported by standings, bill-stages,
    /// bill-documents, bill-names, kenya-law-bills, committees, news-feeds and news.
    #[arg(long)]
    dry_run: bool,
}

impl EnrichCmd {
    /// Run a target's pending query, retrying once. A database error must not
    /// read as "nothing pending": that is how a flaky pooler connection once
    /// ended targets early every night with a green run. A second failure
    /// stops the target and makes the run exit non-zero.
    async fn fetch_pending<T, F, Fut>(&self, target: &str, fetch: F) -> Option<Vec<T>>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = msingi_ingest::Result<Vec<T>>>,
    {
        match fetch_with_retry(fetch, std::time::Duration::from_secs(5)).await {
            Ok(rows) => Some(rows),
            Err(error) => {
                self.target_failed
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                log::error!("{target}: stopping, pending query failed twice: {error}");
                None
            }
        }
    }

    /// The per-target wall-clock budget, when one is set: past it the batch
    /// loop stops and the next run picks up the backlog.
    fn time_budget(&self) -> Option<std::time::Duration> {
        self.time_budget_mins
            .map(|mins| std::time::Duration::from_secs(mins * 60))
    }

    /// Log why a summary loop stopped early, and remember a failing provider
    /// so the run exits non-zero.
    fn stopped_early(&self, target: &str, reason: &StopReason) {
        match reason {
            StopReason::ProviderFailing { .. } => {
                self.target_failed
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                log::error!("{target}: stopping, {reason}");
            }
            StopReason::BudgetUsed { .. } => log::warn!("{target}: stopping, {reason}"),
        }
    }

    /// Build the summarizer: the primary provider, plus the fallback provider
    /// when it is fully configured. A partial fallback configuration is
    /// warned about and ignored rather than silently misrouting.
    fn summarizer(&self) -> ChatCompletionsSummarizer {
        let mut summarizer = ChatCompletionsSummarizer::new(
            &self.llm_url,
            &self.model,
            self.temperature,
            self.api_key.as_deref(),
        );
        match (&self.fallback_llm_url, &self.fallback_model) {
            (Some(url), Some(model)) => {
                summarizer =
                    summarizer.with_fallback_provider(url, model, self.fallback_api_key.as_deref());
            }
            (None, None) => {}
            _ => log::warn!(
                "ignoring partial fallback configuration: --fallback-llm-url and \
                 --fallback-model must be set together"
            ),
        }
        summarizer
    }

    /// Run one enrich target. Exits non-zero when a target reports a failing
    /// provider or database, so a broken run is not green.
    async fn run(&self, pipeline: &IngestPipeline<PostgresStore>) {
        let store = pipeline.store();
        let summarizer = pipeline.summarizer.as_deref().unwrap_or_else(|| {
            log::error!("No summarizer configured");
            process::exit(1);
        });
        let noop = NoopSink;
        let metrics: &dyn MetricsSink = pipeline.metrics.as_deref().unwrap_or(&noop);

        log::info!(
            "target={} batch={} concurrency={} model={}",
            self.target,
            self.batch,
            self.concurrency,
            self.model
        );

        match self.target {
            EnrichTarget::BillMentions => self.run_bill_mentions(store, summarizer, metrics).await,
            EnrichTarget::BillJourneys => self.run_bill_journeys(store, summarizer, metrics).await,
            EnrichTarget::CommitteeReports => {
                self.run_committee_reports(store, summarizer, metrics).await
            }
            EnrichTarget::BillSpeakers => self.run_bill_speakers(store, summarizer, metrics).await,
            EnrichTarget::Topics => self.run_topics(store, summarizer, metrics).await,
            EnrichTarget::TopicSpeakers => {
                self.run_topic_speakers(store, summarizer, metrics).await
            }
            EnrichTarget::Sittings => self.run_sittings(store, summarizer, metrics).await,
            EnrichTarget::Youtube => self.run_youtube(store, metrics).await,
            EnrichTarget::Standings => self.run_standings(pipeline).await,
            EnrichTarget::BillStages => self.run_bill_stages(pipeline).await,
            EnrichTarget::BillDocuments => self.run_bill_documents(pipeline).await,
            EnrichTarget::BillNames => self.run_bill_names(pipeline).await,
            EnrichTarget::SpeakerLinks => self.run_speaker_links(store).await,
            EnrichTarget::KenyaLawBills => self.run_kenya_law_bills(pipeline).await,
            EnrichTarget::Committees => self.run_committees(store, pipeline.is_dry_run()).await,
            EnrichTarget::NewsFeeds => {
                if !self.collect_news_feeds(store, metrics).await {
                    process::exit(1);
                }
            }
            EnrichTarget::News => self.run_news(store, summarizer, metrics).await,
        }
        if self
            .target_failed
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            process::exit(1);
        }
    }

    /// Summarize each bill's appearance in a sitting — the debate, arguments
    /// and outcome — into `bill_mentions.summary`.
    async fn run_bill_mentions(
        &self,
        store: &PostgresStore,
        summarizer: &dyn Summarizer,
        metrics: &dyn MetricsSink,
    ) {
        let mut total = 0u64;
        let mut guard = BatchGuard::new(self.time_budget());
        loop {
            let Some(pending) = self
                .fetch_pending("bill-mentions", || {
                    store.pending_bill_appearance_summaries(self.batch)
                })
                .await
            else {
                break;
            };
            if pending.is_empty() {
                break;
            }
            let written_before = total;
            for chunk in pending.chunks(self.concurrency) {
                let tasks: Vec<_> = chunk
                    .iter()
                    .map(|p| async move {
                        log::info!("bill-mention start: {}", p.bill_name);
                        let prompt = prompts::bill_appearance_prompt(p);
                        (
                            p.bill_mention_id,
                            &p.bill_name,
                            summarizer.summarize(&prompt).await,
                        )
                    })
                    .collect();
                for (id, name, result) in future::join_all(tasks).await {
                    match result {
                        Ok(s) => {
                            store
                                .store_bill_appearance_summary(id, &s, &self.model)
                                .await
                                .ok();
                            total += 1;
                            metrics.counter(
                                "summaries_written",
                                1,
                                &[("target", "bill-mentions"), ("model", &self.model)],
                            );
                            log::info!("bill-mention done: {name}");
                        }
                        Err(e) => {
                            metrics.counter("summary_failures", 1, &[("target", "bill-mentions")]);
                            log::warn!("bill-mention failed ({name}): {e}");
                        }
                    }
                }
            }
            metrics.gauge("summaries_pending", 0.0, &[("target", "bill-mentions")]);
            metrics.flush().await;
            log::info!("bill-mentions: {total} done so far");
            if let Some(reason) = guard.after_batch(total - written_before) {
                self.stopped_early("bill-mentions", &reason);
                break;
            }
        }
        log::info!("bill-mentions complete: {total} summaries written");
    }

    /// Summarize each bill's whole journey across sittings into `bills.summary`,
    /// from its mentions' stages and earlier summaries.
    async fn run_bill_journeys(
        &self,
        store: &PostgresStore,
        summarizer: &dyn Summarizer,
        metrics: &dyn MetricsSink,
    ) {
        let mut total = 0u64;
        let mut guard = BatchGuard::new(self.time_budget());
        loop {
            let Some(pending) = self
                .fetch_pending("bill-journeys", || {
                    store.pending_bill_journey_summaries(self.batch)
                })
                .await
            else {
                break;
            };
            if pending.is_empty() {
                break;
            }
            let written_before = total;
            for chunk in pending.chunks(self.concurrency) {
                let tasks: Vec<_> = chunk
                    .iter()
                    .map(|p| async move {
                        log::info!("bill-journey start: {}", p.bill_name);
                        let prompt = prompts::bill_journey_prompt(p);
                        (p.bill_id, &p.bill_name, summarizer.summarize(&prompt).await)
                    })
                    .collect();
                for (id, name, result) in future::join_all(tasks).await {
                    match result {
                        Ok(s) => {
                            store
                                .store_bill_journey_summary(id, &s, &self.model)
                                .await
                                .ok();
                            total += 1;
                            metrics.counter(
                                "summaries_written",
                                1,
                                &[("target", "bill-journeys"), ("model", &self.model)],
                            );
                            log::info!("bill-journey done: {name}");
                        }
                        Err(e) => {
                            metrics.counter("summary_failures", 1, &[("target", "bill-journeys")]);
                            log::warn!("bill-journey failed ({name}): {e}");
                        }
                    }
                }
            }
            metrics.flush().await;
            log::info!("bill-journeys: {total} done so far");
            if let Some(reason) = guard.after_batch(total - written_before) {
                self.stopped_early("bill-journeys", &reason);
                break;
            }
        }
        log::info!("bill-journeys complete: {total} summaries written");
    }

    /// Summarize each committee report about a bill into
    /// `committee_reports.summary` (#223). Most reports are scans, read by
    /// OCR; one that cannot be read is skipped for 30 days with its reason.
    async fn run_committee_reports(
        &self,
        store: &PostgresStore,
        summarizer: &dyn Summarizer,
        metrics: &dyn MetricsSink,
    ) {
        use msingi::parliament::{ParliamentScraper, ScraperError};
        use msingi_ingest::committee_report_summary::{
            ReportTextError, read_report, report_prompt,
        };

        /// What became of one report.
        enum Outcome {
            Written,
            Skipped(&'static str, String),
            Failed(String),
            /// OCR tools are missing: stop the target.
            Fatal(String),
        }

        let scraper = match ParliamentScraper::new() {
            Ok(scraper) => scraper,
            Err(error) => {
                log::error!("committee-reports: could not build the scraper: {error}");
                self.target_failed
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                return;
            }
        };
        let (mut written, mut skipped) = (0u64, 0u64);
        let mut guard = BatchGuard::new(self.time_budget());
        'batches: loop {
            let Some(pending) = self
                .fetch_pending("committee-reports", || {
                    store.pending_report_summaries(self.batch)
                })
                .await
            else {
                break;
            };
            if pending.is_empty() {
                break;
            }
            let done_before = written + skipped;
            for chunk in pending.chunks(self.concurrency) {
                let tasks: Vec<_> = chunk
                    .iter()
                    .map(|report| {
                        let scraper = &scraper;
                        async move {
                            log::info!("committee-report start: {}", report.title);
                            let started = std::time::Instant::now();
                            let pdf = match scraper.fetch_document(&report.url).await {
                                Ok(pdf) => pdf,
                                Err(ScraperError::PdfTooLarge(_)) => {
                                    return Outcome::Skipped("too_large", String::new());
                                }
                                Err(ScraperError::NotParliamentPdf(url)) => {
                                    return Outcome::Skipped("not_parliament", url);
                                }
                                Err(ScraperError::HttpError(error))
                                    if error.status().is_some_and(|s| {
                                        s == reqwest::StatusCode::NOT_FOUND
                                            || s == reqwest::StatusCode::GONE
                                    }) =>
                                {
                                    return Outcome::Skipped("not_found", error.to_string());
                                }
                                Err(error) => return Outcome::Failed(error.to_string()),
                            };
                            let text = match read_report(pdf).await {
                                Ok(text) => text,
                                Err(ReportTextError::Unreadable(why)) => {
                                    return Outcome::Skipped("unreadable", why);
                                }
                                Err(error @ ReportTextError::ToolMissing(_)) => {
                                    return Outcome::Fatal(error.to_string());
                                }
                                Err(error) => return Outcome::Failed(error.to_string()),
                            };
                            log::info!(
                                "committee-report read: {} characters by {}{} in {}s, {}",
                                text.text.chars().count(),
                                if text.ocr { "OCR" } else { "text layer" },
                                if text.truncated { " (cut)" } else { "" },
                                started.elapsed().as_secs(),
                                report.title
                            );
                            let asked = std::time::Instant::now();
                            let prompt = report_prompt(report, &text);
                            let summary = summarizer.summarize(&prompt).await;
                            log::info!(
                                "committee-report model answered in {}s: {}",
                                asked.elapsed().as_secs(),
                                report.title
                            );
                            match summary {
                                Ok(summary) => match store
                                    .store_report_summary(
                                        report.report_id,
                                        &summary,
                                        &self.model,
                                        &text.text,
                                    )
                                    .await
                                {
                                    Ok(()) => Outcome::Written,
                                    Err(error) => Outcome::Failed(error.to_string()),
                                },
                                Err(error) => Outcome::Failed(error.to_string()),
                            }
                        }
                    })
                    .collect();
                let outcomes = future::join_all(tasks).await;
                for (report, outcome) in chunk.iter().zip(outcomes) {
                    match outcome {
                        Outcome::Written => {
                            written += 1;
                            metrics.counter(
                                "summaries_written",
                                1,
                                &[("target", "committee-reports"), ("model", &self.model)],
                            );
                            log::info!("committee-report done: {}", report.title);
                        }
                        Outcome::Skipped(reason, detail) => {
                            skipped += 1;
                            log::warn!(
                                "committee-report skipped ({reason}): {} {detail}",
                                report.title
                            );
                            if let Err(error) =
                                store.skip_report_summary(report.report_id, reason).await
                            {
                                log::warn!("committee-report: could not record the skip: {error}");
                            }
                        }
                        Outcome::Failed(error) => {
                            metrics.counter(
                                "summary_failures",
                                1,
                                &[("target", "committee-reports")],
                            );
                            log::warn!("committee-report failed ({}): {error}", report.title);
                        }
                        Outcome::Fatal(error) => {
                            log::error!("committee-reports: {error}");
                            self.target_failed
                                .store(true, std::sync::atomic::Ordering::Relaxed);
                            break 'batches;
                        }
                    }
                }
                // A report takes minutes, so a batch of ten can run far past
                // the budget; check it after every chunk.
                if let Some(reason) = guard.budget_used() {
                    metrics.flush().await;
                    self.stopped_early("committee-reports", &reason);
                    break 'batches;
                }
            }
            metrics.flush().await;
            log::info!("committee-reports: {written} written, {skipped} skipped so far");
            if let Some(reason) = guard.after_batch(written + skipped - done_before) {
                self.stopped_early("committee-reports", &reason);
                break;
            }
        }
        log::info!(
            "committee-reports complete: {written} summaries written, {skipped} report(s) skipped"
        );
    }

    /// Summarize one speaker's contributions to a bill debate into
    /// `bill_mention_speakers.summary`.
    async fn run_bill_speakers(
        &self,
        store: &PostgresStore,
        summarizer: &dyn Summarizer,
        metrics: &dyn MetricsSink,
    ) {
        let mut total = 0u64;
        let mut guard = BatchGuard::new(self.time_budget());
        loop {
            let Some(pending) = self
                .fetch_pending("bill-speakers", || store.pending_bill_summaries(self.batch))
                .await
            else {
                break;
            };
            if pending.is_empty() {
                break;
            }
            let written_before = total;
            for chunk in pending.chunks(self.concurrency) {
                let tasks: Vec<_> = chunk
                    .iter()
                    .map(|p| {
                        let ctx = SummaryContext {
                            member_name: p.member_name.clone().unwrap_or_else(|| "Unknown".into()),
                            title: p.bill_name.clone(),
                            item_type: "bill".into(),
                            stage: p.stage.clone(),
                            date: p.date,
                            house: p.house.clone(),
                        };
                        let prompt =
                            prompts::member_contribution_prompt(&ctx, &p.contributions_text);
                        async move {
                            (
                                p.bill_mention_id,
                                p.speaker_id,
                                summarizer.summarize(&prompt).await,
                            )
                        }
                    })
                    .collect();
                for (mention_id, speaker_id, result) in future::join_all(tasks).await {
                    match result {
                        Ok(s) => {
                            store
                                .store_bill_mention_summary(mention_id, speaker_id, &s, &self.model)
                                .await
                                .ok();
                            total += 1;
                            metrics.counter(
                                "summaries_written",
                                1,
                                &[("target", "bill-speakers"), ("model", &self.model)],
                            );
                        }
                        Err(e) => {
                            metrics.counter("summary_failures", 1, &[("target", "bill-speakers")]);
                            log::warn!("bill-speaker summary failed: {e}");
                        }
                    }
                }
            }
            metrics.flush().await;
            log::info!("bill-speakers: {total} done so far");
            if let Some(reason) = guard.after_batch(total - written_before) {
                self.stopped_early("bill-speakers", &reason);
                break;
            }
        }
        log::info!("bill-speakers complete: {total} summaries written");
    }

    /// Summarize each topic's appearance in a sitting, all speakers together,
    /// into `topics.summary`.
    async fn run_topics(
        &self,
        store: &PostgresStore,
        summarizer: &dyn Summarizer,
        metrics: &dyn MetricsSink,
    ) {
        let mut total = 0u64;
        let mut guard = BatchGuard::new(self.time_budget());
        loop {
            let Some(pending) = self
                .fetch_pending("topics", || {
                    store.pending_topic_appearance_summaries(self.batch)
                })
                .await
            else {
                break;
            };
            if pending.is_empty() {
                break;
            }
            let written_before = total;
            for chunk in pending.chunks(self.concurrency) {
                let tasks: Vec<_> = chunk
                    .iter()
                    .map(|p| async move {
                        log::info!("topic start: {}", p.title);
                        let prompt = prompts::topic_appearance_prompt(p);
                        (p.topic_id, &p.title, summarizer.summarize(&prompt).await)
                    })
                    .collect();
                for (id, title, result) in future::join_all(tasks).await {
                    match result {
                        Ok(s) => {
                            store
                                .store_topic_appearance_summary(id, &s, &self.model)
                                .await
                                .ok();
                            total += 1;
                            metrics.counter(
                                "summaries_written",
                                1,
                                &[("target", "topics"), ("model", &self.model)],
                            );
                            log::info!("topic done: {title}");
                        }
                        Err(e) => {
                            metrics.counter("summary_failures", 1, &[("target", "topics")]);
                            log::warn!("topic failed ({title}): {e}");
                        }
                    }
                }
            }
            metrics.flush().await;
            log::info!("topics: {total} done so far");
            if let Some(reason) = guard.after_batch(total - written_before) {
                self.stopped_early("topics", &reason);
                break;
            }
        }
        log::info!("topics complete: {total} summaries written");
    }

    /// Summarize one speaker's contributions to a topic into
    /// `topic_speakers.summary`.
    async fn run_topic_speakers(
        &self,
        store: &PostgresStore,
        summarizer: &dyn Summarizer,
        metrics: &dyn MetricsSink,
    ) {
        let mut total = 0u64;
        let mut guard = BatchGuard::new(self.time_budget());
        loop {
            let Some(pending) = self
                .fetch_pending("topic-speakers", || {
                    store.pending_topic_summaries(self.batch)
                })
                .await
            else {
                break;
            };
            if pending.is_empty() {
                break;
            }
            let written_before = total;
            for chunk in pending.chunks(self.concurrency) {
                let tasks: Vec<_> = chunk
                    .iter()
                    .map(|p| {
                        let ctx = SummaryContext {
                            member_name: p.member_name.clone().unwrap_or_else(|| "Unknown".into()),
                            title: p.topic_title.clone(),
                            item_type: "topic".into(),
                            stage: None,
                            date: p.date,
                            house: p.house.clone(),
                        };
                        let prompt =
                            prompts::member_contribution_prompt(&ctx, &p.contributions_text);
                        async move {
                            (
                                p.topic_id,
                                p.speaker_id,
                                summarizer.summarize(&prompt).await,
                            )
                        }
                    })
                    .collect();
                for (topic_id, speaker_id, result) in future::join_all(tasks).await {
                    match result {
                        Ok(s) => {
                            store
                                .store_topic_summary(topic_id, speaker_id, &s, &self.model)
                                .await
                                .ok();
                            total += 1;
                            metrics.counter(
                                "summaries_written",
                                1,
                                &[("target", "topic-speakers"), ("model", &self.model)],
                            );
                        }
                        Err(e) => {
                            metrics.counter("summary_failures", 1, &[("target", "topic-speakers")]);
                            log::warn!("topic-speaker summary failed: {e}");
                        }
                    }
                }
            }
            metrics.flush().await;
            log::info!("topic-speakers: {total} done so far");
            if let Some(reason) = guard.after_batch(total - written_before) {
                self.stopped_early("topic-speakers", &reason);
                break;
            }
        }
        log::info!("topic-speakers complete: {total} summaries written");
    }

    /// Link sittings to their archived Parliament live streams on YouTube,
    /// store the streams' auto-generated transcripts, and align the official
    /// transcript sections against the caption timeline. No LLM involved.
    async fn run_youtube(&self, store: &PostgresStore, metrics: &dyn MetricsSink) {
        use msingi_ingest::youtube;

        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .unwrap_or_else(|e| {
                log::error!("youtube: failed to build HTTP client: {e}");
                process::exit(1);
            });

        // Single pass, most recent first. The channel page only carries
        // recent streams, so older sittings stay pending forever; looping
        // until the pending list empties would never terminate.
        const PENDING_CAP: u32 = 500;

        // Politeness towards YouTube: bot walls (Google /sorry captchas,
        // yt-dlp "Sign in to confirm you're not a bot") kick in once a
        // batch hammers watch pages and subtitle endpoints back to back.
        // The youtube target is a nightly batch; throughput does not matter,
        // not tripping the wall does.
        const YOUTUBE_REQUEST_SPACING: std::time::Duration = std::time::Duration::from_millis(2000);
        const YOUTUBE_FAILURE_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(30);
        let Some(pending) = self
            .fetch_pending("youtube", || {
                store.pending_sittings_without_youtube(PENDING_CAP, self.oldest_first)
            })
            .await
        else {
            return;
        };
        log::info!(
            "youtube: {} pending sittings scanned ({})",
            pending.len(),
            if self.oldest_first {
                "oldest-first"
            } else {
                "newest-first"
            }
        );

        let mut linked = 0u64;
        let mut transcripts = 0u64;
        let mut aligned = 0u64;
        let mut no_match = 0u64;
        let mut unverified = 0u64;
        let mut failed = 0u64;
        // Circuit breaker: once YouTube raises a bot wall, every request
        // fails and hammering it only entrenches the block. Give up after a
        // run of consecutive failures and let the next scheduled run retry.
        let mut consecutive_failures = 0u32;
        const FAILURE_BREAK: u32 = 10;
        for sitting in &pending {
            let Some(key) =
                youtube::SittingKey::from_row(&sitting.house, sitting.date, &sitting.session_type)
            else {
                no_match += 1;
                continue;
            };

            // Resolve the stream URL: confirm the listing's video when the
            // link is missing, otherwise use the stored URL.
            let watch_url: String = if sitting.needs_link {
                let Some(video_id) = sitting
                    .listed_youtube_url
                    .as_deref()
                    .and_then(msingi_ingest::parliament_sources::youtube_video_id)
                else {
                    no_match += 1;
                    continue;
                };
                let listed_url = format!("https://www.youtube.com/watch?v={video_id}");
                // Deterministic gate: Parliament's listing proposed this
                // video but its title did not clearly name the sitting.
                // Store the link only if the stream's exact live start
                // timestamp agrees with the sitting's date and
                // morning/afternoon session (East Africa Time, UTC+3).
                // YouTube rate-limits aggressive scraping with bot walls, so
                // space the watch-page fetches and cool down after failures.
                tokio::time::sleep(YOUTUBE_REQUEST_SPACING).await;
                let watch_result = youtube::watch::live_broadcast_start(&client, &video_id)
                    .await
                    .inspect_err(|e| {
                        failed += 1;
                        log::warn!("youtube: watch page failed for {video_id}: {e}");
                    });
                if watch_result.is_err() {
                    consecutive_failures += 1;
                    if consecutive_failures >= FAILURE_BREAK {
                        log::error!(
                            "youtube: {consecutive_failures} consecutive failures — \
                             YouTube has likely raised a bot wall. Stopping this run; \
                             the next scheduled run retries."
                        );
                        break;
                    }
                    tokio::time::sleep(YOUTUBE_FAILURE_COOLDOWN).await;
                } else {
                    consecutive_failures = 0;
                }
                let Some(start) = watch_result.ok().flatten() else {
                    unverified += 1;
                    continue;
                };
                let eat = start.with_timezone(&chrono::Utc) + chrono::Duration::hours(3);
                let started_session = if eat.hour() < 12 {
                    "Morning Sitting"
                } else {
                    "Afternoon Sitting"
                };
                if eat.date_naive() != key.date || started_session != key.session_type {
                    log::warn!(
                        "youtube: skipping {} {}: the listing's stream started {} EAT ({})",
                        key.date,
                        key.session_type,
                        eat.format("%Y-%m-%d %H:%M"),
                        listed_url
                    );
                    unverified += 1;
                    continue;
                }
                log::info!(
                    "youtube: {} {} {} → {}",
                    key.date,
                    key.house,
                    key.session_type,
                    listed_url
                );
                listed_url
            } else if let Some(url) = &sitting.youtube_url {
                url.clone()
            } else {
                continue;
            };

            // Transcript: fetch when the link or the transcript itself is
            // missing; otherwise reuse the stored segments.
            let segments: Option<Vec<youtube::TranscriptSegment>> = if sitting.needs_link
                || sitting.needs_transcript
            {
                tokio::time::sleep(YOUTUBE_REQUEST_SPACING).await;
                let fetched = match youtube::transcript::fetch_transcript(&watch_url).await {
                    Ok(segments) => {
                        consecutive_failures = 0;
                        segments
                    }
                    Err(error) => {
                        metrics.counter("youtube_failures", 1, &[("stage", "transcript")]);
                        log::warn!("youtube: transcript failed for {watch_url}: {error}");
                        failed += 1;
                        consecutive_failures += 1;
                        if consecutive_failures >= FAILURE_BREAK {
                            log::error!(
                                "youtube: {consecutive_failures} consecutive failures — \
                                 YouTube has likely raised a bot wall. Stopping this run; \
                                 the next scheduled run retries."
                            );
                            break;
                        }
                        tokio::time::sleep(YOUTUBE_FAILURE_COOLDOWN).await;
                        // The link always lands, even transcriptless:
                        // the sitting stays pending and the transcript
                        // is retried on a later run.
                        if sitting.needs_link
                            && store
                                .store_sitting_youtube(sitting.sitting_id, &watch_url, None, &[])
                                .await
                                .is_ok()
                        {
                            linked += 1;
                        }
                        continue;
                    }
                };
                if fetched.is_some() {
                    transcripts += 1;
                }
                let transcript_text = fetched
                    .as_ref()
                    .map(|segments| youtube::transcript::segments_text(segments));
                if let Err(error) = store
                    .store_sitting_youtube(
                        sitting.sitting_id,
                        &watch_url,
                        transcript_text.as_deref(),
                        fetched.as_deref().unwrap_or_default(),
                    )
                    .await
                {
                    metrics.counter("youtube_failures", 1, &[("stage", "store")]);
                    log::error!(
                        "youtube: store failed for sitting {}: {error}",
                        sitting.sitting_id
                    );
                    failed += 1;
                    continue;
                }
                if sitting.needs_link {
                    linked += 1;
                }
                fetched
            } else {
                match store
                    .get_sitting_transcript_segments(sitting.sitting_id)
                    .await
                {
                    Ok(segments) => (segments.len() > 1).then_some(segments),
                    Err(error) => {
                        log::warn!(
                            "youtube: segment load failed for sitting {}: {error}",
                            sitting.sitting_id
                        );
                        failed += 1;
                        None
                    }
                }
            };

            // Align the official sections against whatever segments we
            // hold, and replace the sitting's section timestamps.
            let Some(segments) = segments.filter(|segments| segments.len() > 1) else {
                continue;
            };
            let Ok(parsed) =
                serde_json::from_value::<msingi::HansardSitting>(sitting.raw_json.clone())
            else {
                failed += 1;
                continue;
            };
            let anchors = youtube::align::align_sitting(&parsed, &segments);
            if anchors.is_empty() {
                log::warn!(
                    "youtube: no section boundaries aligned for {} {}",
                    key.date,
                    key.session_type
                );
                continue;
            }
            if let Err(error) = store
                .store_sitting_section_timestamps(sitting.sitting_id, &anchors)
                .await
            {
                metrics.counter("youtube_failures", 1, &[("stage", "alignment_store")]);
                log::error!(
                    "youtube: alignment store failed for sitting {}: {error}",
                    sitting.sitting_id
                );
                failed += 1;
                continue;
            }
            aligned += anchors.len() as u64;
            log::info!(
                "youtube: {} {} — {} section timestamps aligned",
                key.date,
                key.house,
                anchors.len()
            );
        }
        metrics.counter("youtube_streams_linked", linked, &[("target", "youtube")]);
        metrics.counter(
            "youtube_transcripts_fetched",
            transcripts,
            &[("target", "youtube")],
        );
        metrics.counter(
            "youtube_section_timestamps_aligned",
            aligned,
            &[("target", "youtube")],
        );
        metrics.counter("youtube_no_match", no_match, &[("target", "youtube")]);
        metrics.counter("youtube_unverified", unverified, &[("target", "youtube")]);
        metrics.counter("youtube_failures", failed, &[("target", "youtube")]);
        metrics.flush().await;
        log::info!(
            "youtube: {linked} linked, {transcripts} transcripts, {aligned} section timestamps, \
             {no_match} without a stream, {unverified} unverified, {failed} failed, {} pending scanned",
            pending.len()
        );
    }

    /// Summarize a whole sitting into `sittings.generated_summary`. Full
    /// transcripts are large, so concurrency is capped at 2.
    async fn run_sittings(
        &self,
        store: &PostgresStore,
        summarizer: &dyn Summarizer,
        metrics: &dyn MetricsSink,
    ) {
        let mut total = 0u64;
        let mut guard = BatchGuard::new(self.time_budget());
        loop {
            let Some(pending) = self
                .fetch_pending("sittings", || store.pending_sitting_summaries(self.batch))
                .await
            else {
                break;
            };
            if pending.is_empty() {
                break;
            }
            let written_before = total;
            let eff = self.concurrency.min(2);
            for chunk in pending.chunks(eff) {
                let tasks: Vec<_> = chunk
                    .iter()
                    .map(|p| async move {
                        log::info!("sitting start: {} {}", p.date, p.house);
                        let prompt = prompts::sitting_prompt(p);
                        (
                            p.sitting_id,
                            p.date,
                            &p.house,
                            summarizer.summarize(&prompt).await,
                        )
                    })
                    .collect();
                for (id, date, house, result) in future::join_all(tasks).await {
                    match result {
                        Ok(s) => {
                            store
                                .store_sitting_generated_summary(id, &s, &self.model)
                                .await
                                .ok();
                            total += 1;
                            metrics.counter(
                                "summaries_written",
                                1,
                                &[("target", "sittings"), ("model", &self.model)],
                            );
                            log::info!("sitting done: {date} {house}");
                        }
                        Err(e) => {
                            metrics.counter("summary_failures", 1, &[("target", "sittings")]);
                            log::warn!("sitting failed ({date} {house}): {e}");
                        }
                    }
                }
            }
            metrics.flush().await;
            log::info!("sittings: {total} done so far");
            if let Some(reason) = guard.after_batch(total - written_before) {
                self.stopped_early("sittings", &reason);
                break;
            }
        }
        log::info!("sittings complete: {total} summaries written");
    }

    /// Refresh member standing facts from profile pages. Needs no LLM; the
    /// facts come straight from the markup.
    async fn run_standings(&self, pipeline: &IngestPipeline<PostgresStore>) {
        match pipeline.ingest_member_standings(self.concurrency).await {
            Ok(ended) => log::info!("standings: {ended} member(s) recorded as no longer serving"),
            Err(error) => log::error!("standings failed: {error}"),
        }
    }

    /// Refresh bill stages from the bill tracker: signed into law, passed,
    /// withdrawn, or still in the House. Needs no LLM.
    async fn run_bill_stages(&self, pipeline: &IngestPipeline<PostgresStore>) {
        match pipeline.ingest_bill_stages(self.concurrency).await {
            Ok(refreshed) => log::info!("bill stages: {refreshed} bill(s) refreshed"),
            Err(error) => log::error!("bill stages failed: {error}"),
        }
    }

    /// Link our bills to Kenya Law's listing and add the bills no Hansard we
    /// hold has debated. Needs no LLM.
    async fn run_kenya_law_bills(&self, pipeline: &IngestPipeline<PostgresStore>) {
        use msingi::kenya_law::KenyaLawScraper;
        use msingi_ingest::kenya_law_bills::sync_kenya_law_bills;
        let scraper = match KenyaLawScraper::new() {
            Ok(scraper) => scraper,
            Err(error) => {
                log::error!("kenya law bills: could not build the scraper: {error}");
                self.target_failed
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                return;
            }
        };
        match sync_kenya_law_bills(&scraper, pipeline.store(), pipeline.is_dry_run()).await {
            Ok(report) => {
                log::info!(
                    "kenya law bills: {} listed; linked {:?}; {} added; {} contested, {} duplicate entries, {} unnamed, {} failed",
                    report.listed,
                    report.linked,
                    report.added,
                    report.contested.len(),
                    report.duplicates.len(),
                    report.unnamed.len(),
                    report.failed.len(),
                );
                for bill in report.contested.iter().chain(&report.unnamed) {
                    log::warn!("kenya law bills: left out {bill}");
                }
                for failure in &report.failed {
                    log::warn!("kenya law bills: failed {failure}");
                }
                if !report.failed.is_empty() {
                    self.target_failed
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
            Err(error) => {
                log::error!("kenya law bills failed: {error}");
                self.target_failed
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    /// Read both Houses' committees, their members and reports from
    /// parliament.go.ke, for the sitting Parliament only. Needs no LLM.
    async fn run_committees(&self, store: &PostgresStore, dry_run: bool) {
        use msingi::parliament::ParliamentScraper;
        use msingi_ingest::committees::sync_committees;
        let scraper = match ParliamentScraper::new() {
            Ok(scraper) => scraper,
            Err(error) => {
                log::error!("committees: could not build the scraper: {error}");
                self.target_failed
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                return;
            }
        };
        match sync_committees(&scraper, store, dry_run).await {
            Ok(report) => {
                log::info!(
                    "committees: {} committees, {} members ({} linked), {} reports ({} about a bill), {} deactivated, {} failed",
                    report.committees,
                    report.members,
                    report.members_linked,
                    report.reports,
                    report.reports_about_bills,
                    report.deactivated_committees,
                    report.failed.len(),
                );
                for name in &report.unlinked {
                    log::warn!("committees: no member matched {name}");
                }
                for failure in &report.failed {
                    log::warn!("committees: failed {failure}");
                }
                if !report.failed.is_empty() {
                    self.target_failed
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
            Err(error) => {
                log::error!("committees failed: {error}");
                self.target_failed
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    /// Record the document each bill's tracker page links. Needs no LLM.
    async fn run_bill_documents(&self, pipeline: &IngestPipeline<PostgresStore>) {
        match pipeline.ingest_bill_documents(self.concurrency).await {
            Ok(checked) => log::info!("bill documents: {checked} bill(s) checked"),
            Err(error) => log::error!("bill documents failed: {error}"),
        }
    }

    /// Read every outlet's news feeds and store the stories not held yet.
    /// Needs no LLM. Returns false when no feed could be read, or an outlet's
    /// stories could not be stored.
    async fn collect_news_feeds(&self, store: &PostgresStore, metrics: &dyn MetricsSink) -> bool {
        use msingi_ingest::news::{self, OUTLETS};
        use std::time::Duration;

        let client = news_client();
        let lookback = chrono::Utc::now() - chrono::Duration::hours(news::FEED_LOOKBACK_HOURS);
        let (mut read, mut failed, mut collected, mut new) = (0u32, 0u32, 0usize, 0u64);
        let mut store_failed = 0u32;

        for outlet in OUTLETS {
            let mut feeds: Vec<String> = Vec::new();
            match fetch_text(&client, outlet.homepage).await {
                Ok(html) => feeds = news::discover_feeds(&html, outlet.homepage),
                // Outlets that refuse the homepage still have their listed feeds.
                Err(error) if !outlet.feeds.is_empty() => {
                    log::info!("news-feeds: {} homepage: {error}", outlet.name)
                }
                Err(error) => log::warn!("news-feeds: {} homepage: {error}", outlet.name),
            }
            for feed in outlet.feeds {
                if !feeds.iter().any(|f| f == feed) {
                    feeds.push((*feed).to_owned());
                }
            }

            let mut articles = Vec::new();
            for feed in &feeds {
                let mut page = 1;
                loop {
                    let url = if page == 1 {
                        feed.clone()
                    } else {
                        news::feed_page_url(feed, page)
                    };
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    // A feed's first page gets one retry: a CDN once answered
                    // Nation's working feed with a 404, and the feed only
                    // holds its latest 25 stories, so a missed run can lose
                    // some. A failed older page just ends the walk.
                    let fetched = match fetch_text(&client, &url).await {
                        Err(error) if page == 1 => {
                            log::info!("news-feeds: {} {url}: {error}, retrying", outlet.name);
                            tokio::time::sleep(FEED_RETRY_DELAY).await;
                            fetch_text(&client, &url).await
                        }
                        fetched => fetched,
                    };
                    let parsed = match fetched {
                        Ok(xml) => news::parse_feed(&xml, outlet.name)
                            .map_err(|e| format!("unreadable feed: {e}")),
                        Err(error) => Err(error),
                    };
                    let parsed = match parsed {
                        Ok(parsed) => parsed,
                        Err(error) => {
                            if page == 1 {
                                failed += 1;
                                metrics.counter("news_failures", 1, &[("stage", "feed")]);
                                log::warn!("news-feeds: {} {url}: {error}", outlet.name);
                            }
                            break;
                        }
                    };
                    if page == 1 {
                        read += 1;
                    }
                    // Read older pages (WordPress `?paged=N`) until we pass the
                    // lookback. A feed that ignores the parameter repeats page
                    // one, which brings nothing new and ends the walk.
                    let fresh: Vec<_> = parsed
                        .items
                        .into_iter()
                        .filter(|a| !articles.iter().any(|b: &news::NewsArticle| b.url == a.url))
                        .collect();
                    let reached_lookback = fresh
                        .iter()
                        .filter_map(|a| a.published_at)
                        .min()
                        .is_none_or(|oldest| oldest < lookback);
                    let more =
                        !fresh.is_empty() && !reached_lookback && page < news::MAX_FEED_PAGES;
                    articles.extend(fresh);
                    if !more {
                        break;
                    }
                    page += 1;
                }
            }

            collected += articles.len();
            if self.dry_run {
                log::info!(
                    "news-feeds: {}: {} stories read",
                    outlet.name,
                    articles.len()
                );
                continue;
            }
            match store.store_news_articles(&articles).await {
                Ok(inserted) => {
                    new += inserted;
                    log::info!(
                        "news-feeds: {}: {} stories read, {inserted} new",
                        outlet.name,
                        articles.len()
                    );
                }
                Err(error) => {
                    store_failed += 1;
                    log::error!("news-feeds: {}: {error}", outlet.name);
                }
            }
        }

        metrics.counter("news_articles_collected", new, &[]);
        metrics.flush().await;
        log::info!(
            "news-feeds complete: {read} feed(s) read, {failed} failed, {collected} stories, {new} new, {store_failed} outlet(s) not stored{}",
            if self.dry_run {
                " (dry run, nothing written)"
            } else {
                ""
            }
        );
        read > 0 && store_failed == 0
    }

    /// Collect the latest stories, then match bills and topics against
    /// everything collected and keep the stories the model judges to be
    /// about each one.
    async fn run_news(
        &self,
        store: &PostgresStore,
        summarizer: &dyn Summarizer,
        metrics: &dyn MetricsSink,
    ) {
        use msingi_ingest::news;

        if !self.collect_news_feeds(store, metrics).await {
            log::error!("news: collection had failures; matching what is already collected");
        }

        let checked_at = chrono::Utc::now();
        let Some(mut subjects) = self
            .fetch_pending("news", || store.pending_bill_news(self.news_limit))
            .await
        else {
            return;
        };
        let room = self.news_limit.saturating_sub(subjects.len() as u32);
        if room > 0 {
            let Some(topics) = self
                .fetch_pending("news", || store.pending_topic_news(room))
                .await
            else {
                return;
            };
            subjects.extend(topics);
        }
        log::info!("news: {} bill(s) and topic(s) to check", subjects.len());

        let (mut judged, mut linked, mut failed) = (0u64, 0u64, 0u64);
        for subject in &subjects {
            let kind = subject.kind.as_str();
            let candidates = match news::match_terms(subject) {
                // Nothing to match on: record the match with no coverage.
                None => Vec::new(),
                Some(terms) => match store
                    .news_candidates(subject, &terms, news::MAX_CANDIDATES as u32)
                    .await
                {
                    Ok(candidates) => candidates,
                    Err(error) => {
                        failed += 1;
                        log::error!("news: {kind} {}: {error}", subject.name);
                        continue;
                    }
                },
            };

            let kept: Vec<String> = if candidates.is_empty() {
                Vec::new()
            } else {
                judged += 1;
                let prompt = news::relevance_prompt(subject, &candidates);
                let reply = match summarizer.summarize(&prompt).await {
                    Ok(reply) => reply,
                    Err(error) => {
                        failed += 1;
                        metrics.counter("news_failures", 1, &[("stage", "relevance")]);
                        log::warn!("news: {kind} {}: {error}", subject.name);
                        continue;
                    }
                };
                let Some(indexes) = news::parse_relevance(&reply, candidates.len()) else {
                    failed += 1;
                    metrics.counter("news_failures", 1, &[("stage", "relevance")]);
                    log::warn!(
                        "news: {kind} {}: no article list in the reply",
                        subject.name
                    );
                    continue;
                };
                log::info!(
                    "news: {kind} {}: kept {} of {} candidate(s)",
                    subject.name,
                    indexes.len(),
                    candidates.len()
                );
                for &i in &indexes {
                    log::info!("news:   {} ({})", candidates[i].title, candidates[i].outlet);
                }
                indexes
                    .into_iter()
                    .map(|i| candidates[i].url.clone())
                    .collect()
            };

            if self.dry_run {
                continue;
            }
            match store
                .store_news_links(subject, &kept, &self.model, checked_at)
                .await
            {
                Ok(()) => {
                    linked += kept.len() as u64;
                    metrics.counter("news_articles_linked", kept.len() as u64, &[("kind", kind)]);
                }
                Err(error) => {
                    failed += 1;
                    log::error!("news: {kind} {}: {error}", subject.name);
                }
            }
        }
        metrics.flush().await;
        log::info!(
            "news complete: {} checked, {judged} judged by the model, {linked} article(s) linked, {failed} failed{}",
            subjects.len(),
            if self.dry_run {
                " (dry run, nothing written)"
            } else {
                ""
            }
        );
    }

    /// Check every speaker's member link against the seat printed with their
    /// name, drop the links that contradict it, and link speakers again.
    /// Member ingest does the same after importing the roster; this runs it
    /// without a scrape. Needs no LLM.
    async fn run_speaker_links(&self, store: &PostgresStore) {
        match store.link_speakers_to_members(None).await {
            Ok(linked) => log::info!("speaker links: {linked} speaker(s) linked"),
            Err(error) => {
                log::error!("speaker links failed: {error}");
                self.target_failed
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    /// Give bills the names they actually have and fold the duplicates those
    /// wrong names created. Needs no LLM.
    async fn run_bill_names(&self, pipeline: &IngestPipeline<PostgresStore>) {
        match pipeline.ingest_bill_names(self.concurrency).await {
            Ok(bills) => log::info!("bill names: {bills} bill(s) on record"),
            Err(error) => log::error!("bill names failed: {error}"),
        }
    }
}

#[derive(ValueEnum, Clone)]
enum EnrichTarget {
    BillMentions,
    BillJourneys,
    CommitteeReports,
    BillSpeakers,
    Topics,
    TopicSpeakers,
    Sittings,
    Youtube,
    Standings,
    BillStages,
    BillDocuments,
    BillNames,
    NewsFeeds,
    News,
    SpeakerLinks,
    KenyaLawBills,
    Committees,
}

impl Display for EnrichTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BillMentions => write!(f, "bill-mentions"),
            Self::BillJourneys => write!(f, "bill-journeys"),
            Self::CommitteeReports => write!(f, "committee-reports"),
            Self::BillSpeakers => write!(f, "bill-speakers"),
            Self::Topics => write!(f, "topics"),
            Self::TopicSpeakers => write!(f, "topic-speakers"),
            Self::Sittings => write!(f, "sittings"),
            Self::Youtube => write!(f, "youtube"),
            Self::Standings => write!(f, "standings"),
            Self::BillStages => write!(f, "bill-stages"),
            Self::BillDocuments => write!(f, "bill-documents"),
            Self::BillNames => write!(f, "bill-names"),
            Self::NewsFeeds => write!(f, "news-feeds"),
            Self::News => write!(f, "news"),
            Self::SpeakerLinks => write!(f, "speaker-links"),
            Self::KenyaLawBills => write!(f, "kenya-law-bills"),
            Self::Committees => write!(f, "committees"),
        }
    }
}

/// HTTP client for news feeds and outlet homepages.
fn news_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .user_agent("Mozilla/5.0 (compatible; msingi-pipeline)")
        .build()
        .unwrap_or_else(|e| {
            log::error!("news: failed to build HTTP client: {e}");
            process::exit(1);
        })
}

/// GET a page as text, treating any non-success status as an error.
/// How long to wait before retrying a feed whose first page failed.
const FEED_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(5);

async fn fetch_text(client: &reqwest::Client, url: &str) -> Result<String, String> {
    let response = client.get(url).send().await.map_err(|e| e.to_string())?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    response.text().await.map_err(|e| e.to_string())
}

/// Parse a `YYYY-MM-DD` flag value, naming the expected shape on failure.
fn parse_date(s: &str) -> Result<NaiveDate, String> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|_| format!("expected YYYY-MM-DD, got '{s}'"))
}

/// Parse the flags, connect and migrate, then run the subcommand.
fn parse_size_limit(value: &str) -> Result<Option<u64>, String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    value
        .parse()
        .map(Some)
        .map_err(|_| format!("expected megabytes, got {value:?}"))
}

/// Stop with a clear message when the database refuses writes, and warn as
/// it nears its plan's disk limit (#179). Inside GitHub Actions the message
/// is also an annotation on the run.
async fn check_storage(store: &PostgresStore, limit_mb: Option<u64>) {
    let health = match store.storage_health().await {
        Ok(health) => health,
        Err(e) => {
            log::warn!("Could not read the database's size: {e}");
            return;
        }
    };
    let in_actions = std::env::var_os("GITHUB_ACTIONS").is_some();
    match health.verdict(limit_mb) {
        StorageVerdict::Ok => {}
        StorageVerdict::NearLimit { size_mb, limit_mb } => {
            let message = format!(
                "The database is {size_mb} MB, {}% of its {limit_mb} MB limit. Writes stop when it is full.",
                size_mb * 100 / limit_mb
            );
            log::warn!("{message}");
            if in_actions {
                println!("::warning title=Database nearly full::{message}");
            }
        }
        StorageVerdict::ReadOnly { size_mb } => {
            let message = format!(
                "The database is read-only (default_transaction_read_only = on) at {size_mb} MB. Supabase does this when a project outgrows its plan's disk; free space or upgrade the plan before running the pipeline."
            );
            log::error!("{message}");
            if in_actions {
                println!("::error title=Database is read-only::{message}");
            }
            process::exit(1);
        }
    }
}

#[tokio::main]
async fn main() {
    env_logger::Builder::new()
        .filter_level(log::LevelFilter::Info)
        .init();

    let cli = Cli::parse();

    let store = PostgresStore::connect(&cli.database_url)
        .await
        .unwrap_or_else(|e| {
            log::error!("DB connect failed: {e}");
            process::exit(1);
        });

    let size_limit_mb = parse_size_limit(cli.db_size_limit_mb.as_deref().unwrap_or_default())
        .unwrap_or_else(|e| {
            log::error!("Invalid --db-size-limit-mb: {e}");
            process::exit(1);
        });
    check_storage(&store, size_limit_mb).await;

    store.migrate().await.unwrap_or_else(|e| {
        log::error!("Migration failed: {e}");
        process::exit(1);
    });

    let scraper = MzalendoHansardScraper::new().unwrap_or_else(|e| {
        log::error!("Failed to create scraper: {e}");
        process::exit(1);
    });

    match cli.command {
        Command::Ingest(cmd) => {
            let pipeline = match &cli.metrics_url {
                Some(url) => {
                    log::info!("Metrics: pushing to {url}");
                    IngestPipeline::new(scraper, store)
                        .with_dry_run(cmd.dry_run)
                        .with_refresh_existing(cmd.refresh_existing)
                        .with_metrics(PrometheusPushSink::new(url, "msingi-pipeline"))
                }
                None => IngestPipeline::new(scraper, store)
                    .with_dry_run(cmd.dry_run)
                    .with_refresh_existing(cmd.refresh_existing)
                    .with_metrics(NoopSink),
            };
            cmd.run(&pipeline).await;
        }
        Command::Enrich(cmd) => {
            let pipeline = match &cli.metrics_url {
                Some(url) => {
                    log::info!("Metrics: pushing to {url}");
                    let llm = cmd
                        .summarizer()
                        .with_metrics(Arc::new(PrometheusPushSink::new(url, "msingi-pipeline")));
                    IngestPipeline::new(scraper, store)
                        .with_summarizer(llm)
                        .with_dry_run(cmd.dry_run)
                        .with_metrics(PrometheusPushSink::new(url, "msingi-pipeline"))
                }
                None => {
                    let llm = cmd.summarizer();
                    IngestPipeline::new(scraper, store)
                        .with_summarizer(llm)
                        .with_dry_run(cmd.dry_run)
                        .with_metrics(NoopSink)
                }
            };
            cmd.run(&pipeline).await;
        }
        Command::ParliamentSources(cmd) => cmd.run(&store).await,
        Command::MergeJointSittings(cmd) => cmd.run(&store).await,
        Command::FixSessions(cmd) => cmd.run(&store).await,
        Command::FixBills(cmd) => cmd.run(&store).await,
        Command::LinkCommitteeReports(cmd) => cmd.run(&store).await,
        Command::ParliamentTranscripts(cmd) => {
            let pipeline = IngestPipeline::new(scraper, store)
                .with_dry_run(cmd.dry_run)
                .with_metrics(NoopSink);
            cmd.run(&pipeline).await;
        }
        Command::Reextract(cmd) => {
            let pipeline = IngestPipeline::new(scraper, store)
                .with_dry_run(cmd.dry_run)
                .with_metrics(NoopSink);
            cmd.run(&pipeline).await;
        }
    }
}
