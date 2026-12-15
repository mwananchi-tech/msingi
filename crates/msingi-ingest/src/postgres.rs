use async_trait::async_trait;

mod sitting_rows;
use sqlx::{PgPool, Postgres, Transaction};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

use chrono::{DateTime, Datelike, NaiveDate, NaiveTime, Utc};
use msingi::{CommitteeDetail, HansardSitting, House, KenyaLawBill};

use crate::{
    Result,
    bill_identity::{BillKey, BillRepairPlan, RepairBill, Target, plan_bill_repair},
    bill_match::BillIdentity,
    bill_name::{BillNamePlan, BillNamingState},
    committees::{HouseMember, external_key as committee_external_key},
    extract::{ExtractedBillMention, ExtractedTopic},
    kenya_law_bills::HeldBill,
    news::{MatchTerms, NewsArticle, NewsSubject, NewsSubjectKind},
    parliament_sources::{HeldSitting, PARLIAMENT_SOURCE_KEY, known_session},
    store::{
        BillMentionContext, DataStore, IngestionRunCompletion, MemberProfileData, MemberRecord,
        MemberSourceIdentity, ParliamentTranscriptTarget, PendingBillAppearanceSummary,
        PendingBillJourneySummary, PendingBillSummary, PendingSittingSummary,
        PendingSittingYoutube, PendingTopicAppearanceSummary, PendingTopicSummary,
        SittingReconciliation, SittingSourceIdentity, SpeakerRecord, normalize_member_name,
    },
    youtube::{SectionAnchor, TranscriptSegment},
};

#[cfg(test)]
const SOURCE_IDENTITY_MIGRATION: &str =
    include_str!("../migrations/0015_source_identity_foundation.sql");
#[cfg(test)]
const DERIVED_RECONCILIATION_MIGRATION: &str =
    include_str!("../migrations/0016_derived_reconciliation.sql");
#[cfg(test)]
const INGESTION_RUN_ACCOUNTING_MIGRATION: &str =
    include_str!("../migrations/0017_ingestion_run_accounting.sql");
#[cfg(test)]
const SITTING_PARLIAMENT_MIGRATION: &str =
    include_str!("../migrations/0018_sitting_parliament.sql");
#[cfg(test)]
const SPEAKER_CONTEXT_MIGRATION: &str = include_str!("../migrations/0019_speaker_context.sql");
#[cfg(test)]
const SITTING_YOUTUBE_TRANSCRIPT_MIGRATION: &str =
    include_str!("../migrations/0020_sitting_youtube_transcript.sql");
#[cfg(test)]
const SITTING_TRANSCRIPT_SEGMENTS_MIGRATION: &str =
    include_str!("../migrations/0021_sitting_transcript_segments.sql");
#[cfg(test)]
const SITTING_SECTION_TIMESTAMPS_MIGRATION: &str =
    include_str!("../migrations/0022_sitting_section_timestamps.sql");
#[cfg(test)]
const MEMBER_COUNTY_MIGRATION: &str = include_str!("../migrations/0023_member_county.sql");
#[cfg(test)]
const MEMBER_STANDING_MIGRATION: &str = include_str!("../migrations/0024_member_standing.sql");
#[cfg(test)]
const BILL_STAGE_MIGRATION: &str = include_str!("../migrations/0025_bill_stage.sql");
#[cfg(test)]
const BILL_DOCUMENT_MIGRATION: &str = include_str!("../migrations/0026_bill_document.sql");
#[cfg(test)]
const BILL_NAME_MIGRATION: &str = include_str!("../migrations/0027_bill_name.sql");
#[cfg(test)]
const NEWS_MIGRATION: &str = include_str!("../migrations/0028_news.sql");
#[cfg(test)]
const SPEAKER_SEATS_MIGRATION: &str = include_str!("../migrations/0029_speaker_seats.sql");
#[cfg(test)]
const SPEAKER_NAME_CHECK_MIGRATION: &str =
    include_str!("../migrations/0030_speaker_name_check.sql");
#[cfg(test)]
const PARLIAMENT_SOURCE_MIGRATION: &str = include_str!("../migrations/0031_parliament_source.sql");
#[cfg(test)]
const KENYA_LAW_MIGRATION: &str = include_str!("../migrations/0032_kenya_law.sql");
#[cfg(test)]
const COMMITTEES_MIGRATION: &str = include_str!("../migrations/0033_committees.sql");
#[cfg(test)]
const SITTING_CAPTIONS_MIGRATION: &str = include_str!("../migrations/0034_sitting_captions.sql");
#[cfg(test)]
const PARTY_ABBREVIATION_MIGRATION: &str =
    include_str!("../migrations/0035_party_abbreviation.sql");
#[cfg(test)]
const SUMMARY_SEARCH_MIGRATION: &str = include_str!("../migrations/0036_summary_search.sql");
#[cfg(test)]
const BILL_IDENTITY_MIGRATION: &str = include_str!("../migrations/0037_bill_identity.sql");
#[cfg(test)]
const COMMITTEE_REPORT_BILLS_MIGRATION: &str =
    include_str!("../migrations/0038_committee_report_bills.sql");
#[cfg(test)]
const COMMITTEE_REPORT_SUMMARIES_MIGRATION: &str =
    include_str!("../migrations/0039_committee_report_summaries.sql");

/// id, name, bill_number, year, kenya_law_work, first debate
type HeldBillRow = (
    Uuid,
    String,
    Option<String>,
    Option<i32>,
    Option<String>,
    Option<NaiveDate>,
);

/// id, date, house, session_type, raw_json, needs_link, needs_transcript,
/// youtube_url, the listing's youtube_url
type PendingYoutubeRow = (
    Uuid,
    NaiveDate,
    String,
    String,
    serde_json::Value,
    bool,
    bool,
    Option<String>,
    Option<String>,
);

/// How full the database is, from [`PostgresStore::storage_health`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StorageHealth {
    pub size_bytes: u64,
    pub read_only: bool,
}

impl StorageHealth {
    /// What to say about it, given the plan's disk limit in megabytes: an
    /// error when writes are refused, a warning from 80% of the limit.
    pub fn verdict(&self, limit_mb: Option<u64>) -> StorageVerdict {
        let size_mb = self.size_bytes / 1_000_000;
        if self.read_only {
            return StorageVerdict::ReadOnly { size_mb };
        }
        match limit_mb {
            Some(limit_mb) if limit_mb > 0 && size_mb * 100 >= limit_mb * 80 => {
                StorageVerdict::NearLimit { size_mb, limit_mb }
            }
            _ => StorageVerdict::Ok,
        }
    }
}

/// See [`StorageHealth::verdict`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageVerdict {
    Ok,
    NearLimit { size_mb: u64, limit_mb: u64 },
    ReadOnly { size_mb: u64 },
}

/// Fold copies of one sitting into `survivor`, inside `tx`.
///
/// The survivor takes the copies' sources, so their URLs still resolve to
/// it, and any video, captions or section timestamps it lacks. The copies
/// are then deleted with their derived rows, which only repeat the
/// survivor's.
async fn fold_sittings(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    survivor: Uuid,
    duplicates: &[Uuid],
) -> Result<()> {
    sqlx::query(
        r#"
        UPDATE sittings sv SET
            youtube_url = COALESCE(sv.youtube_url,
                (SELECT d.youtube_url FROM sittings d
                 WHERE d.id = ANY($2) AND d.youtube_url IS NOT NULL
                 ORDER BY d.id LIMIT 1)),
            youtube_transcript = COALESCE(sv.youtube_transcript,
                (SELECT d.youtube_transcript FROM sittings d
                 WHERE d.id = ANY($2) AND d.youtube_transcript IS NOT NULL
                 ORDER BY d.id LIMIT 1))
        WHERE sv.id = $1
        "#,
    )
    .persistent(false)
    .bind(survivor)
    .bind(duplicates)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        r#"
        INSERT INTO sitting_captions (sitting_id, segments)
        SELECT $1, c.segments FROM sitting_captions c
        WHERE c.sitting_id = ANY($2)
        ORDER BY c.sitting_id LIMIT 1
        ON CONFLICT (sitting_id) DO NOTHING
        "#,
    )
    .persistent(false)
    .bind(survivor)
    .bind(duplicates)
    .execute(&mut **tx)
    .await?;
    // One copy's timestamps, and only when the survivor has none: two sets
    // would collide on the section identity.
    sqlx::query(
        r#"
        UPDATE sitting_section_timestamps SET sitting_id = $1
        WHERE sitting_id = (SELECT t.sitting_id FROM sitting_section_timestamps t
                            WHERE t.sitting_id = ANY($2)
                            ORDER BY t.sitting_id LIMIT 1)
          AND NOT EXISTS (SELECT 1 FROM sitting_section_timestamps t WHERE t.sitting_id = $1)
        "#,
    )
    .persistent(false)
    .bind(survivor)
    .bind(duplicates)
    .execute(&mut **tx)
    .await?;
    sqlx::query("UPDATE sitting_sources SET sitting_id = $1 WHERE sitting_id = ANY($2)")
        .persistent(false)
        .bind(survivor)
        .bind(duplicates)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM sittings WHERE id = ANY($1)")
        .persistent(false)
        .bind(duplicates)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// One day's copies of a joint sitting, folded into `survivor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JointSittingMerge {
    pub date: NaiveDate,
    pub survivor: Uuid,
    pub duplicates: Vec<Uuid>,
}

/// id, house, date, session_type, start_time, from_parliament, size
type HeldSessionRow = (Uuid, String, NaiveDate, String, Option<String>, bool, i64);

/// id, house, date, session_type, pdf_url, youtube_url, start_time
type HeldSittingRow = (
    Uuid,
    String,
    NaiveDate,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// The lowest name score at which a speaker is linked by name.
const NAME_MATCH_MIN_SCORE: f64 = 0.45;

/// The lowest name score at which a speaker whose profile link was rejected
/// or found no member, and whose name states no seat, is linked by name.
/// Nothing else checks such a match, so only a near-exact name will do.
const UNSEATED_LINK_NAME_MATCH_MIN_SCORE: f64 = 0.9;

const MIGRATIONS: &str = concat!(
    include_str!("../migrations/0001_init.sql"),
    "\n",
    include_str!("../migrations/0002_bill_speakers.sql"),
    "\n",
    include_str!("../migrations/0004_members.sql"),
    "\n",
    include_str!("../migrations/0005_topics.sql"),
    "\n",
    include_str!("../migrations/0006_contribution_text.sql"),
    "\n",
    include_str!("../migrations/0007_member_enrichment.sql"),
    "\n",
    include_str!("../migrations/0008_fix_bill_mentions_unique.sql"),
    "\n",
    include_str!("../migrations/0009_bill_sponsor_id.sql"),
    "\n",
    include_str!("../migrations/0010_bill_summary.sql"),
    "\n",
    include_str!("../migrations/0011_sitting_youtube.sql"),
    "\n",
    include_str!("../migrations/0012_sitting_generated_summary.sql"),
    "\n",
    include_str!("../migrations/0013_summary_model.sql"),
    "\n",
    include_str!("../migrations/0014_topic_summary.sql"),
    "\n",
    include_str!("../migrations/0015_source_identity_foundation.sql"),
    "\n",
    include_str!("../migrations/0016_derived_reconciliation.sql"),
    "\n",
    include_str!("../migrations/0017_ingestion_run_accounting.sql"),
    "\n",
    include_str!("../migrations/0018_sitting_parliament.sql"),
    "\n",
    include_str!("../migrations/0019_speaker_context.sql"),
    "\n",
    include_str!("../migrations/0020_sitting_youtube_transcript.sql"),
    "\n",
    include_str!("../migrations/0021_sitting_transcript_segments.sql"),
    "\n",
    include_str!("../migrations/0022_sitting_section_timestamps.sql"),
    "\n",
    include_str!("../migrations/0023_member_county.sql"),
    "\n",
    include_str!("../migrations/0024_member_standing.sql"),
    "\n",
    include_str!("../migrations/0025_bill_stage.sql"),
    "\n",
    include_str!("../migrations/0026_bill_document.sql"),
    "\n",
    include_str!("../migrations/0027_bill_name.sql"),
    "\n",
    include_str!("../migrations/0028_news.sql"),
    "\n",
    include_str!("../migrations/0029_speaker_seats.sql"),
    "\n",
    include_str!("../migrations/0030_speaker_name_check.sql"),
    "\n",
    include_str!("../migrations/0031_parliament_source.sql"),
    "\n",
    include_str!("../migrations/0032_kenya_law.sql"),
    "\n",
    include_str!("../migrations/0033_committees.sql"),
    "\n",
    include_str!("../migrations/0034_sitting_captions.sql"),
    "\n",
    include_str!("../migrations/0035_party_abbreviation.sql"),
    "\n",
    include_str!("../migrations/0036_summary_search.sql"),
    "\n",
    include_str!("../migrations/0037_bill_identity.sql"),
    "\n",
    include_str!("../migrations/0038_committee_report_bills.sql"),
    "\n",
    include_str!("../migrations/0039_committee_report_summaries.sql"),
);

const UPDATE_SITTING_SQL: &str = r#"
    UPDATE sittings SET
        source    = COALESCE($7, source),
        house     = COALESCE($8, house),
        summary   = COALESCE($1, summary),
        sentiment = COALESCE($2, sentiment),
        pdf_url   = COALESCE($3, pdf_url),
        raw_json  = $4,
        parliament = COALESCE($5, parliament),
        generated_summary_stale_at = CASE
            WHEN generated_summary IS NOT NULL
             AND generated_summary_input_hash IS DISTINCT FROM md5($4::jsonb::text)
            THEN COALESCE(generated_summary_stale_at, now())
            ELSE generated_summary_stale_at
        END
    WHERE id = $6
"#;

const INSERT_SITTING_SQL: &str = r#"
    INSERT INTO sittings
        (id, url, house, date, session_type, source, summary, sentiment, pdf_url, raw_json, parliament)
    VALUES
        (uuid_generate_v4(), $1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
    ON CONFLICT (url) DO UPDATE SET
        summary   = COALESCE(EXCLUDED.summary, sittings.summary),
        sentiment = COALESCE(EXCLUDED.sentiment, sittings.sentiment),
        pdf_url   = COALESCE(EXCLUDED.pdf_url, sittings.pdf_url),
        raw_json  = EXCLUDED.raw_json,
        parliament = COALESCE(EXCLUDED.parliament, sittings.parliament),
        generated_summary_stale_at = CASE
            WHEN sittings.generated_summary IS NOT NULL
             AND sittings.generated_summary_input_hash IS DISTINCT FROM md5(EXCLUDED.raw_json::text)
            THEN COALESCE(sittings.generated_summary_stale_at, now())
            ELSE sittings.generated_summary_stale_at
        END
    RETURNING id
"#;

const FIND_MEMBER_SOURCE_BY_EXTERNAL_KEY_SQL: &str = r#"
    SELECT member_id, id
    FROM member_sources
    WHERE data_source_id = $1 AND external_key = $2
"#;

const FIND_MEMBER_SOURCE_BY_URL_SQL: &str = r#"
    SELECT member_id, id
    FROM member_sources
    WHERE data_source_id = $1 AND normalized_url = $2
"#;

const FIND_CANONICAL_MEMBER_SQL: &str = r#"
    SELECT id
    FROM members
    WHERE lower(regexp_replace(btrim(name), '\s+', ' ', 'g')) = $1
      AND house = $2
      AND parliament = $3
      AND constituency IS NOT DISTINCT FROM $4
    LIMIT 2
    FOR UPDATE
"#;

const UPDATE_CANONICAL_MEMBER_SQL: &str = r#"
    UPDATE members SET
        name         = $1,
        role         = COALESCE($2, role),
        constituency = COALESCE($3, constituency),
        county       = COALESCE($4, county)
    WHERE id = $5
"#;

const INSERT_MEMBER_SOURCE_SQL: &str = r#"
    INSERT INTO member_sources
        (member_id, data_source_id, external_key, source_url, normalized_url, raw_metadata)
    VALUES ($1, $2, $3, $4, $5, $6)
"#;

#[derive(Debug, Clone)]
pub struct PostgresStore {
    pool: PgPool,
}

/// The advisory lock every migration run takes, so only one job migrates at
/// a time. Any fixed number works.
const MIGRATION_LOCK_KEY: i64 = 0x6d73_696e_6769;

/// The one-row record of which migration script last ran. Created under the
/// migration lock, since two concurrent `CREATE TABLE IF NOT EXISTS` race.
const MIGRATION_RECORD_SQL: &str = r#"
    CREATE TABLE IF NOT EXISTS msingi_migrations (
        id          INT         PRIMARY KEY CHECK (id = 1),
        script_hash TEXT        NOT NULL,
        applied_at  TIMESTAMPTZ NOT NULL DEFAULT now()
    )
"#;

/// Whether the recorded script is this build's.
const MIGRATIONS_APPLIED_SQL: &str = r#"
    SELECT coalesce(
        (SELECT script_hash = md5($1) FROM msingi_migrations WHERE id = 1),
        false)
"#;

impl PostgresStore {
    pub async fn connect(database_url: &str) -> Result<Self> {
        // persistent(false) on every query uses PostgreSQL's unnamed prepared statement slot,
        // which the server overwrites on each use rather than accumulating named statements
        // (sqlx_s_1, sqlx_s_2, ...) that persist across connection reuse by a pooler.
        // A small pool: the pipeline never runs more than a handful of queries
        // at once, and a session-mode pooler caps clients across every job
        // sharing the database.
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(5)
            .connect(database_url)
            .await?;
        Ok(Self { pool })
    }

    pub fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }

    /// The members of both Houses in one parliament, for matching committee
    /// members.
    pub async fn house_members(&self, parliament: &str) -> Result<Vec<HouseMember>> {
        // Each member under their own name, and under the names Hansard's
        // speakers linked to them use, without the "(Constituency, Party)".
        let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
            r#"
            SELECT id, house, name FROM members WHERE parliament = $1
            UNION
            SELECT m.id, m.house, btrim(regexp_replace(s.name, '\(.*$', ''))
            FROM speakers s JOIN members m ON m.id = s.member_id
            WHERE m.parliament = $1
            "#,
        )
        .persistent(false)
        .bind(parliament)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, house, name)| {
                let house = match house.as_str() {
                    "National Assembly" => House::NationalAssembly,
                    "Senate" => House::Senate,
                    _ => return None,
                };
                Some(HouseMember { id, house, name })
            })
            .collect())
    }

    /// Store one committee's page in one transaction: the committee, then
    /// its members and reports. Members and reports the page no longer lists
    /// are marked inactive, never deleted.
    pub async fn store_committee(
        &self,
        detail: &CommitteeDetail,
        links: &HashMap<String, Uuid>,
    ) -> Result<()> {
        let committee = &detail.committee;
        let mut tx = self.pool.begin().await?;
        let (committee_id,): (Uuid,) = sqlx::query_as(
            r#"
            INSERT INTO committees (house, parliament, name, category, url, external_key)
            VALUES ($1, $2, $3, $4, $5, $6)
            ON CONFLICT (parliament, house, external_key) DO UPDATE SET
                name = EXCLUDED.name,
                category = EXCLUDED.category,
                url = EXCLUDED.url,
                active = true,
                last_seen_at = now(),
                updated_at = CASE
                    WHEN (committees.name, committees.category, committees.url, committees.active)
                         IS DISTINCT FROM (EXCLUDED.name, EXCLUDED.category, EXCLUDED.url, true)
                    THEN now() ELSE committees.updated_at END
            RETURNING id
            "#,
        )
        .persistent(false)
        .bind(committee.house.to_string())
        .bind(&committee.parliament)
        .bind(&committee.name)
        .bind(committee.category.as_deref())
        .bind(&committee.url)
        .bind(committee_external_key(committee))
        .fetch_one(&mut *tx)
        .await?;

        sqlx::query("UPDATE committee_members SET active = false WHERE committee_id = $1")
            .persistent(false)
            .bind(committee_id)
            .execute(&mut *tx)
            .await?;
        for member in &detail.members {
            sqlx::query(
                r#"
                INSERT INTO committee_members
                    (committee_id, member_id, printed_name, role, profile_url)
                VALUES ($1, $2, $3, $4, $5)
                ON CONFLICT (committee_id, printed_name) DO UPDATE SET
                    member_id = EXCLUDED.member_id,
                    role = EXCLUDED.role,
                    profile_url = EXCLUDED.profile_url,
                    active = true,
                    last_seen_at = now()
                "#,
            )
            .persistent(false)
            .bind(committee_id)
            .bind(links.get(&member.name))
            .bind(&member.name)
            .bind(member.role.as_str())
            .bind(member.profile_url.as_deref())
            .execute(&mut *tx)
            .await?;
        }

        sqlx::query("UPDATE committee_reports SET active = false WHERE committee_id = $1")
            .persistent(false)
            .bind(committee_id)
            .execute(&mut *tx)
            .await?;
        for report in &detail.reports {
            sqlx::query(
                r#"
                INSERT INTO committee_reports
                    (committee_id, title, url, file_name, uploaded_month)
                VALUES ($1, $2, $3, $4, $5)
                ON CONFLICT (committee_id, url) DO UPDATE SET
                    title = EXCLUDED.title,
                    file_name = EXCLUDED.file_name,
                    uploaded_month = EXCLUDED.uploaded_month,
                    active = true,
                    last_seen_at = now()
                "#,
            )
            .persistent(false)
            .bind(committee_id)
            .bind(&report.title)
            .bind(&report.url)
            .bind(report.file_name.as_deref())
            .bind(report.uploaded)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Committee reports about a bill that have no summary yet, newest
    /// first. A report skipped as unreadable waits 30 days before it is
    /// fetched again.
    pub async fn pending_report_summaries(
        &self,
        limit: u32,
    ) -> Result<Vec<crate::committee_report_summary::PendingReportSummary>> {
        let rows = sqlx::query_as::<
            _,
            (
                Uuid,
                String,
                String,
                Option<NaiveDate>,
                String,
                Option<String>,
                String,
            ),
        >(
            r#"
            SELECT r.id, r.title, r.url, r.uploaded_month, c.name, c.house, b.name
            FROM committee_reports r
            JOIN committees c ON c.id = r.committee_id
            JOIN bills b ON b.id = r.bill_id
            WHERE r.active
              AND r.summary IS NULL
              AND (r.summary_checked_at IS NULL
                   OR r.summary_checked_at < now() - interval '30 days')
            ORDER BY r.uploaded_month DESC NULLS LAST, r.id
            LIMIT $1
            "#,
        )
        .persistent(false)
        .bind(limit as i32)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(report_id, title, url, uploaded_month, committee, house, bill)| {
                    crate::committee_report_summary::PendingReportSummary {
                        report_id,
                        title,
                        url,
                        uploaded_month,
                        committee,
                        house,
                        bill,
                    }
                },
            )
            .collect())
    }

    /// Store a report's summary, with a hash of the text it was written from.
    pub async fn store_report_summary(
        &self,
        report_id: Uuid,
        summary: &str,
        model: &str,
        text: &str,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE committee_reports SET
                summary = $1, summary_model = $2, summary_input_hash = md5($3),
                summary_generated_at = now(), summary_checked_at = now(),
                summary_skip_reason = NULL
            WHERE id = $4
            "#,
        )
        .persistent(false)
        .bind(summary)
        .bind(model)
        .bind(text)
        .bind(report_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Record that a report could not be read, and why, so it waits 30
    /// days before the next try.
    pub async fn skip_report_summary(&self, report_id: Uuid, reason: &str) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE committee_reports
            SET summary_checked_at = now(), summary_skip_reason = $1
            WHERE id = $2
            "#,
        )
        .persistent(false)
        .bind(reason)
        .bind(report_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Link every active committee report to the bill its title names
    /// (see [`crate::committee_report_bill`]), and unlink any whose title
    /// no longer names one we hold. With `dry_run`, only count.
    pub async fn link_committee_reports(&self, dry_run: bool) -> Result<ReportLinks> {
        use crate::committee_report_bill::{ReportableBill, StoredReport, bill_for_report};

        type ReportRow = (
            Uuid,
            String,
            Option<String>,
            Option<NaiveDate>,
            Option<Uuid>,
        );
        let reports: Vec<ReportRow> = sqlx::query_as(
            r#"
            SELECT id, title, file_name, uploaded_month, bill_id
            FROM committee_reports
            WHERE active
            "#,
        )
        .persistent(false)
        .fetch_all(&self.pool)
        .await?;
        type BillRow = (Uuid, String, Option<String>, Option<i32>, Vec<NaiveDate>);
        let bills: Vec<BillRow> = sqlx::query_as(
            r#"
            SELECT b.id, b.name, b.bill_number, b.year,
                   COALESCE(array_agg(bm.date) FILTER (WHERE bm.date IS NOT NULL), '{}')
            FROM bills b
            LEFT JOIN bill_mentions bm ON bm.bill_id = b.id AND bm.active
            GROUP BY b.id
            "#,
        )
        .persistent(false)
        .fetch_all(&self.pool)
        .await?;
        let bills: Vec<ReportableBill> = bills
            .into_iter()
            .map(|(id, name, number, year, dates)| ReportableBill {
                id,
                name,
                key: number.as_deref().and_then(BillKey::parse),
                year,
                dates,
            })
            .collect();

        let mut links = ReportLinks {
            reports: reports.len() as u64,
            dry_run,
            ..Default::default()
        };
        let mut changed_ids: Vec<Uuid> = Vec::new();
        let mut changed_bills: Vec<Option<Uuid>> = Vec::new();
        for (id, title, file_name, uploaded, bill_id) in reports {
            let report = StoredReport {
                id,
                title,
                file_name,
                uploaded,
                bill_id,
            };
            let found = bill_for_report(&report, &bills);
            if found.is_some() {
                links.linked += 1;
            }
            if found != report.bill_id {
                changed_ids.push(report.id);
                changed_bills.push(found);
            }
        }
        links.changed = changed_ids.len() as u64;
        if dry_run || changed_ids.is_empty() {
            return Ok(links);
        }
        sqlx::query(
            r#"
            UPDATE committee_reports r SET bill_id = t.bill_id
            FROM UNNEST($1::UUID[], $2::UUID[]) AS t(id, bill_id)
            WHERE r.id = t.id
            "#,
        )
        .persistent(false)
        .bind(&changed_ids)
        .bind(&changed_bills)
        .execute(&self.pool)
        .await?;
        Ok(links)
    }

    /// Mark a House's committees in a parliament inactive when a complete
    /// read of its menu no longer lists them. Returns how many were marked.
    pub async fn deactivate_committees(
        &self,
        house: House,
        parliament: &str,
        keep: &[String],
    ) -> Result<u64> {
        let result = sqlx::query(
            r#"
            UPDATE committees SET active = false, updated_at = now()
            WHERE house = $1 AND parliament = $2 AND active
              AND NOT (external_key = ANY($3))
            "#,
        )
        .persistent(false)
        .bind(house.to_string())
        .bind(parliament)
        .bind(keep)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// The database's size in bytes and whether it refuses writes. Supabase
    /// turns on `default_transaction_read_only` when a project outgrows its
    /// plan's disk, and every write then fails (#179).
    pub async fn storage_health(&self) -> Result<StorageHealth> {
        let (size_bytes, read_only): (i64, String) = sqlx::query_as(
            "SELECT pg_database_size(current_database()), current_setting('default_transaction_read_only')",
        )
        .persistent(false)
        .fetch_one(&self.pool)
        .await?;
        Ok(StorageHealth {
            size_bytes: size_bytes.max(0) as u64,
            read_only: read_only == "on",
        })
    }

    /// Fold every copy of a joint sitting into one sitting per day (#174).
    ///
    /// mzalendo publishes a joint sitting of both Houses under each House,
    /// sometimes twice, so one joint sitting is held as several rows. A row
    /// is a joint sitting when it is labelled one, or its transcript opens
    /// with "JOINT SITTING OF THE NATIONAL ASSEMBLY AND THE SENATE". For each
    /// day, the row Parliament's PDF is attached to survives (else the
    /// National Assembly's, else the first): it takes the other rows'
    /// sources, so their URLs still resolve to it, and any video or captions
    /// it lacks; it is labelled joint; and the other rows are deleted with
    /// their derived rows, which only repeat the survivor's.
    /// Fold `duplicates` into `survivor` in one transaction: see
    /// [`fold_sittings`]. The copies are deleted.
    pub async fn fold_sittings_into(&self, survivor: Uuid, duplicates: &[Uuid]) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        fold_sittings(&mut tx, survivor, duplicates).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn merge_joint_sittings(&self, dry_run: bool) -> Result<Vec<JointSittingMerge>> {
        let days: Vec<(NaiveDate, Vec<Uuid>)> = sqlx::query_as(
            r#"
            SELECT s.date,
                   array_agg(s.id ORDER BY
                       EXISTS (SELECT 1 FROM sitting_sources ss
                               JOIN data_sources ds ON ds.id = ss.data_source_id
                               WHERE ss.sitting_id = s.id AND ds.source_key = $1) DESC,
                       (s.house = 'National Assembly') DESC,
                       s.id)
            FROM sittings s
            WHERE s.house = 'Joint Sitting'
               OR (s.raw_json->'sections'->0)::text
                  ILIKE '%JOINT SITTING OF THE NATIONAL ASSEMBLY AND THE SENATE%'
            GROUP BY s.date
            ORDER BY s.date
            "#,
        )
        .persistent(false)
        .bind(PARLIAMENT_SOURCE_KEY)
        .fetch_all(&self.pool)
        .await?;

        let mut merges = Vec::with_capacity(days.len());
        for (date, ids) in days {
            let Some((&survivor, duplicates)) = ids.split_first() else {
                continue;
            };
            let merge = JointSittingMerge {
                date,
                survivor,
                duplicates: duplicates.to_vec(),
            };
            if !dry_run {
                let mut tx = self.pool.begin().await?;
                fold_sittings(&mut tx, survivor, duplicates).await?;
                sqlx::query(
                    r#"
                    UPDATE sittings SET
                        house = 'Joint Sitting',
                        raw_json = jsonb_set(raw_json, '{house}', '"joint"')
                    WHERE id = $1
                    "#,
                )
                .persistent(false)
                .bind(survivor)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
            }
            merges.push(merge);
        }
        Ok(merges)
    }

    /// Every held sitting with what the session repair needs (#202).
    pub async fn held_sessions(&self) -> Result<Vec<crate::sessions::HeldSession>> {
        let rows: Vec<HeldSessionRow> = sqlx::query_as(
            r#"
                SELECT s.id, s.house, s.date, s.session_type,
                       s.raw_json->>'start_time',
                       EXISTS (SELECT 1 FROM sitting_sources ss
                               JOIN data_sources ds ON ds.id = ss.data_source_id
                               WHERE ss.sitting_id = s.id AND ds.source_key = $1),
                       octet_length(s.raw_json::text)::bigint
                FROM sittings s
                ORDER BY s.date, s.house, s.id
                "#,
        )
        .persistent(false)
        .bind(PARLIAMENT_SOURCE_KEY)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(id, house, date, session_type, start, from_parliament, size)| {
                    crate::sessions::HeldSession {
                        id,
                        house,
                        date,
                        session_type,
                        start_time: start
                            .and_then(|t| NaiveTime::parse_from_str(&t, "%H:%M:%S").ok()),
                        from_parliament,
                        size,
                        opening: None,
                    }
                },
            )
            .collect())
    }

    /// A fingerprint of each sitting's first five speeches, whitespace
    /// folded and each cut to 300 characters: copies of one sitting share
    /// it, and two sittings almost never do.
    pub async fn opening_fingerprints(
        &self,
        ids: &[Uuid],
    ) -> Result<std::collections::HashMap<Uuid, String>> {
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            r#"
            WITH speeches AS (
                SELECT s.id,
                       row_number() OVER (PARTITION BY s.id
                                          ORDER BY sec.ord, sub.ord NULLS FIRST, con.ord) AS n,
                       con.c->>'content' AS content
                FROM sittings s
                CROSS JOIN LATERAL jsonb_array_elements(s.raw_json->'sections')
                    WITH ORDINALITY sec(v, ord)
                LEFT JOIN LATERAL jsonb_array_elements(sec.v->'subsections')
                    WITH ORDINALITY sub(v, ord) ON TRUE
                CROSS JOIN LATERAL jsonb_array_elements(
                    COALESCE(sub.v->'contributions', sec.v->'contributions'))
                    WITH ORDINALITY con(c, ord)
                WHERE s.id = ANY($1)
            )
            SELECT id,
                   md5(string_agg(left(regexp_replace(content, '\s+', ' ', 'g'), 300),
                                  '|' ORDER BY n))
            FROM speeches
            WHERE n <= 5
            GROUP BY id
            "#,
        )
        .persistent(false)
        .bind(ids)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    /// Give every bill its own row and every row one bill, and take each
    /// sponsor from the bill's movers (`fix-bills`). Reads each sitting's
    /// stored transcript once, as the ingest would, plans the repair with
    /// [`plan_bill_repair`], and applies it in one transaction unless
    /// `dry_run`. Running it again on a repaired store changes nothing.
    pub async fn fix_bills(&self, dry_run: bool) -> Result<FixBillsReport> {
        use crate::bill_identity::{RepairMention, reading_for};
        use std::collections::BTreeMap;

        let (bills, debates) = self.bill_repair_rows().await?;
        let names: HashMap<Uuid, &str> = bills
            .iter()
            .map(|bill| (bill.id, bill.name.as_str()))
            .collect();
        let mut by_sitting: BTreeMap<Uuid, Vec<usize>> = BTreeMap::new();
        for (i, debate) in debates.iter().enumerate() {
            by_sitting.entry(debate.sitting_id).or_default().push(i);
        }

        let mut report = FixBillsReport {
            debates: debates.len(),
            sittings: by_sitting.len(),
            dry_run,
            ..Default::default()
        };
        let mut mentions: Vec<RepairMention> = Vec::with_capacity(debates.len());
        let mut movers: Vec<(Uuid, Option<MoverKey>)> = Vec::with_capacity(debates.len());
        for (sitting_id, indexes) in &by_sitting {
            let read = self
                .stored_sitting(*sitting_id)
                .await?
                .and_then(|(parliament, raw)| {
                    let sitting: HansardSitting = serde_json::from_value(raw).ok()?;
                    Some((parliament, crate::extract::extract_bills(&sitting)))
                });
            if read.is_none() {
                report.unreadable += 1;
            }
            for &i in indexes {
                let debate = &debates[i];
                let reading = read.as_ref().and_then(|(_, extracted)| {
                    reading_for(&debate.section_title, debate.stage.as_deref(), extracted)
                });
                let (name, key, mover) = match reading {
                    Some(reading) => (reading.name, reading.key, reading.mover),
                    None => (
                        names
                            .get(&debate.bill_id)
                            .copied()
                            .unwrap_or_default()
                            .to_string(),
                        BillKey::parse(&debate.section_title),
                        None,
                    ),
                };
                let parliament = read.as_ref().and_then(|(parliament, _)| parliament.clone());
                movers.push((
                    debate.id,
                    mover.zip(parliament).map(|(mover, parliament)| {
                        (mover.name, mover.url, debate.house.clone(), parliament)
                    }),
                ));
                mentions.push(RepairMention {
                    id: debate.id,
                    bill_id: debate.bill_id,
                    date: debate.date,
                    house: debate.house.clone(),
                    name,
                    key,
                });
            }
        }

        let plan = plan_bill_repair(&bills, &mentions);
        let mut into: BTreeMap<String, usize> = BTreeMap::new();
        for (_, target) in &plan.moves {
            let label = match target {
                Target::Held(id) => format!("{} [{id}]", names.get(id).copied().unwrap_or("?")),
                Target::New(index) => format!(
                    "new: {} ({})",
                    plan.new_bills[*index].name,
                    plan.new_bills[*index].key.printed()
                ),
            };
            *into.entry(label).or_default() += 1;
        }
        for (label, count) in into {
            report
                .details
                .push(format!("{count} debate(s) move to {label}"));
        }
        for (duplicate, survivor) in &plan.merges {
            report.details.push(format!(
                "merge {} [{duplicate}] into {} [{survivor}]",
                names.get(duplicate).copied().unwrap_or("?"),
                names.get(survivor).copied().unwrap_or("?")
            ));
        }
        for (copy, bill) in &plan.copies {
            report.details.push(format!(
                "fold copy {} [{copy}] into {} [{bill}]",
                names.get(copy).copied().unwrap_or("?"),
                names.get(bill).copied().unwrap_or("?")
            ));
        }
        for renumber in &plan.renumbered {
            report.details.push(format!(
                "{} [{}] takes its own number {}",
                names.get(&renumber.bill_id).copied().unwrap_or("?"),
                renumber.bill_id,
                renumber.key.printed()
            ));
        }
        report.planned_new = plan.new_bills.len();
        report.planned_moves = plan.moves.len();
        report.planned_merges = plan.merges.len() + plan.copies.len();
        report.planned_renumbers = plan.renumbered.len();
        report.with_mover = movers.iter().filter(|(_, mover)| mover.is_some()).count();
        if dry_run {
            return Ok(report);
        }

        let mut keys: Vec<MoverKey> = movers.iter().filter_map(|(_, key)| key.clone()).collect();
        keys.sort();
        keys.dedup();
        let speaker_ids = self.speaker_ids(&keys).await?;
        let movers: Vec<(Uuid, Option<Uuid>)> = movers
            .into_iter()
            .map(|(mention, key)| (mention, key.and_then(|key| speaker_ids.get(&key).copied())))
            .collect();
        report.applied = Some(self.apply_bill_repair(&plan, &movers).await?);
        Ok(report)
    }

    /// Every bill and every active debate, for `fix-bills`.
    pub async fn bill_repair_rows(&self) -> Result<(Vec<RepairBill>, Vec<StoredDebate>)> {
        let bills: Vec<(Uuid, String, Option<String>)> =
            sqlx::query_as("SELECT id, name, bill_number FROM bills")
                .persistent(false)
                .fetch_all(&self.pool)
                .await?;
        let debates: Vec<StoredDebateRow> = sqlx::query_as(
            r#"
                SELECT id, bill_id, sitting_id, date, house, section_title, stage
                FROM bill_mentions
                WHERE active
                "#,
        )
        .persistent(false)
        .fetch_all(&self.pool)
        .await?;
        Ok((
            bills
                .into_iter()
                .map(|(id, name, number)| RepairBill {
                    id,
                    name,
                    key: number.as_deref().and_then(BillKey::parse),
                })
                .collect(),
            debates
                .into_iter()
                .map(
                    |(id, bill_id, sitting_id, date, house, section_title, stage)| StoredDebate {
                        id,
                        bill_id,
                        sitting_id,
                        date,
                        house,
                        section_title,
                        stage,
                    },
                )
                .collect(),
        ))
    }

    /// The speaker row of each (name, url, house, parliament), created when
    /// missing, as a sitting's write would.
    pub async fn speaker_ids(
        &self,
        keys: &[(String, Option<String>, String, String)],
    ) -> Result<HashMap<(String, Option<String>, String, String), Uuid>> {
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        let names: Vec<&str> = keys.iter().map(|k| k.0.as_str()).collect();
        let urls: Vec<Option<&str>> = keys.iter().map(|k| k.1.as_deref()).collect();
        let houses: Vec<&str> = keys.iter().map(|k| k.2.as_str()).collect();
        let parliaments: Vec<&str> = keys.iter().map(|k| k.3.as_str()).collect();
        let rows: Vec<(Uuid, String, Option<String>, String, String)> = sqlx::query_as(
            r#"
            INSERT INTO speakers (id, name, url, house, parliament)
            SELECT uuid_generate_v4(), t.name, t.url, t.house, t.parliament
            FROM (SELECT DISTINCT * FROM UNNEST($1::TEXT[], $2::TEXT[], $3::TEXT[], $4::TEXT[]))
                AS t(name, url, house, parliament)
            ON CONFLICT (name, url, house, parliament) DO UPDATE SET name = EXCLUDED.name
            RETURNING id, name, url, house, parliament
            "#,
        )
        .persistent(false)
        .bind(&names)
        .bind(&urls)
        .bind(&houses)
        .bind(&parliaments)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, name, url, house, parliament)| ((name, url, house, parliament), id))
            .collect())
    }

    /// Apply a `fix-bills` plan in one transaction: create the new bills,
    /// move debates, merge emptied rows, renumber rows that carried another
    /// bill's number (clearing their tracker, document and Kenya Law links
    /// so those are matched again), mark changed journeys stale, record each
    /// debate's mover, and take every sponsor from the movers.
    pub async fn apply_bill_repair(
        &self,
        plan: &BillRepairPlan,
        movers: &[(Uuid, Option<Uuid>)],
    ) -> Result<BillRepairCounts> {
        let mut tx = self.pool.begin().await?;
        let mut counts = BillRepairCounts::default();

        // Movers first, so debates folded together below keep one. Only a
        // debate stored without a mover gets one: ingest writes movers as it
        // stores debates, and its choice stands.
        let (mentions, speakers): (Vec<Uuid>, Vec<Uuid>) = movers
            .iter()
            .filter_map(|(mention, speaker)| speaker.map(|speaker| (*mention, speaker)))
            .unzip();
        if !mentions.is_empty() {
            let updated = sqlx::query(
                r#"
                UPDATE bill_mentions bm SET mover_id = t.speaker
                FROM UNNEST($1::UUID[], $2::UUID[]) AS t(mention, speaker)
                WHERE bm.id = t.mention AND bm.mover_id IS NULL
                "#,
            )
            .persistent(false)
            .bind(&mentions)
            .bind(&speakers)
            .execute(&mut *tx)
            .await?;
            counts.movers = updated.rows_affected();
        }

        let mut new_ids: Vec<Uuid> = Vec::with_capacity(plan.new_bills.len());
        for bill in &plan.new_bills {
            let (id,): (Uuid,) = sqlx::query_as(
                r#"
                INSERT INTO bills (id, name, bill_number, year, house, updated_at)
                VALUES (uuid_generate_v4(), $1, $2, $3, $4, now())
                RETURNING id
                "#,
            )
            .persistent(false)
            .bind(&bill.name)
            .bind(bill.key.printed())
            .bind(bill.key.year)
            .bind(bill.key.house())
            .fetch_one(&mut *tx)
            .await?;
            new_ids.push(id);
        }
        counts.created = new_ids.len() as u64;

        if !plan.moves.is_empty() {
            let mentions: Vec<Uuid> = plan.moves.iter().map(|(mention, _)| *mention).collect();
            let targets: Vec<Uuid> = plan
                .moves
                .iter()
                .map(|(_, target)| match target {
                    Target::Held(id) => *id,
                    Target::New(index) => new_ids[*index],
                })
                .collect();
            sqlx::query(
                r#"
                CREATE TEMP TABLE mention_move (
                    mention UUID PRIMARY KEY,
                    target  UUID NOT NULL
                ) ON COMMIT DROP
                "#,
            )
            .persistent(false)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO mention_move (mention, target) SELECT * FROM UNNEST($1::UUID[], $2::UUID[])",
            )
            .persistent(false)
            .bind(&mentions)
            .bind(&targets)
            .execute(&mut *tx)
            .await?;
            move_mentions_in(&mut tx).await?;
            counts.moved = plan.moves.len() as u64;
        }

        merge_bills_in(&mut tx, &plan.merges).await?;
        counts.merged = plan.merges.len() as u64;

        for renumber in &plan.renumbered {
            sqlx::query(
                r#"
                UPDATE bills SET
                    bill_number = $2, year = $3, house = $4,
                    tracker_url = NULL, stage = NULL, stage_kind = NULL,
                    stage_date = NULL, stage_history = NULL, stage_checked_at = NULL,
                    document_url = NULL, document_kind = NULL, document_checked_at = NULL,
                    kenya_law_url = NULL, kenya_law_work = NULL, kenya_law_date = NULL,
                    name_checked_at = NULL, news_checked_at = NULL,
                    updated_at = now()
                WHERE id = $1
                "#,
            )
            .persistent(false)
            .bind(renumber.bill_id)
            .bind(renumber.key.printed())
            .bind(renumber.key.year)
            .bind(renumber.key.house())
            .execute(&mut *tx)
            .await?;
        }
        counts.renumbered = plan.renumbered.len() as u64;

        // Undebated copies fold in after renumbering, which clears links
        // that belonged to another number; theirs are this number's.
        merge_bills_in(&mut tx, &plan.copies).await?;
        counts.merged += plan.copies.len() as u64;

        // Their debates changed, so their journeys are written again; new
        // bills have none yet and are picked up as pending.
        let stale = sqlx::query(
            r#"
            UPDATE bills SET summary_stale_at = COALESCE(summary_stale_at, now())
            WHERE id = ANY($1) AND summary IS NOT NULL
            "#,
        )
        .persistent(false)
        .bind(&plan.touched)
        .execute(&mut *tx)
        .await?;
        counts.stale_journeys = stale.rows_affected();

        // A numbered bill started in the House its number names, whichever
        // House a debate was first stored from.
        counts.houses = sitting_rows::house_from_number(&mut tx).await?;

        counts.sponsors = sitting_rows::refresh_bill_sponsors(&mut tx, None).await?;
        tx.commit().await?;
        Ok(counts)
    }

    /// Apply a session repair: fold each group of copies into its survivor,
    /// then relabel. Each fold is one transaction, as in
    /// [`Self::merge_joint_sittings`].
    pub async fn apply_session_repairs(
        &self,
        plan: &crate::sessions::SessionRepairPlan,
    ) -> Result<()> {
        for fold in &plan.folds {
            let mut tx = self.pool.begin().await?;
            fold_sittings(&mut tx, fold.survivor, &fold.duplicates).await?;
            tx.commit().await?;
        }
        for relabel in &plan.relabels {
            sqlx::query(
                r#"
                UPDATE sittings SET
                    session_type = $2,
                    raw_json = jsonb_set(raw_json, '{session_type}', to_jsonb($2::text))
                WHERE id = $1
                "#,
            )
            .persistent(false)
            .bind(relabel.id)
            .bind(&relabel.to)
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }

    /// Every bill, as the Kenya Law matcher sees it.
    pub async fn held_bills(&self) -> Result<Vec<HeldBill>> {
        let rows: Vec<HeldBillRow> = sqlx::query_as(
            r#"
                SELECT b.id, b.name, b.bill_number, b.year, b.kenya_law_work,
                       (SELECT min(bm.date) FROM bill_mentions bm WHERE bm.bill_id = b.id)
                FROM bills b
                ORDER BY b.id
                "#,
        )
        .persistent(false)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(id, name, bill_number, year, kenya_law_work, first_debated)| HeldBill {
                    id,
                    name,
                    bill_number,
                    year,
                    kenya_law_work,
                    first_debated,
                },
            )
            .collect())
    }

    /// Link a held bill to its Kenya Law entry. Fills the year, number and
    /// House only where the bill has none, and leaves the name alone. A bill
    /// already linked the same way is not touched.
    pub async fn link_kenya_law_bill(&self, bill_id: Uuid, bill: &KenyaLawBill) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE bills SET
                kenya_law_url  = $2,
                kenya_law_work = $3,
                kenya_law_date = $4,
                house          = COALESCE(house, $5),
                year           = COALESCE(year, $6),
                bill_number    = COALESCE(bill_number, $7),
                updated_at     = now()
            WHERE id = $1
              AND (kenya_law_url  IS DISTINCT FROM $2
                OR kenya_law_work IS DISTINCT FROM $3
                OR kenya_law_date IS DISTINCT FROM $4
                OR house IS NULL OR year IS NULL
                OR (bill_number IS NULL AND $7::text IS NOT NULL))
            "#,
        )
        .persistent(false)
        .bind(bill_id)
        .bind(&bill.url)
        .bind(&bill.work)
        .bind(bill.date)
        .bind(bill.house.to_string())
        .bind(bill.year)
        .bind(bill.bill_number())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Add a bill only Kenya Law knows. Returns false when the name is
    /// already taken, so nothing was added.
    pub async fn insert_kenya_law_bill(&self, name: &str, bill: &KenyaLawBill) -> Result<bool> {
        let inserted = sqlx::query(
            r#"
            INSERT INTO bills (id, name, bill_number, year, house,
                               kenya_law_url, kenya_law_work, kenya_law_date,
                               name_source, updated_at)
            VALUES (uuid_generate_v4(), $1, $2, $3, $4, $5, $6, $7, 'kenya-law', now())
            ON CONFLICT (name) DO NOTHING
            "#,
        )
        .persistent(false)
        .bind(name)
        .bind(bill.bill_number())
        .bind(bill.year)
        .bind(bill.house.to_string())
        .bind(&bill.url)
        .bind(&bill.work)
        .bind(bill.date)
        .execute(&self.pool)
        .await?;
        Ok(inserted.rows_affected() == 1)
    }

    /// Every sitting of a parliament, as the Parliament PDF matcher sees it.
    /// The session comes from the latest source snapshot when it has one,
    /// since the stored column keeps whatever the first ingest recorded.
    pub async fn held_sittings(&self, parliament: &str) -> Result<Vec<HeldSitting>> {
        let rows: Vec<HeldSittingRow> = sqlx::query_as(
            r#"
            SELECT id, house, date,
                   COALESCE(NULLIF(raw_json->>'session_type', ''), session_type),
                   pdf_url, youtube_url, raw_json->>'start_time', raw_json->>'date'
            FROM sittings
            WHERE parliament = $1
            ORDER BY date, id
            "#,
        )
        .persistent(false)
        .bind(parliament)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(
                |(id, house, date, session_type, pdf_url, youtube_url, start, recorded)| {
                    let house = match house.as_str() {
                        "National Assembly" => House::NationalAssembly,
                        "Senate" => House::Senate,
                        "Joint Sitting" => House::Joint,
                        _ => return None,
                    };
                    Some(HeldSitting {
                        id,
                        house,
                        date,
                        session_type: known_session(session_type.as_deref()),
                        pdf_url,
                        youtube_url,
                        start_time: start
                            .and_then(|t| NaiveTime::parse_from_str(&t, "%H:%M:%S").ok()),
                        recorded_date: recorded.and_then(|d| d.parse().ok()),
                    })
                },
            )
            .collect())
    }

    /// Give a sitting the video Parliament's listing links, if it has none.
    /// Returns whether it was set.
    pub async fn set_sitting_youtube_url(
        &self,
        sitting_id: Uuid,
        youtube_url: &str,
    ) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE sittings SET youtube_url = $2 WHERE id = $1 AND youtube_url IS NULL",
        )
        .persistent(false)
        .bind(sitting_id)
        .bind(youtube_url)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// The sittings each Parliament PDF already attached to, by external key.
    pub async fn parliament_pdf_sittings(&self) -> Result<HashMap<String, Uuid>> {
        let rows: Vec<(String, Uuid)> = sqlx::query_as(
            r#"
            SELECT ss.external_key, ss.sitting_id
            FROM sitting_sources ss
            JOIN data_sources ds ON ds.id = ss.data_source_id
            WHERE ds.source_key = $1 AND ss.external_key IS NOT NULL
            "#,
        )
        .persistent(false)
        .bind(PARLIAMENT_SOURCE_KEY)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    /// Record a Parliament PDF as a source of `sitting_id`. A PDF already
    /// recorded keeps the sitting it has; only its metadata and last-seen
    /// time change. Returns the sitting the PDF is attached to.
    pub async fn attach_parliament_pdf(
        &self,
        sitting_id: Uuid,
        pdf_url: &str,
        metadata: &serde_json::Value,
    ) -> Result<Uuid> {
        let identity = SittingSourceIdentity::parliament_pdf(pdf_url);
        let (attached,): (Uuid,) = sqlx::query_as(
            r#"
            INSERT INTO sitting_sources
                (sitting_id, data_source_id, external_key, source_url, normalized_url, raw_metadata)
            SELECT $1, id, $2, $3, $4, $5
            FROM data_sources
            WHERE source_key = $6
            ON CONFLICT (data_source_id, external_key) WHERE external_key IS NOT NULL
            DO UPDATE SET
                source_url   = EXCLUDED.source_url,
                raw_metadata = EXCLUDED.raw_metadata,
                last_seen_at = now()
            RETURNING sitting_id
            "#,
        )
        .persistent(false)
        .bind(sitting_id)
        .bind(identity.external_key.as_deref())
        .bind(&identity.source_url)
        .bind(&identity.normalized_url)
        .bind(metadata)
        .bind(PARLIAMENT_SOURCE_KEY)
        .fetch_one(&self.pool)
        .await?;
        Ok(attached)
    }

    async fn upsert_sitting_in_tx(
        tx: &mut Transaction<'_, Postgres>,
        sitting: &HansardSitting,
        parliament: &str,
    ) -> Result<Uuid> {
        let raw_json = serde_json::to_value(sitting)?;
        let house = sitting.house.to_string();
        let source = sitting.source.to_string();
        let identity = SittingSourceIdentity::from_sitting(sitting);

        let (data_source_id,): (Uuid,) =
            sqlx::query_as("SELECT id FROM data_sources WHERE source_key = $1 FOR UPDATE")
                .persistent(false)
                .bind(&identity.source_key)
                .fetch_one(&mut **tx)
                .await?;

        let mut resolved: Option<(Uuid, Uuid)> = None;
        if let Some(external_key) = identity.external_key.as_deref() {
            resolved = sqlx::query_as(
                "SELECT sitting_id, id FROM sitting_sources WHERE data_source_id = $1 AND external_key = $2",
            )
            .persistent(false)
            .bind(data_source_id)
            .bind(external_key)
            .fetch_optional(&mut **tx)
            .await?;
        }
        if resolved.is_none() {
            resolved = sqlx::query_as(
                "SELECT sitting_id, id FROM sitting_sources WHERE data_source_id = $1 AND normalized_url = $2",
            )
            .persistent(false)
            .bind(data_source_id)
            .bind(&identity.normalized_url)
            .fetch_optional(&mut **tx)
            .await?;
        }

        // A joint sitting of both Houses is one sitting, whichever House's
        // listing or which source it arrives from: a new source of it
        // attaches to the joint sitting already held for that day.
        let held_joint: Option<Uuid> = if resolved.is_none() && sitting.house == House::Joint {
            sqlx::query_scalar(
                "SELECT id FROM sittings WHERE house = $1 AND date = $2 ORDER BY id LIMIT 1",
            )
            .persistent(false)
            .bind(&house)
            .bind(sitting.date)
            .fetch_optional(&mut **tx)
            .await?
        } else {
            None
        };

        let existing = resolved
            .map(|(sitting_id, source_id)| (sitting_id, Some(source_id)))
            .or(held_joint.map(|sitting_id| (sitting_id, None)));
        let (sitting_id, sitting_source_id) = if let Some((sitting_id, source_id)) = existing {
            sqlx::query(UPDATE_SITTING_SQL)
                .persistent(false)
                .bind(sitting.summary.as_deref())
                .bind(sitting.sentiment.as_deref())
                .bind(sitting.pdf_url.as_deref())
                .bind(&raw_json)
                .bind(parliament)
                .bind(sitting_id)
                .bind(&source)
                .bind(&house)
                .execute(&mut **tx)
                .await?;
            (sitting_id, source_id)
        } else {
            let (sitting_id,): (Uuid,) = sqlx::query_as(INSERT_SITTING_SQL)
                .persistent(false)
                .bind(&identity.source_url)
                .bind(&house)
                .bind(sitting.date)
                .bind(&sitting.session_type)
                .bind(&source)
                .bind(sitting.summary.as_deref())
                .bind(sitting.sentiment.as_deref())
                .bind(sitting.pdf_url.as_deref())
                .bind(&raw_json)
                .bind(parliament)
                .fetch_one(&mut **tx)
                .await?;
            (sitting_id, None)
        };

        if let Some(source_id) = sitting_source_id {
            sqlx::query(
                r#"
                UPDATE sitting_sources SET
                    source_url = $1, normalized_url = $2,
                    external_key = COALESCE($3, external_key), last_seen_at = now()
                WHERE id = $4
                "#,
            )
            .persistent(false)
            .bind(&identity.source_url)
            .bind(&identity.normalized_url)
            .bind(identity.external_key.as_deref())
            .bind(source_id)
            .execute(&mut **tx)
            .await?;
        } else {
            sqlx::query(
                r#"
                INSERT INTO sitting_sources
                    (sitting_id, data_source_id, external_key, source_url, normalized_url)
                VALUES ($1, $2, $3, $4, $5)
                "#,
            )
            .persistent(false)
            .bind(sitting_id)
            .bind(data_source_id)
            .bind(identity.external_key.as_deref())
            .bind(&identity.source_url)
            .bind(&identity.normalized_url)
            .execute(&mut **tx)
            .await?;
        }

        Ok(sitting_id)
    }

    async fn link_sitting_speakers_in_tx(
        tx: &mut Transaction<'_, Postgres>,
        sitting_id: Uuid,
        source: msingi::DataSource,
    ) -> Result<u64> {
        let speakers: Vec<(Uuid, String, Option<String>)> = sqlx::query_as(
            r#"
            SELECT DISTINCT sp.id, sp.name, sp.url
            FROM speakers sp
            JOIN sitting_speakers ss ON ss.speaker_id = sp.id
            WHERE ss.sitting_id = $1 AND ss.active AND sp.member_id IS NULL
            "#,
        )
        .persistent(false)
        .bind(sitting_id)
        .fetch_all(&mut **tx)
        .await?;

        let mut linked = 0;
        for (speaker_id, name, url) in speakers {
            let mut member_id = None;
            if let Some(url) = &url {
                let identity = MemberSourceIdentity::from_observation(source, url);
                let (data_source_id,): (Uuid,) =
                    sqlx::query_as("SELECT id FROM data_sources WHERE source_key = $1")
                        .persistent(false)
                        .bind(&identity.source_key)
                        .fetch_one(&mut **tx)
                        .await?;
                // Mzalendo has linked speakers to the wrong profile, so a
                // profile whose seat and name both disagree with the printed
                // name is not trusted.
                let candidates: Vec<(Uuid,)> = sqlx::query_as(
                    r#"
                    SELECT DISTINCT member_id
                    FROM member_sources
                    WHERE data_source_id = $1
                      AND (($2::TEXT IS NOT NULL AND external_key = $2)
                           OR normalized_url = $3)
                      AND NOT speaker_link_rejected($4, true, member_id)
                    LIMIT 2
                    "#,
                )
                .persistent(false)
                .bind(data_source_id)
                .bind(identity.external_key.as_deref())
                .bind(&identity.normalized_url)
                .bind(&name)
                .fetch_all(&mut **tx)
                .await?;
                if let [(candidate,)] = candidates.as_slice() {
                    member_id = Some(*candidate);
                }
            }
            // Speakers without a profile link are matched by name. A speaker
            // whose profile link found no member or was rejected is only
            // matched on a near-exact name, unless their name states a seat
            // for the match to check.
            let min_score = match &url {
                None => Some(NAME_MATCH_MIN_SCORE),
                Some(_) if member_id.is_some() => None,
                Some(_) => Some(
                    if sqlx::query_scalar::<_, bool>("SELECT speaker_seat($1) IS NOT NULL")
                        .persistent(false)
                        .bind(&name)
                        .fetch_one(&mut **tx)
                        .await?
                    {
                        NAME_MATCH_MIN_SCORE
                    } else {
                        UNSEATED_LINK_NAME_MATCH_MIN_SCORE
                    },
                ),
            };
            if let Some(min_score) = min_score.filter(|_| member_id.is_none() && name.len() > 5) {
                let candidates: Vec<(Uuid, f64)> = sqlx::query_as(
                    r#"
                    SELECT m.id, speaker_name_score($1, m.name) AS score
                    FROM members m
                    JOIN sittings s ON s.id = $2
                                   AND s.house = m.house
                                   AND s.parliament = m.parliament
                    WHERE speaker_name_score($1, m.name) >= $3
                      AND NOT speaker_link_rejected($1, false, m.id)
                    ORDER BY score DESC
                    LIMIT 2
                    "#,
                )
                .persistent(false)
                .bind(&name)
                .bind(sitting_id)
                .bind(min_score)
                .fetch_all(&mut **tx)
                .await?;
                member_id = match candidates.as_slice() {
                    [(member_id, _)] => Some(*member_id),
                    [(member_id, best), (_, second)] if best > second => Some(*member_id),
                    _ => None,
                };
            }

            if let Some(member_id) = member_id {
                linked += sqlx::query(
                    "UPDATE speakers SET member_id = $1 WHERE id = $2 AND member_id IS NULL",
                )
                .persistent(false)
                .bind(member_id)
                .bind(speaker_id)
                .execute(&mut **tx)
                .await?
                .rows_affected();
            }
        }

        Ok(linked)
    }

    /// Clear speaker links that [`speaker_link_rejected`] now refuses: the
    /// printed seat disagrees with the member's and the name does not vouch
    /// for the link. Their speaker summaries name the wrong member, so they
    /// are marked stale for the enricher to rewrite. Returns how many
    /// speakers lost their link; the linking passes then relink them.
    async fn unlink_rejected_speakers_in_tx(tx: &mut Transaction<'_, Postgres>) -> Result<u64> {
        let unlinked: Vec<Uuid> = sqlx::query_scalar(
            r#"
            UPDATE speakers
            SET member_id = NULL
            WHERE member_id IS NOT NULL
              AND speaker_link_rejected(name, url IS NOT NULL, member_id)
            RETURNING id
            "#,
        )
        .persistent(false)
        .fetch_all(&mut **tx)
        .await?;
        if unlinked.is_empty() {
            return Ok(0);
        }
        for table in ["topic_speakers", "bill_mention_speakers"] {
            sqlx::query(&format!(
                "UPDATE {table} SET summary_stale_at = COALESCE(summary_stale_at, now()) \
                 WHERE speaker_id = ANY($1) AND summary IS NOT NULL"
            ))
            .persistent(false)
            .bind(&unlinked)
            .execute(&mut **tx)
            .await?;
        }
        Ok(unlinked.len() as u64)
    }

    async fn link_url_speakers_in_tx(tx: &mut Transaction<'_, Postgres>) -> Result<u64> {
        let observations: Vec<(Uuid, String, String, String)> = sqlx::query_as(
            r#"
            SELECT DISTINCT sp.id, sp.name, ds.source_key, sp.url
            FROM speakers sp
            JOIN sitting_speakers ss ON ss.speaker_id = sp.id AND ss.active
            JOIN sitting_sources sis ON sis.sitting_id = ss.sitting_id
            JOIN data_sources ds ON ds.id = sis.data_source_id
            WHERE sp.member_id IS NULL AND sp.url IS NOT NULL
            "#,
        )
        .persistent(false)
        .fetch_all(&mut **tx)
        .await?;

        let mut candidates: HashMap<Uuid, HashSet<Uuid>> = HashMap::new();
        for (speaker_id, name, source_key, url) in observations {
            let source = match source_key.as_str() {
                "mzalendo-current" => msingi::DataSource::MzalendoCurrent,
                "mzalendo-archive" => msingi::DataSource::MzalendoArchive,
                _ => continue,
            };
            let identity = MemberSourceIdentity::from_observation(source, &url);
            let member_ids: Vec<(Uuid,)> = sqlx::query_as(
                r#"
                SELECT DISTINCT ms.member_id
                FROM member_sources ms
                JOIN data_sources ds ON ds.id = ms.data_source_id
                WHERE ds.source_key = $1
                  AND (($2::TEXT IS NOT NULL AND ms.external_key = $2)
                       OR ms.normalized_url = $3)
                  AND NOT speaker_link_rejected($4, true, ms.member_id)
                "#,
            )
            .persistent(false)
            .bind(&identity.source_key)
            .bind(identity.external_key.as_deref())
            .bind(&identity.normalized_url)
            .bind(&name)
            .fetch_all(&mut **tx)
            .await?;
            candidates
                .entry(speaker_id)
                .or_default()
                .extend(member_ids.into_iter().map(|(member_id,)| member_id));
        }

        let mut linked = 0;
        for (speaker_id, member_ids) in candidates {
            if let Some(member_id) = member_ids.iter().copied().next()
                && member_ids.len() == 1
            {
                linked += sqlx::query(
                    "UPDATE speakers SET member_id = $1 WHERE id = $2 AND member_id IS NULL",
                )
                .persistent(false)
                .bind(member_id)
                .bind(speaker_id)
                .execute(&mut **tx)
                .await?
                .rows_affected();
            }
        }
        Ok(linked)
    }
}

#[async_trait]
impl DataStore for PostgresStore {
    /// Bring the schema up to date, once per change to the migrations.
    ///
    /// Every pipeline command calls this on startup, and several jobs share
    /// the database. Running the script each time took heavy table locks
    /// (`ADD COLUMN IF NOT EXISTS` takes one even when the column exists),
    /// so two starts, or a start and a long job, could deadlock (#171).
    /// Now a start whose migrations already ran only reads one row. When the
    /// script did change, it runs in one transaction under an advisory lock,
    /// so only one job ever migrates at a time, and records its hash.
    async fn migrate(&self) -> Result<()> {
        // Unlocked fast path: read only. Creating the record table here
        // would race with another start doing the same.
        let recorded: bool =
            sqlx::query_scalar("SELECT to_regclass('public.msingi_migrations') IS NOT NULL")
                .persistent(false)
                .fetch_one(&self.pool)
                .await?;
        if recorded {
            let applied: bool = sqlx::query_scalar(MIGRATIONS_APPLIED_SQL)
                .persistent(false)
                .bind(MIGRATIONS)
                .fetch_one(&self.pool)
                .await?;
            if applied {
                return Ok(());
            }
        }

        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .persistent(false)
            .bind(MIGRATION_LOCK_KEY)
            .execute(&mut *tx)
            .await?;
        sqlx::Executor::execute(&mut *tx, MIGRATION_RECORD_SQL).await?;
        // Another job may have migrated while this one waited for the lock.
        let applied: bool = sqlx::query_scalar(MIGRATIONS_APPLIED_SQL)
            .persistent(false)
            .bind(MIGRATIONS)
            .fetch_one(&mut *tx)
            .await?;
        if !applied {
            // A plain multi-statement string runs as a simple query, like
            // `raw_sql`, but through the transaction.
            sqlx::Executor::execute(&mut *tx, MIGRATIONS).await?;
            sqlx::query(
                r#"
                INSERT INTO msingi_migrations (id, script_hash, applied_at)
                VALUES (1, md5($1), now())
                ON CONFLICT (id) DO UPDATE
                    SET script_hash = EXCLUDED.script_hash, applied_at = now()
                "#,
            )
            .persistent(false)
            .bind(MIGRATIONS)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn start_ingestion_run(
        &self,
        source_key: &str,
        metadata: serde_json::Value,
    ) -> Result<Uuid> {
        let run_id = sqlx::query_scalar(
            r#"
            INSERT INTO ingestion_runs (data_source_id, status, started_at, error_metadata)
            SELECT id, 'running', now(), $2
            FROM data_sources
            WHERE source_key = $1
            RETURNING id
            "#,
        )
        .persistent(false)
        .bind(source_key)
        .bind(metadata)
        .fetch_one(&self.pool)
        .await?;
        Ok(run_id)
    }

    async fn finish_ingestion_run(
        &self,
        run_id: Uuid,
        completion: &IngestionRunCompletion,
    ) -> Result<()> {
        completion.validate()?;
        let result = sqlx::query(
            r#"
            UPDATE ingestion_runs SET
                status = $1,
                discovered_count = $2,
                processed_count = $3,
                succeeded_count = $4,
                skipped_count = $5,
                failed_count = $6,
                error_message = $7,
                error_metadata = COALESCE(error_metadata, '{}'::jsonb) || $8,
                finished_at = now(),
                updated_at = now()
            WHERE id = $9 AND status = 'running' AND finished_at IS NULL
            "#,
        )
        .persistent(false)
        .bind(completion.status.as_str())
        .bind(completion.discovered as i64)
        .bind(completion.processed as i64)
        .bind(completion.succeeded as i64)
        .bind(completion.skipped as i64)
        .bind(completion.failed as i64)
        .bind(completion.error_message.as_deref())
        .bind(&completion.error_metadata)
        .bind(run_id)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() != 1 {
            return Err(crate::IngestError::Store(format!(
                "ingestion run {run_id} is not running"
            )));
        }
        Ok(())
    }

    async fn reconcile_sitting(
        &self,
        sitting: &HansardSitting,
        parliament: &str,
        speakers: &[(SpeakerRecord, u32)],
        bill_mentions: &[ExtractedBillMention],
        topics: &[ExtractedTopic],
    ) -> Result<SittingReconciliation> {
        let mut tx = self.pool.begin().await?;
        let sitting_id = Self::upsert_sitting_in_tx(&mut tx, sitting, parliament).await?;

        // Inactivation first makes the final active set exactly match this
        // extraction snapshot. It remains invisible until the transaction commits.
        for sql in [
            "UPDATE sitting_speakers SET active = false WHERE sitting_id = $1 AND active",
            "UPDATE bill_mention_speakers bms SET active = false FROM bill_mentions bm WHERE bms.bill_mention_id = bm.id AND bm.sitting_id = $1 AND bms.active",
            "UPDATE bill_mentions SET active = false WHERE sitting_id = $1 AND active",
            "UPDATE topic_speakers ts SET active = false FROM topics t WHERE ts.topic_id = t.id AND t.sitting_id = $1 AND ts.active",
            "UPDATE topics SET active = false WHERE sitting_id = $1 AND active",
        ] {
            sqlx::query(sql)
                .persistent(false)
                .bind(sitting_id)
                .execute(&mut *tx)
                .await?;
        }

        // One upsert per table rather than per row (#76).
        let rows = sitting_rows::SittingRows::plan(speakers, bill_mentions, topics);
        sitting_rows::write(&mut tx, sitting_id, sitting, parliament, &rows).await?;

        // Parent hashes include the active contributor hashes, so appearance
        // and journey summaries become stale when contribution input changes.
        sqlx::query(
            r#"
            WITH hashes AS (
                SELECT bm.id,
                       md5(bm.bill_id::text || chr(31) || COALESCE(bm.stage, '<NULL>') || chr(31) ||
                           bm.section_title || chr(31) || bm.speech_count::text || chr(31) ||
                           COALESCE(string_agg(bms.speaker_id::text || ':' || bms.input_hash, ','
                                               ORDER BY bms.speaker_id) FILTER (WHERE bms.active), '')) AS input_hash
                FROM bill_mentions bm
                LEFT JOIN bill_mention_speakers bms ON bms.bill_mention_id = bm.id
                WHERE bm.sitting_id = $1 AND bm.active
                GROUP BY bm.id
            )
            UPDATE bill_mentions bm SET
                summary_stale_at = CASE
                    WHEN bm.summary IS NOT NULL AND bm.input_hash IS DISTINCT FROM hashes.input_hash
                    THEN COALESCE(bm.summary_stale_at, now()) ELSE bm.summary_stale_at END,
                input_hash = hashes.input_hash
            FROM hashes WHERE bm.id = hashes.id
            "#,
        )
        .persistent(false)
        .bind(sitting_id)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            r#"
            WITH hashes AS (
                SELECT t.id,
                       md5(t.section_type || chr(31) || t.title || chr(31) || t.speech_count::text || chr(31) ||
                           COALESCE(string_agg(ts.speaker_id::text || ':' || ts.input_hash, ','
                                               ORDER BY ts.speaker_id) FILTER (WHERE ts.active), '')) AS input_hash
                FROM topics t
                LEFT JOIN topic_speakers ts ON ts.topic_id = t.id
                WHERE t.sitting_id = $1 AND t.active
                GROUP BY t.id
            )
            UPDATE topics t SET
                summary_stale_at = CASE
                    WHEN t.summary IS NOT NULL AND t.input_hash IS DISTINCT FROM hashes.input_hash
                    THEN COALESCE(t.summary_stale_at, now()) ELSE t.summary_stale_at END,
                input_hash = hashes.input_hash
            FROM hashes WHERE t.id = hashes.id
            "#,
        )
        .persistent(false)
        .bind(sitting_id)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            r#"
            WITH touched_bills AS (
                SELECT DISTINCT bill_id FROM bill_mentions WHERE sitting_id = $1
            ), hashes AS (
                SELECT b.id,
                       md5(COALESCE(string_agg(bm.id::text || ':' || bm.input_hash, ','
                                               ORDER BY bm.date, bm.id) FILTER (WHERE bm.active), '')) AS input_hash
                FROM bills b
                JOIN touched_bills tb ON tb.bill_id = b.id
                LEFT JOIN bill_mentions bm ON bm.bill_id = b.id
                GROUP BY b.id
            )
            UPDATE bills b SET
                summary_stale_at = CASE
                    WHEN b.summary IS NOT NULL AND b.summary_input_hash IS DISTINCT FROM hashes.input_hash
                    THEN COALESCE(b.summary_stale_at, now()) ELSE b.summary_stale_at END,
                summary_input_hash = CASE WHEN b.summary IS NULL THEN hashes.input_hash ELSE b.summary_input_hash END
            FROM hashes WHERE b.id = hashes.id
            "#,
        )
        .persistent(false)
        .bind(sitting_id)
        .execute(&mut *tx)
        .await?;

        let speakers_linked =
            Self::link_sitting_speakers_in_tx(&mut tx, sitting_id, sitting.source).await?;
        tx.commit().await?;
        Ok(SittingReconciliation {
            sitting_id,
            speakers_linked,
        })
    }

    async fn list_parliament_transcript_sources(&self) -> Result<Vec<SittingSourceIdentity>> {
        let rows: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
            r#"
            SELECT ds.source_key, ss.source_url,
                   COALESCE(ss.normalized_url, regexp_replace(ss.source_url, '/+$', '')),
                   ss.external_key
            FROM sitting_sources ss
            JOIN data_sources ds ON ds.id = ss.data_source_id
            JOIN sittings s ON s.id = ss.sitting_id
            WHERE ds.source_key <> $1
              AND s.raw_json->>'source' = $2
            "#,
        )
        .persistent(false)
        .bind(PARLIAMENT_SOURCE_KEY)
        .bind(msingi::DataSource::Parliament.to_string())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(source_key, source_url, normalized_url, external_key)| SittingSourceIdentity {
                    source_key,
                    source_url,
                    normalized_url,
                    external_key,
                },
            )
            .collect())
    }

    async fn held_sitting_sessions(&self) -> Result<Vec<(String, NaiveDate, String)>> {
        Ok(
            sqlx::query_as("SELECT DISTINCT house, date, session_type FROM sittings")
                .persistent(false)
                .fetch_all(&self.pool)
                .await?,
        )
    }

    async fn attached_parliament_pdf_keys(&self) -> Result<Vec<String>> {
        Ok(self.parliament_pdf_sittings().await?.into_keys().collect())
    }

    async fn parliament_transcript_targets(
        &self,
        parliament: &str,
    ) -> Result<Vec<ParliamentTranscriptTarget>> {
        let parliament_source = serde_json::to_value(msingi::DataSource::Parliament)?
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let rows: Vec<(Uuid, String, bool)> = sqlx::query_as(
            r#"
            SELECT DISTINCT ON (s.id) s.id, ss.source_url,
                   coalesce(s.raw_json->>'source' = $3, false)
            FROM sitting_sources ss
            JOIN data_sources ds ON ds.id = ss.data_source_id
            JOIN sittings s ON s.id = ss.sitting_id
            WHERE ds.source_key = $1 AND s.parliament = $2 AND s.raw_json ? 'sections'
            ORDER BY s.id, ss.last_seen_at DESC
            "#,
        )
        .persistent(false)
        .bind(PARLIAMENT_SOURCE_KEY)
        .bind(parliament)
        .bind(&parliament_source)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(sitting_id, pdf_url, from_parliament)| ParliamentTranscriptTarget {
                    sitting_id,
                    pdf_url,
                    from_parliament,
                },
            )
            .collect())
    }

    async fn record_parliament_transcript(
        &self,
        sitting_id: Uuid,
        sitting: &HansardSitting,
    ) -> Result<()> {
        let raw_json = serde_json::to_value(sitting)?;
        sqlx::query(
            r#"
            UPDATE sittings SET
                source = $2,
                pdf_url = $3,
                raw_json = $4,
                house = $5,
                -- The words did not change, so a summary that matched the
                -- old transcript matches this one.
                generated_summary_input_hash = CASE
                    WHEN generated_summary_input_hash = md5(raw_json::text)
                    THEN md5($4::jsonb::text)
                    ELSE generated_summary_input_hash
                END
            WHERE id = $1
            "#,
        )
        .persistent(false)
        .bind(sitting_id)
        .bind(sitting.source.to_string())
        .bind(sitting.pdf_url.as_deref())
        .bind(&raw_json)
        .bind(sitting.house.to_string())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn list_ingested_sitting_sources(&self) -> Result<Vec<SittingSourceIdentity>> {
        let rows: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
            r#"
            SELECT ds.source_key, ss.source_url,
                   COALESCE(ss.normalized_url, regexp_replace(ss.source_url, '/+$', '')),
                   ss.external_key
            FROM sitting_sources ss
            JOIN data_sources ds ON ds.id = ss.data_source_id
            "#,
        )
        .persistent(false)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(source_key, source_url, normalized_url, external_key)| SittingSourceIdentity {
                    source_key,
                    source_url,
                    normalized_url,
                    external_key,
                },
            )
            .collect())
    }

    async fn store_sitting_embedding(&self, sitting_id: Uuid, embedding: Vec<f32>) -> Result<()> {
        // Store as JSON array; swap to pgvector REAL[] once the extension is added.
        let json = serde_json::to_value(&embedding)?;
        sqlx::query("UPDATE sittings SET embedding = $1::jsonb WHERE id = $2")
            .persistent(false)
            .bind(&json)
            .bind(sitting_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn pending_bill_summaries(&self, limit: u32) -> Result<Vec<PendingBillSummary>> {
        let rows = sqlx::query_as::<
            _,
            (
                Uuid,
                Uuid,
                Option<String>,
                String,
                NaiveDate,
                String,
                Option<String>,
                String,
            ),
        >(
            r#"
            SELECT bms.bill_mention_id, bms.speaker_id,
                   m.name, b.name, bm.date, bm.house, bm.stage,
                   bms.contributions_text
            FROM bill_mention_speakers bms
            JOIN bill_mentions bm ON bm.id = bms.bill_mention_id
            JOIN bills b          ON b.id  = bm.bill_id
            JOIN speakers sp      ON sp.id = bms.speaker_id
            LEFT JOIN members m   ON m.id  = sp.member_id
            WHERE bms.contributions_text IS NOT NULL
              AND bms.active AND bm.active
              AND (bms.summary IS NULL OR bms.summary_stale_at IS NOT NULL)
            LIMIT $1
            "#,
        )
        .persistent(false)
        .bind(limit as i32)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(
                |(
                    bill_mention_id,
                    speaker_id,
                    member_name,
                    bill_name,
                    date,
                    house,
                    stage,
                    contributions_text,
                )| {
                    PendingBillSummary {
                        bill_mention_id,
                        speaker_id,
                        member_name,
                        bill_name,
                        date,
                        house,
                        stage,
                        contributions_text,
                    }
                },
            )
            .collect())
    }

    async fn store_bill_mention_summary(
        &self,
        bill_mention_id: Uuid,
        speaker_id: Uuid,
        summary: &str,
        model: &str,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE bill_mention_speakers SET
                summary = $1, summary_model = $2,
                summary_input_hash = input_hash,
                summary_generated_at = now(),
                summary_stale_at = NULL
            WHERE bill_mention_id = $3 AND speaker_id = $4
            "#,
        )
        .persistent(false)
        .bind(summary)
        .bind(model)
        .bind(bill_mention_id)
        .bind(speaker_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn pending_topic_summaries(&self, limit: u32) -> Result<Vec<PendingTopicSummary>> {
        let rows = sqlx::query_as::<
            _,
            (
                Uuid,
                Uuid,
                Option<String>,
                String,
                String,
                NaiveDate,
                String,
                String,
            ),
        >(
            r#"
            SELECT ts.topic_id, ts.speaker_id,
                   m.name, t.title, t.section_type, s.date, s.house,
                   ts.contributions_text
            FROM topic_speakers ts
            JOIN topics t         ON t.id  = ts.topic_id
            JOIN sittings s       ON s.id  = t.sitting_id
            JOIN speakers sp      ON sp.id = ts.speaker_id
            LEFT JOIN members m   ON m.id  = sp.member_id
            WHERE ts.contributions_text IS NOT NULL
              AND ts.active AND t.active
              AND (ts.summary IS NULL OR ts.summary_stale_at IS NOT NULL)
            LIMIT $1
            "#,
        )
        .persistent(false)
        .bind(limit as i32)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(
                |(
                    topic_id,
                    speaker_id,
                    member_name,
                    topic_title,
                    section_type,
                    date,
                    house,
                    contributions_text,
                )| {
                    PendingTopicSummary {
                        topic_id,
                        speaker_id,
                        member_name,
                        topic_title,
                        section_type,
                        date,
                        house,
                        contributions_text,
                    }
                },
            )
            .collect())
    }

    async fn store_topic_summary(
        &self,
        topic_id: Uuid,
        speaker_id: Uuid,
        summary: &str,
        model: &str,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE topic_speakers SET
                summary = $1, summary_model = $2,
                summary_input_hash = input_hash,
                summary_generated_at = now(),
                summary_stale_at = NULL
            WHERE topic_id = $3 AND speaker_id = $4
            "#,
        )
        .persistent(false)
        .bind(summary)
        .bind(model)
        .bind(topic_id)
        .bind(speaker_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn pending_topic_appearance_summaries(
        &self,
        limit: u32,
    ) -> Result<Vec<PendingTopicAppearanceSummary>> {
        let rows = sqlx::query_as::<
            _,
            (
                Uuid,
                String,
                String,
                NaiveDate,
                String,
                String,
                serde_json::Value,
            ),
        >(
            r#"
            SELECT t.id, t.title, t.section_type, s.date, s.house, s.session_type, s.raw_json
            FROM topics t
            JOIN sittings s ON s.id = t.sitting_id
            WHERE t.active AND t.speech_count > 0
              AND (t.summary IS NULL OR t.summary_stale_at IS NOT NULL)
            ORDER BY s.date DESC
            LIMIT $1
            "#,
        )
        .persistent(false)
        .bind(limit as i32)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(
                |(id, title, section_type, date, house, session_type, raw_json)| {
                    PendingTopicAppearanceSummary {
                        topic_id: id,
                        title,
                        section_type,
                        date,
                        house,
                        session_type,
                        sitting_raw_json: raw_json,
                    }
                },
            )
            .collect())
    }

    async fn store_topic_appearance_summary(
        &self,
        topic_id: Uuid,
        summary: &str,
        model: &str,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE topics SET
                summary = $1, summary_model = $2,
                summary_input_hash = input_hash,
                summary_generated_at = now(),
                summary_stale_at = NULL
            WHERE id = $3
            "#,
        )
        .persistent(false)
        .bind(summary)
        .bind(model)
        .bind(topic_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn upsert_member(&self, member: &MemberRecord) -> Result<Uuid> {
        let identity = MemberSourceIdentity::from_member(member);
        let mut tx = self.pool.begin().await?;
        let (data_source_id,): (Uuid,) =
            sqlx::query_as("SELECT id FROM data_sources WHERE source_key = $1 FOR UPDATE")
                .persistent(false)
                .bind(&identity.source_key)
                .fetch_one(&mut *tx)
                .await?;

        let mut resolved: Option<(Uuid, Uuid)> = None;
        if let Some(external_key) = identity.external_key.as_deref() {
            resolved = sqlx::query_as(FIND_MEMBER_SOURCE_BY_EXTERNAL_KEY_SQL)
                .persistent(false)
                .bind(data_source_id)
                .bind(external_key)
                .fetch_optional(&mut *tx)
                .await?;
        }
        if resolved.is_none() {
            resolved = sqlx::query_as(FIND_MEMBER_SOURCE_BY_URL_SQL)
                .persistent(false)
                .bind(data_source_id)
                .bind(&identity.normalized_url)
                .fetch_optional(&mut *tx)
                .await?;
        }

        let (member_id, member_source_id) = if let Some((member_id, source_id)) = resolved {
            (member_id, Some(source_id))
        } else {
            let candidates: Vec<(Uuid,)> = sqlx::query_as(FIND_CANONICAL_MEMBER_SQL)
                .persistent(false)
                .bind(normalize_member_name(&member.name))
                .bind(&member.house)
                .bind(&member.parliament)
                .bind(member.constituency.as_deref())
                .fetch_all(&mut *tx)
                .await?;

            if let [(member_id,)] = candidates.as_slice() {
                (*member_id, None)
            } else {
                let (member_id,): (Uuid,) = sqlx::query_as(
                    r#"
                    INSERT INTO members (id, name, url, house, parliament, role, constituency)
                    VALUES (uuid_generate_v4(), $1, $2, $3, $4, $5, $6)
                    RETURNING id
                    "#,
                )
                .persistent(false)
                .bind(&member.name)
                .bind(&member.url)
                .bind(&member.house)
                .bind(&member.parliament)
                .bind(member.role.as_deref())
                .bind(member.constituency.as_deref())
                .fetch_one(&mut *tx)
                .await?;
                (member_id, None)
            }
        };

        sqlx::query(UPDATE_CANONICAL_MEMBER_SQL)
            .persistent(false)
            .bind(&member.name)
            .bind(member.role.as_deref())
            .bind(member.constituency.as_deref())
            .bind(member.county.as_deref())
            .bind(member_id)
            .execute(&mut *tx)
            .await?;

        let raw_metadata = serde_json::json!({
            "house": member.house,
            "parliament": member.parliament,
            "role": member.role,
            "constituency": member.constituency,
            "county": member.county,
        });
        if let Some(source_id) = member_source_id {
            sqlx::query(
                r#"
                UPDATE member_sources SET
                    source_url = $1,
                    normalized_url = $2,
                    external_key = COALESCE($3, external_key),
                    raw_metadata = $4,
                    last_seen_at = now()
                WHERE id = $5
                "#,
            )
            .persistent(false)
            .bind(&identity.source_url)
            .bind(&identity.normalized_url)
            .bind(identity.external_key.as_deref())
            .bind(&raw_metadata)
            .bind(source_id)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(INSERT_MEMBER_SOURCE_SQL)
                .persistent(false)
                .bind(member_id)
                .bind(data_source_id)
                .bind(identity.external_key.as_deref())
                .bind(&identity.source_url)
                .bind(&identity.normalized_url)
                .bind(&raw_metadata)
                .execute(&mut *tx)
                .await?;
        }

        tx.commit().await?;
        Ok(member_id)
    }

    async fn list_member_urls(&self) -> Result<Vec<(Uuid, String)>> {
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            r#"
            WITH latest_roster AS (
                SELECT ir.started_at
                FROM ingestion_runs ir
                JOIN data_sources ds ON ds.id = ir.data_source_id
                WHERE ds.source_key = 'mzalendo-current'
                  AND ir.status = 'succeeded'
                  AND ir.error_metadata->>'operation' = 'members'
                ORDER BY ir.finished_at DESC
                LIMIT 1
            )
            SELECT DISTINCT ON (m.id) m.id, ms.source_url
            FROM latest_roster lr
            JOIN member_sources ms ON ms.last_seen_at >= lr.started_at
            JOIN data_sources ds ON ds.id = ms.data_source_id
            JOIN members m ON m.id = ms.member_id
            WHERE ds.source_key = 'mzalendo-current'
            ORDER BY m.id, ms.last_seen_at DESC
            "#,
        )
        .persistent(false)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    async fn list_all_member_urls(&self) -> Result<Vec<(Uuid, String)>> {
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            r#"
            SELECT DISTINCT ON (m.id) m.id, ms.source_url
            FROM members m
            JOIN member_sources ms ON ms.member_id = m.id
            JOIN data_sources ds ON ds.id = ms.data_source_id
            WHERE ds.source_key = 'mzalendo-current'
            ORDER BY m.id, ms.last_seen_at DESC
            "#,
        )
        .persistent(false)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    async fn stored_sitting_ids(
        &self,
        start: Option<NaiveDate>,
        end: Option<NaiveDate>,
    ) -> Result<Vec<Uuid>> {
        Ok(sqlx::query_scalar(
            r#"
            SELECT id
            FROM sittings
            WHERE raw_json ? 'sections' AND parliament IS NOT NULL
              AND ($1::date IS NULL OR date >= $1)
              AND ($2::date IS NULL OR date <= $2)
            ORDER BY date, id
            "#,
        )
        .persistent(false)
        .bind(start)
        .bind(end)
        .fetch_all(&self.pool)
        .await?)
    }

    async fn stored_sitting(
        &self,
        sitting_id: Uuid,
    ) -> Result<Option<(Option<String>, serde_json::Value)>> {
        Ok(sqlx::query_as(
            "SELECT parliament, raw_json FROM sittings WHERE id = $1 AND raw_json ? 'sections'",
        )
        .persistent(false)
        .bind(sitting_id)
        .fetch_optional(&self.pool)
        .await?)
    }

    async fn list_bill_identities(&self) -> Result<Vec<BillIdentity>> {
        let rows: Vec<(Uuid, String, Option<String>, Option<i32>)> = sqlx::query_as(
            r#"
            SELECT id, name, bill_number, year
            FROM bills
            ORDER BY year DESC NULLS LAST
            "#,
        )
        .persistent(false)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, name, bill_number, year)| BillIdentity {
                id,
                name,
                bill_number,
                year,
            })
            .collect())
    }

    async fn store_bill_tracker(
        &self,
        bill_id: Uuid,
        entry: &msingi::BillTrackerEntry,
    ) -> Result<()> {
        let history = serde_json::to_value(&entry.history)?;
        // Stage is replaced outright, not merged: a stale date attached to a
        // stage the bill has moved past would be worse than no date.
        sqlx::query(
            r#"
            UPDATE bills SET
                tracker_url      = $1,
                stage            = $2,
                stage_kind       = $3,
                stage_date       = $4,
                stage_history    = $5,
                stage_checked_at = now()
            WHERE id = $6
            "#,
        )
        .persistent(false)
        .bind(&entry.tracker_url)
        .bind(entry.stage.as_deref())
        .bind(entry.stage_kind.as_str())
        .bind(entry.stage_date)
        .bind(&history)
        .bind(bill_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn clear_stale_bill_stages(&self, keep: &[Uuid]) -> Result<u64> {
        let result = sqlx::query(
            r#"
            UPDATE bills SET
                tracker_url      = NULL,
                stage            = NULL,
                stage_kind       = NULL,
                stage_date       = NULL,
                stage_history    = NULL,
                stage_checked_at = NULL
            WHERE tracker_url IS NOT NULL
              AND NOT (id = ANY($1))
            "#,
        )
        .persistent(false)
        .bind(keep)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    async fn store_bill_document(
        &self,
        bill_id: Uuid,
        document: Option<&msingi::BillDocument>,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE bills SET
                document_url        = $1,
                document_kind       = $2,
                document_checked_at = now()
            WHERE id = $3
            "#,
        )
        .persistent(false)
        .bind(document.map(|d| d.url.as_str()))
        .bind(document.map(|d| d.kind.as_str()))
        .bind(bill_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn list_bills_needing_documents(&self, max_age_days: i64) -> Result<Vec<(Uuid, String)>> {
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            r#"
            SELECT id, tracker_url
            FROM bills
            WHERE tracker_url IS NOT NULL
              AND (
                    document_checked_at IS NULL
                 OR document_checked_at < now() - make_interval(days => $1::int)
              )
            ORDER BY document_checked_at NULLS FIRST, id
            "#,
        )
        .persistent(false)
        .bind(max_age_days)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    async fn list_bills_for_naming(&self) -> Result<Vec<BillNamingState>> {
        let rows: Vec<(
            Uuid,
            String,
            Option<String>,
            Option<i32>,
            Option<NaiveDate>,
            Option<String>,
            i64,
            Option<chrono::DateTime<chrono::Utc>>,
            Option<String>,
        )> = sqlx::query_as(
            r#"
            SELECT b.id, b.name, b.bill_number, b.year,
                   (SELECT min(bm.date) FROM bill_mentions bm WHERE bm.bill_id = b.id),
                   b.tracker_url,
                   (SELECT count(*) FROM bill_mentions bm WHERE bm.bill_id = b.id),
                   b.name_checked_at,
                   b.kenya_law_work
            FROM bills b
            ORDER BY b.id
            "#,
        )
        .persistent(false)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(
                    id,
                    name,
                    bill_number,
                    year,
                    first_debate,
                    tracker_url,
                    debates,
                    checked,
                    kenya_law_work,
                )| {
                    BillNamingState {
                        id,
                        name,
                        bill_number,
                        year,
                        debated_year: first_debate.map(|date| date.year()),
                        tracker_url,
                        mention_count: debates,
                        name_checked_at: checked,
                        kenya_law_work,
                    }
                },
            )
            .collect())
    }

    async fn apply_bill_names(&self, plan: &BillNamePlan, checked: &[Uuid]) -> Result<(u64, u64)> {
        if plan.renames.is_empty() && plan.merges.is_empty() && checked.is_empty() {
            return Ok((0, 0));
        }
        let mut tx = self.pool.begin().await?;

        if !plan.merges.is_empty() {
            let merges: Vec<(Uuid, Uuid)> = plan
                .merges
                .iter()
                .map(|merge| (merge.duplicate, merge.survivor))
                .collect();
            merge_bills_in(&mut tx, &merges).await?;
        }

        let renamed = plan.renames.len() as u64;
        if !plan.renames.is_empty() {
            let ids: Vec<Uuid> = plan.renames.iter().map(|rename| rename.bill_id).collect();
            let names: Vec<&str> = plan
                .renames
                .iter()
                .map(|rename| rename.name.as_str())
                .collect();
            let sources: Vec<Option<&str>> = plan
                .renames
                .iter()
                .map(|rename| rename.source.as_str())
                .collect();

            sqlx::query(
                r#"
                CREATE TEMP TABLE bill_rename_map (
                    id     UUID PRIMARY KEY,
                    name   TEXT NOT NULL,
                    source TEXT
                ) ON COMMIT DROP
                "#,
            )
            .persistent(false)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                r#"
                INSERT INTO bill_rename_map (id, name, source)
                SELECT * FROM UNNEST($1::uuid[], $2::text[], $3::text[])
                "#,
            )
            .persistent(false)
            .bind(&ids)
            .bind(&names)
            .bind(&sources)
            .execute(&mut *tx)
            .await?;

            // Park every renamed row on a unique placeholder first, so two
            // bills can swap names without tripping the unique constraint.
            sqlx::query(
                r#"
                UPDATE bills SET name = '__tmp__' || id::text
                WHERE id IN (SELECT id FROM bill_rename_map)
                "#,
            )
            .persistent(false)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                r#"
                UPDATE bills b SET
                    name = r.name,
                    name_source = r.source,
                    summary_stale_at = CASE WHEN b.summary IS NOT NULL
                        THEN now() ELSE b.summary_stale_at END,
                    news_checked_at = NULL,
                    updated_at = now()
                FROM bill_rename_map r
                WHERE b.id = r.id
                "#,
            )
            .persistent(false)
            .execute(&mut *tx)
            .await?;
        }

        if !checked.is_empty() {
            sqlx::query(
                r#"
                UPDATE bills SET name_checked_at = now()
                WHERE id = ANY($1::uuid[])
                "#,
            )
            .persistent(false)
            .bind(checked)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok((renamed, plan.merges.len() as u64))
    }

    async fn store_news_articles(&self, articles: &[NewsArticle]) -> Result<u64> {
        if articles.is_empty() {
            return Ok(0);
        }
        let urls: Vec<&str> = articles.iter().map(|a| a.url.as_str()).collect();
        let titles: Vec<&str> = articles.iter().map(|a| a.title.as_str()).collect();
        let outlets: Vec<&str> = articles.iter().map(|a| a.outlet.as_str()).collect();
        let published: Vec<Option<DateTime<Utc>>> =
            articles.iter().map(|a| a.published_at).collect();
        let images: Vec<Option<&str>> = articles.iter().map(|a| a.image_url.as_deref()).collect();
        let snippets: Vec<Option<&str>> = articles.iter().map(|a| a.snippet.as_deref()).collect();
        // In a transaction so the pooler keeps one server connection from
        // parse to execute; outside one, another client's statement can land
        // between them on a transaction-mode pooler.
        let mut tx = self.pool.begin().await?;
        let inserted = sqlx::query(
            r#"
            INSERT INTO news_articles (url, title, outlet, published_at, image_url, snippet)
            SELECT DISTINCT ON (url) * FROM UNNEST(
                $1::text[], $2::text[], $3::text[], $4::timestamptz[], $5::text[], $6::text[]
            ) AS a(url, title, outlet, published_at, image_url, snippet)
            ON CONFLICT (url) DO NOTHING
            "#,
        )
        .persistent(false)
        .bind(&urls)
        .bind(&titles)
        .bind(&outlets)
        .bind(&published)
        .bind(&images)
        .bind(&snippets)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(inserted)
    }

    async fn pending_bill_news(&self, limit: u32) -> Result<Vec<NewsSubject>> {
        let rows = sqlx::query_as::<
            _,
            (
                Uuid,
                String,
                Option<String>,
                String,
                NaiveDate,
                NaiveDate,
                Option<DateTime<Utc>>,
            ),
        >(
            r#"
            SELECT b.id, b.name, b.summary,
                   string_agg(DISTINCT bm.house, ', ' ORDER BY bm.house),
                   min(s.date), max(s.date), b.news_checked_at
            FROM bills b
            JOIN bill_mentions bm ON bm.bill_id = b.id AND bm.active
            JOIN sittings s ON s.id = bm.sitting_id
            GROUP BY b.id
            HAVING max(s.date) >= current_date - 90
               AND (b.news_checked_at IS NULL
                    OR b.news_checked_at < (SELECT max(first_seen_at) FROM news_articles))
            ORDER BY max(s.date) DESC
            LIMIT $1
            "#,
        )
        .persistent(false)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(
                |(id, name, summary, house, first_date, last_date, checked_at)| NewsSubject {
                    kind: NewsSubjectKind::Bill,
                    id,
                    name,
                    house,
                    summary,
                    first_date,
                    last_date,
                    checked_at,
                },
            )
            .collect())
    }

    async fn pending_topic_news(&self, limit: u32) -> Result<Vec<NewsSubject>> {
        let rows = sqlx::query_as::<
            _,
            (
                Uuid,
                String,
                Option<String>,
                String,
                NaiveDate,
                Option<DateTime<Utc>>,
            ),
        >(
            r#"
            SELECT t.id, t.title, t.summary, s.house, s.date, t.news_checked_at
            FROM topics t
            JOIN sittings s ON s.id = t.sitting_id
            WHERE t.active AND t.speech_count > 0
              AND t.summary IS NOT NULL
              AND t.section_type ILIKE '%statement%'
              AND s.date >= current_date - 30
              AND (t.news_checked_at IS NULL
                   OR t.news_checked_at < (SELECT max(first_seen_at) FROM news_articles))
            ORDER BY s.date DESC
            LIMIT $1
            "#,
        )
        .persistent(false)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|(id, name, summary, house, date, checked_at)| NewsSubject {
                kind: NewsSubjectKind::Topic,
                id,
                name,
                house,
                summary,
                first_date: date,
                last_date: date,
                checked_at,
            })
            .collect())
    }

    async fn news_candidates(
        &self,
        subject: &NewsSubject,
        terms: &MatchTerms,
        limit: u32,
    ) -> Result<Vec<NewsArticle>> {
        let (phrase, words): (Option<&str>, Vec<&str>) = match terms {
            MatchTerms::Phrase(phrase) => (Some(phrase.as_str()), Vec::new()),
            MatchTerms::Words(words) => (None, words.iter().map(String::as_str).collect()),
        };
        let (start, end) = crate::news::match_window(subject);
        let linked = match subject.kind {
            NewsSubjectKind::Bill => {
                "SELECT 1 FROM bill_news n WHERE n.bill_id = $6 AND n.article_id = a.id"
            }
            NewsSubjectKind::Topic => {
                "SELECT 1 FROM topic_news n WHERE n.topic_id = $6 AND n.article_id = a.id"
            }
        };
        let sql = format!(
            r#"
            SELECT a.url, a.title, a.outlet, a.published_at, a.image_url, a.snippet
            FROM news_articles a
            WHERE COALESCE(a.published_at, a.first_seen_at) >= $3::date
              AND COALESCE(a.published_at, a.first_seen_at) < $4::date
              AND a.first_seen_at > COALESCE($5, '-infinity'::timestamptz)
              AND CASE WHEN $1::text IS NOT NULL
                    THEN a.search @@ phraseto_tsquery('english', $1)
                    ELSE (SELECT count(*) FROM unnest($2::text[]) w
                          WHERE a.search @@ plainto_tsquery('english', w)) >= 2
                  END
              AND NOT EXISTS ({linked})
            ORDER BY COALESCE(a.published_at, a.first_seen_at) DESC
            LIMIT $7
            "#
        );
        // A transaction pins one pooler connection; see store_news_articles.
        let mut tx = self.pool.begin().await?;
        let rows = sqlx::query_as::<
            _,
            (
                String,
                String,
                String,
                Option<DateTime<Utc>>,
                Option<String>,
                Option<String>,
            ),
        >(&sql)
        .persistent(false)
        .bind(phrase)
        .bind(&words)
        .bind(start)
        .bind(end)
        .bind(subject.checked_at)
        .bind(subject.id)
        .bind(limit as i64)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;

        Ok(rows
            .into_iter()
            .map(
                |(url, title, outlet, published_at, image_url, snippet)| NewsArticle {
                    url,
                    title,
                    outlet,
                    published_at,
                    image_url,
                    snippet,
                },
            )
            .collect())
    }

    async fn store_news_links(
        &self,
        subject: &NewsSubject,
        urls: &[String],
        model: &str,
        checked_at: DateTime<Utc>,
    ) -> Result<()> {
        let (link, mark) = match subject.kind {
            NewsSubjectKind::Bill => (
                r#"
                INSERT INTO bill_news (bill_id, article_id, model)
                SELECT $1, a.id, $3 FROM news_articles a WHERE a.url = ANY($2)
                ON CONFLICT (bill_id, article_id) DO NOTHING
                "#,
                "UPDATE bills SET news_checked_at = $2 WHERE id = $1",
            ),
            NewsSubjectKind::Topic => (
                r#"
                INSERT INTO topic_news (topic_id, article_id, model)
                SELECT $1, a.id, $3 FROM news_articles a WHERE a.url = ANY($2)
                ON CONFLICT (topic_id, article_id) DO NOTHING
                "#,
                "UPDATE topics SET news_checked_at = $2 WHERE id = $1",
            ),
        };
        let mut tx = self.pool.begin().await?;
        if !urls.is_empty() {
            sqlx::query(link)
                .persistent(false)
                .bind(subject.id)
                .bind(urls)
                .bind(model)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query(mark)
            .persistent(false)
            .bind(subject.id)
            .bind(checked_at)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn update_member_profile(&self, member_id: Uuid, e: &MemberProfileData) -> Result<()> {
        let positions = serde_json::to_value(&e.positions)?;
        let committees = serde_json::to_value(&e.committees)?;
        sqlx::query(
            r#"
            UPDATE members SET
                photo_url          = COALESCE($1, photo_url),
                biography          = COALESCE($2, biography),
                party              = COALESCE($3, party),
                county             = COALESCE($4, county),
                status             = COALESCE($5, status),
                standing_end       = COALESCE($6, standing_end),
                standing_ended_on  = COALESCE($7, standing_ended_on),
                standing_note      = COALESCE($8, standing_note),
                standing_source_url = COALESCE($9, standing_source_url),
                positions          = COALESCE($10, positions),
                committees         = COALESCE($11, committees),
                speeches_last_year = COALESCE($12, speeches_last_year),
                speeches_total     = COALESCE($13, speeches_total),
                bills_total        = COALESCE($14, bills_total)
            WHERE id = $15
            "#,
        )
        .persistent(false)
        .bind(e.photo_url.as_deref())
        .bind(e.biography.as_deref())
        .bind(e.party.as_deref())
        .bind(e.county.as_deref())
        .bind(e.status.as_deref())
        .bind(e.standing_end.map(|s| s.as_str()))
        .bind(e.standing_ended_on)
        .bind(e.standing_note.as_deref())
        .bind(e.standing_source_url.as_deref())
        .bind(&positions)
        .bind(&committees)
        .bind(e.speeches_last_year.map(|v| v as i32))
        .bind(e.speeches_total.map(|v| v as i32))
        .bind(e.bills_total.map(|v| v as i32))
        .bind(member_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn link_speakers_to_members(&self, parliament: Option<&str>) -> Result<u64> {
        let mut tx = self.pool.begin().await?;
        let unlinked = Self::unlink_rejected_speakers_in_tx(&mut tx).await?;
        if unlinked > 0 {
            log::info!("Unlinked {unlinked} speakers whose seat and name contradict their member");
        }
        let url_linked = Self::link_url_speakers_in_tx(&mut tx).await?;

        // Unlinked speakers are matched by name when every active appearance
        // is in the same house and parliament. A speaker with a profile link
        // that found no member or was rejected needs a near-exact name ($2),
        // unless its name states a seat to check.
        let name_linked = sqlx::query_scalar::<_, i64>(
            r#"
            WITH speaker_houses AS (
                SELECT sp.id AS speaker_id, min(s.house) AS house,
                       min(s.parliament) AS parliament
                FROM speakers sp
                JOIN sitting_speakers ss ON ss.speaker_id = sp.id AND ss.active
                JOIN sittings s ON s.id = ss.sitting_id
                WHERE sp.member_id IS NULL
                  AND length(sp.name) > 5
                GROUP BY sp.id
                HAVING count(DISTINCT s.house) = 1
                   AND count(DISTINCT s.parliament) = 1
            ), scored AS (
                SELECT sp.id AS speaker_id, m.id AS member_id,
                       speaker_name_score(sp.name, m.name) AS score,
                       CASE WHEN sp.url IS NULL OR speaker_seat(sp.name) IS NOT NULL
                            THEN $3 ELSE $2 END AS min_score
                FROM speakers sp
                JOIN speaker_houses sh ON sh.speaker_id = sp.id
                -- A joint sitting's speakers are members of either House.
                JOIN members m ON (m.house = sh.house OR sh.house = 'Joint Sitting')
                              AND m.parliament = sh.parliament
                              AND ($1::TEXT IS NULL OR m.parliament = $1)
            ), ranked AS (
                SELECT speaker_id, member_id, score,
                       row_number() OVER (PARTITION BY speaker_id ORDER BY score DESC) AS rank,
                       lead(score) OVER (PARTITION BY speaker_id ORDER BY score DESC) AS next_score
                FROM scored
                WHERE score >= min_score
                  AND NOT speaker_link_rejected(
                      (SELECT name FROM speakers WHERE id = scored.speaker_id),
                      false, scored.member_id)
            ), updated AS (
                UPDATE speakers sp
                SET member_id = ranked.member_id
                FROM ranked
                WHERE sp.id = ranked.speaker_id
                  AND ranked.rank = 1
                  AND (ranked.next_score IS NULL OR ranked.score > ranked.next_score)
                RETURNING 1
            )
            SELECT count(*)::BIGINT FROM updated
            "#,
        )
        .persistent(false)
        .bind(parliament)
        .bind(UNSEATED_LINK_NAME_MATCH_MIN_SCORE)
        .bind(NAME_MATCH_MIN_SCORE)
        .fetch_one(&mut *tx)
        .await?;

        // Link NA presiding officers by role. "Hon. Speaker" / "Hon Speaker" are recorded
        // without a URL and won't fuzzy-match because "Speaker" is too generic.
        let role_linked = sqlx::query_scalar::<_, i64>(
            r#"
            WITH updated AS (
                UPDATE speakers sp
                SET    member_id = m.id
                FROM   members m
                WHERE  ($1::TEXT IS NULL OR m.parliament = $1)
                  AND  m.house      = 'National Assembly'
                  AND  sp.member_id IS NULL
                  AND  sp.parliament = m.parliament
                  AND  (
                         (m.role = 'Speaker'
                          AND sp.name ~* '^hon\.?\s+speaker$')
                         OR
                         (m.role ILIKE '%deputy speaker%'
                          AND sp.name ~* '^(the|hon\.?)\s+deputy\s+speaker$')
                       )
                  AND  EXISTS (
                         SELECT 1
                         FROM   sitting_speakers ss
                         JOIN   sittings s ON s.id = ss.sitting_id
                         WHERE  ss.speaker_id = sp.id
                           AND  s.house = 'National Assembly'
                       )
                RETURNING 1
            )
            SELECT count(*)::BIGINT FROM updated
            "#,
        )
        .persistent(false)
        .bind(parliament)
        .fetch_one(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(url_linked + (name_linked + role_linked) as u64)
    }

    async fn link_bill_sponsors_to_members(&self) -> Result<u64> {
        // Speakers may have just been linked to members, so every bill's
        // sponsor is taken from its movers again.
        let mut tx = self.pool.begin().await?;
        let changed = sitting_rows::refresh_bill_sponsors(&mut tx, None).await?;
        tx.commit().await?;
        Ok(changed)
    }

    async fn pending_bill_appearance_summaries(
        &self,
        limit: u32,
    ) -> Result<Vec<PendingBillAppearanceSummary>> {
        let rows = sqlx::query_as::<
            _,
            (
                Uuid,
                String,
                Option<String>,
                Option<String>,
                String,
                NaiveDate,
                String,
                String,
                serde_json::Value,
            ),
        >(
            r#"
            SELECT bm.id, b.name, b.bill_number, bm.stage, bm.section_title,
                   bm.date, bm.house, s.session_type, s.raw_json
            FROM bill_mentions bm
            JOIN bills b ON b.id = bm.bill_id
            JOIN sittings s ON s.id = bm.sitting_id
            WHERE bm.active AND bm.speech_count > 0
              AND (bm.summary IS NULL OR bm.summary_stale_at IS NOT NULL)
            ORDER BY bm.date DESC
            LIMIT $1
            "#,
        )
        .persistent(false)
        .bind(limit as i32)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(
                |(
                    id,
                    bill_name,
                    bill_number,
                    stage,
                    section_title,
                    date,
                    house,
                    session_type,
                    raw_json,
                )| {
                    PendingBillAppearanceSummary {
                        bill_mention_id: id,
                        bill_name,
                        bill_number,
                        stage,
                        section_title,
                        date,
                        house,
                        session_type,
                        sitting_raw_json: raw_json,
                    }
                },
            )
            .collect())
    }

    async fn store_bill_appearance_summary(
        &self,
        bill_mention_id: Uuid,
        summary: &str,
        model: &str,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE bill_mentions SET
                summary = $1, summary_model = $2,
                summary_input_hash = input_hash,
                summary_generated_at = now(),
                summary_stale_at = NULL
            WHERE id = $3
            "#,
        )
        .persistent(false)
        .bind(summary)
        .bind(model)
        .bind(bill_mention_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn pending_bill_journey_summaries(
        &self,
        limit: u32,
    ) -> Result<Vec<PendingBillJourneySummary>> {
        let rows = sqlx::query_as::<
            _,
            (
                Uuid,
                String,
                Option<String>,
                Option<i32>,
                Option<String>,
                serde_json::Value,
            ),
        >(
            r#"
            SELECT b.id, b.name, b.bill_number, b.year, b.sponsor,
                   json_agg(
                     json_build_object(
                       'date',          bm.date,
                       'house',         bm.house,
                       'stage',         bm.stage,
                       'section_title', bm.section_title,
                       'summary',       bm.summary,
                       'speakers_text', (
                         SELECT string_agg(bms.contributions_text, E'\n\n')
                         FROM bill_mention_speakers bms
                          WHERE bms.bill_mention_id = bm.id
                            AND bms.active
                           AND bms.contributions_text IS NOT NULL
                       )
                     )
                     ORDER BY bm.date
                   ) AS mentions
            FROM bills b
            JOIN bill_mentions bm ON bm.bill_id = b.id
            WHERE bm.active
              AND (b.summary IS NULL OR b.summary_stale_at IS NOT NULL)
            GROUP BY b.id
            LIMIT $1
            "#,
        )
        .persistent(false)
        .bind(limit as i32)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .filter_map(|(id, name, number, year, sponsor, mentions_json)| {
                let mentions: Vec<BillMentionContext> =
                    serde_json::from_value(mentions_json).ok()?;
                Some(PendingBillJourneySummary {
                    bill_id: id,
                    bill_name: name,
                    bill_number: number,
                    year,
                    sponsor,
                    mentions,
                })
            })
            .collect())
    }

    async fn store_bill_journey_summary(
        &self,
        bill_id: Uuid,
        summary: &str,
        model: &str,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE bills SET
                summary = $1, summary_model = $2,
                summary_input_hash = (
                    SELECT md5(COALESCE(string_agg(
                        bm.id::text || ':' || bm.input_hash, ',' ORDER BY bm.date, bm.id
                    ) FILTER (WHERE bm.active), ''))
                    FROM bill_mentions bm WHERE bm.bill_id = bills.id
                ),
                summary_generated_at = now(),
                summary_stale_at = NULL
            WHERE id = $3
            "#,
        )
        .persistent(false)
        .bind(summary)
        .bind(model)
        .bind(bill_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn pending_sitting_summaries(&self, limit: u32) -> Result<Vec<PendingSittingSummary>> {
        let rows = sqlx::query_as::<
            _,
            (
                Uuid,
                NaiveDate,
                String,
                String,
                Option<String>,
                serde_json::Value,
            ),
        >(
            r#"
            SELECT id, date, house, session_type, summary AS existing_summary, raw_json
            FROM sittings
            WHERE generated_summary IS NULL OR generated_summary_stale_at IS NOT NULL
            ORDER BY date DESC
            LIMIT $1
            "#,
        )
        .persistent(false)
        .bind(limit as i32)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(
                |(id, date, house, session_type, existing_summary, raw_json)| {
                    PendingSittingSummary {
                        sitting_id: id,
                        date,
                        house,
                        session_type,
                        existing_summary,
                        raw_json,
                    }
                },
            )
            .collect())
    }

    async fn store_sitting_generated_summary(
        &self,
        sitting_id: Uuid,
        summary: &str,
        model: &str,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE sittings SET
                generated_summary = $1,
                generated_summary_model = $2,
                generated_summary_input_hash = md5(raw_json::text),
                generated_summary_generated_at = now(),
                generated_summary_stale_at = NULL
            WHERE id = $3
            "#,
        )
        .persistent(false)
        .bind(summary)
        .bind(model)
        .bind(sitting_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn pending_sittings_without_youtube(
        &self,
        limit: u32,
        oldest_first: bool,
    ) -> Result<Vec<PendingSittingYoutube>> {
        let rows: Vec<PendingYoutubeRow> = sqlx::query_as(&format!(
            r#"
            WITH listed AS (
                SELECT DISTINCT ON (ss.sitting_id)
                       ss.sitting_id, ss.raw_metadata->>'youtube_url' AS url
                FROM sitting_sources ss
                JOIN data_sources ds ON ds.id = ss.data_source_id
                WHERE ds.source_key = $2
                  AND ss.raw_metadata->>'youtube_url' IS NOT NULL
                ORDER BY ss.sitting_id, ss.last_seen_at DESC
            )
            SELECT s.id, s.date, s.house, s.session_type, s.raw_json,
                   s.youtube_url IS NULL AS needs_link,
                   s.youtube_transcript IS NULL AS needs_transcript,
                   s.youtube_url,
                   listed.url
            FROM sittings s
            LEFT JOIN listed ON listed.sitting_id = s.id
            WHERE (
                    -- A missing link is only worth a run when Parliament's
                    -- listing offers a video to confirm.
                    (s.youtube_url IS NULL AND listed.url IS NOT NULL)
                 OR (s.youtube_url IS NOT NULL AND (
                        s.youtube_transcript IS NULL
                     OR NOT EXISTS (SELECT 1 FROM sitting_section_timestamps sst
                                    WHERE sst.sitting_id = s.id)))
                  )
              AND trim(split_part(s.session_type, '·', 1)) IN ('Morning Sitting', 'Afternoon Sitting')
              -- Streams began in 2013: the old site's sittings have none.
              AND s.source <> 'https://info.mzalendo.com'
            ORDER BY s.date {}
            LIMIT $1
            "#,
            if oldest_first { "ASC" } else { "DESC" },
        ))
        .persistent(false)
        .bind(limit as i32)
        .bind(PARLIAMENT_SOURCE_KEY)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(
                |(
                    sitting_id,
                    date,
                    house,
                    session_type,
                    raw_json,
                    needs_link,
                    needs_transcript,
                    youtube_url,
                    listed_youtube_url,
                )| {
                    PendingSittingYoutube {
                        sitting_id,
                        date,
                        house,
                        session_type,
                        raw_json,
                        needs_link,
                        needs_transcript,
                        youtube_url,
                        listed_youtube_url,
                    }
                },
            )
            .collect())
    }

    async fn store_sitting_youtube(
        &self,
        sitting_id: Uuid,
        youtube_url: &str,
        youtube_transcript: Option<&str>,
        transcript_segments: &[TranscriptSegment],
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;

        sqlx::query(
            r#"
            UPDATE sittings SET
                youtube_url = $2,
                youtube_transcript = COALESCE($3, youtube_transcript),
                youtube_transcript_fetched_at =
                    CASE WHEN $3 IS NOT NULL THEN now()
                         ELSE youtube_transcript_fetched_at END
            WHERE id = $1
            "#,
        )
        .persistent(false)
        .bind(sitting_id)
        .bind(youtube_url)
        .bind(youtube_transcript)
        .execute(&mut *tx)
        .await?;

        // A fresh fetch is truth: replace the sitting's captions wholesale.
        // A repeated start time keeps its first line.
        if !transcript_segments.is_empty() {
            let start_ms: Vec<i64> = transcript_segments
                .iter()
                .map(|segment| segment.start_ms)
                .collect();
            let text: Vec<&str> = transcript_segments
                .iter()
                .map(|segment| segment.text.as_str())
                .collect();
            sqlx::query(
                r#"
                INSERT INTO sitting_captions (sitting_id, segments)
                SELECT $1, jsonb_agg(jsonb_build_array(s.ms, s.line) ORDER BY s.ms)
                FROM (
                    SELECT DISTINCT ON (ms) ms, line
                    FROM UNNEST($2::bigint[], $3::text[]) WITH ORDINALITY AS u(ms, line, n)
                    ORDER BY ms, n
                ) s
                ON CONFLICT (sitting_id) DO UPDATE SET segments = EXCLUDED.segments
                "#,
            )
            .persistent(false)
            .bind(sitting_id)
            .bind(&start_ms)
            .bind(&text)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok(())
    }

    async fn get_sitting_transcript_segments(
        &self,
        sitting_id: Uuid,
    ) -> Result<Vec<TranscriptSegment>> {
        let rows = sqlx::query_as::<_, (i64, String)>(
            r#"
            SELECT (pair->>0)::BIGINT, pair->>1
            FROM sitting_captions,
                 jsonb_array_elements(segments) WITH ORDINALITY AS e(pair, n)
            WHERE sitting_id = $1
            ORDER BY n
            "#,
        )
        .persistent(false)
        .bind(sitting_id)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|(start_ms, text)| TranscriptSegment { start_ms, text })
            .collect())
    }

    async fn store_sitting_section_timestamps(
        &self,
        sitting_id: Uuid,
        anchors: &[SectionAnchor],
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM sitting_section_timestamps WHERE sitting_id = $1")
            .persistent(false)
            .bind(sitting_id)
            .execute(&mut *tx)
            .await?;

        let section_types: Vec<&str> = anchors.iter().map(|a| a.section_type.as_str()).collect();
        let subsection_titles: Vec<Option<&str>> = anchors
            .iter()
            .map(|a| a.subsection_title.as_deref())
            .collect();
        let start_ms: Vec<i64> = anchors.iter().map(|a| a.start_ms).collect();
        sqlx::query(
            r#"
            INSERT INTO sitting_section_timestamps
                (sitting_id, section_type, subsection_title, start_ms)
            SELECT $1, s.section_type, s.subsection_title, s.start_ms
            FROM UNNEST($2::text[], $3::text[], $4::bigint[]) AS s(section_type, subsection_title, start_ms)
            "#,
        )
        .persistent(false)
        .bind(sitting_id)
        .bind(&section_types)
        .bind(&subsection_titles)
        .bind(&start_ms)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(())
    }
}

/// id, bill_id, sitting_id, date, house, section_title, stage.
type StoredDebateRow = (Uuid, Uuid, Uuid, NaiveDate, String, String, Option<String>);

/// A stored debate, for `fix-bills`.
#[derive(Debug, Clone)]
pub struct StoredDebate {
    pub id: Uuid,
    pub bill_id: Uuid,
    pub sitting_id: Uuid,
    pub date: NaiveDate,
    pub house: String,
    pub section_title: String,
    pub stage: Option<String>,
}

/// A speaker as `speakers` is unique on: name, url, house, parliament.
type MoverKey = (String, Option<String>, String, String);

/// What `fix-bills` found, planned and (unless a dry run) changed.
#[derive(Debug, Default, Clone)]
pub struct FixBillsReport {
    pub debates: usize,
    pub sittings: usize,
    /// Sittings whose stored transcript could not be read.
    pub unreadable: usize,
    pub planned_new: usize,
    pub planned_moves: usize,
    pub planned_merges: usize,
    pub planned_renumbers: usize,
    /// Debates whose transcript names a mover.
    pub with_mover: usize,
    pub dry_run: bool,
    /// One line per destination, merge and renumbering.
    pub details: Vec<String>,
    pub applied: Option<BillRepairCounts>,
}

impl FixBillsReport {
    /// Whether the store needed no repair of bill identity.
    pub fn is_clean(&self) -> bool {
        self.planned_new == 0
            && self.planned_moves == 0
            && self.planned_merges == 0
            && self.planned_renumbers == 0
    }
}

impl std::fmt::Display for FixBillsReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} debate(s) read from {} sitting(s) ({} unreadable); {} new bill(s), {} debate(s) moved, {} merge(s), {} renumbered; {} debate(s) with a mover",
            self.debates,
            self.sittings,
            self.unreadable,
            self.planned_new,
            self.planned_moves,
            self.planned_merges,
            self.planned_renumbers,
            self.with_mover
        )?;
        match &self.applied {
            Some(counts) => write!(
                f,
                ". Applied: {} created, {} moved, {} merged, {} renumbered, {} journey(s) marked stale, {} House(s) corrected, {} mover(s) recorded, {} sponsor(s) changed",
                counts.created,
                counts.moved,
                counts.merged,
                counts.renumbered,
                counts.stale_journeys,
                counts.houses,
                counts.movers,
                counts.sponsors
            ),
            None if self.dry_run => write!(f, " (dry run, nothing changed)"),
            None => Ok(()),
        }
    }
}

/// What linking committee reports to bills found.
#[derive(Debug, Default, Clone, Copy)]
pub struct ReportLinks {
    /// Active reports read.
    pub reports: u64,
    /// Reports about a bill we hold.
    pub linked: u64,
    /// Reports whose bill changed (linked, relinked or unlinked).
    pub changed: u64,
    pub dry_run: bool,
}

impl std::fmt::Display for ReportLinks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} of {} committee report(s) are about a bill we hold; {} {}",
            self.linked,
            self.reports,
            self.changed,
            if self.dry_run {
                "would change"
            } else {
                "changed"
            }
        )
    }
}

/// What `fix-bills` changed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BillRepairCounts {
    pub created: u64,
    pub moved: u64,
    pub merged: u64,
    pub renumbered: u64,
    pub stale_journeys: u64,
    pub houses: u64,
    pub movers: u64,
    pub sponsors: u64,
}

/// Fold each duplicate bill into its survivor inside `tx`: its debates move
/// (colliding ones fold into one row), the survivor keeps what it was
/// missing, news links move, and the duplicate is deleted. `merges` holds
/// (duplicate, survivor) pairs.
async fn merge_bills_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    merges: &[(Uuid, Uuid)],
) -> Result<()> {
    if merges.is_empty() {
        return Ok(());
    }
    let duplicates: Vec<Uuid> = merges.iter().map(|(duplicate, _)| *duplicate).collect();
    let survivors: Vec<Uuid> = merges.iter().map(|(_, survivor)| *survivor).collect();

    sqlx::query(
        r#"
            CREATE TEMP TABLE bill_merge_map (
                duplicate UUID PRIMARY KEY,
                survivor  UUID NOT NULL
            ) ON COMMIT DROP
            "#,
    )
    .persistent(false)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        r#"
            INSERT INTO bill_merge_map (duplicate, survivor)
            SELECT * FROM UNNEST($1::uuid[], $2::uuid[])
            "#,
    )
    .persistent(false)
    .bind(&duplicates)
    .bind(&survivors)
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        r#"
        CREATE TEMP TABLE mention_move (
            mention UUID PRIMARY KEY,
            target  UUID NOT NULL
        ) ON COMMIT DROP
        "#,
    )
    .persistent(false)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        r#"
        INSERT INTO mention_move (mention, target)
        SELECT bm.id, m.survivor
        FROM bill_mentions bm
        JOIN bill_merge_map m ON m.duplicate = bm.bill_id
        "#,
    )
    .persistent(false)
    .execute(&mut **tx)
    .await?;
    move_mentions_in(tx).await?;

    // Keep whatever the survivor was missing. When both rows have a
    // journey summary the survivor's stands and the other is stale.
    sqlx::query(
        r#"
            UPDATE bills b SET
                bill_number = COALESCE(b.bill_number, d.bill_number),
                year = COALESCE(b.year, d.year),
                tracker_url = COALESCE(b.tracker_url, d.tracker_url),
                stage = COALESCE(b.stage, d.stage),
                stage_kind = COALESCE(b.stage_kind, d.stage_kind),
                stage_date = COALESCE(b.stage_date, d.stage_date),
                stage_history = COALESCE(b.stage_history, d.stage_history),
                stage_checked_at = greatest(
                    b.stage_checked_at, d.stage_checked_at),
                document_url = COALESCE(b.document_url, d.document_url),
                document_kind = COALESCE(b.document_kind, d.document_kind),
                kenya_law_url = COALESCE(b.kenya_law_url, d.kenya_law_url),
                kenya_law_work = COALESCE(b.kenya_law_work, d.kenya_law_work),
                kenya_law_date = COALESCE(b.kenya_law_date, d.kenya_law_date),
                house = COALESCE(b.house, d.house),
                document_checked_at = greatest(
                    b.document_checked_at, d.document_checked_at),
                name_source = COALESCE(b.name_source, d.name_source),
                name_checked_at = greatest(
                    b.name_checked_at, d.name_checked_at),
                news_checked_at = NULL,
                summary = COALESCE(b.summary, d.summary),
                summary_model = CASE WHEN b.summary IS NULL
                    THEN d.summary_model ELSE b.summary_model END,
                summary_input_hash = CASE WHEN b.summary IS NULL
                    THEN d.summary_input_hash ELSE b.summary_input_hash END,
                summary_prompt_version = CASE WHEN b.summary IS NULL
                    THEN d.summary_prompt_version ELSE b.summary_prompt_version END,
                summary_generated_at = CASE WHEN b.summary IS NULL
                    THEN d.summary_generated_at ELSE b.summary_generated_at END,
                summary_stale_at = CASE
                    WHEN b.summary IS NOT NULL THEN now()
                    ELSE d.summary_stale_at END,
                updated_at = now()
            FROM (
                SELECT DISTINCT ON (m.survivor)
                       m.survivor AS survivor_id, dup.*
                FROM bill_merge_map m
                JOIN bills dup ON dup.id = m.duplicate
                ORDER BY m.survivor,
                         (dup.tracker_url IS NULL),
                         (dup.bill_number IS NULL),
                         dup.updated_at DESC
            ) d
            WHERE b.id = d.survivor_id
            "#,
    )
    .persistent(false)
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        r#"
            INSERT INTO bill_news (bill_id, article_id, model, linked_at)
            SELECT m.survivor, n.article_id, n.model, n.linked_at
            FROM bill_news n
            JOIN bill_merge_map m ON m.duplicate = n.bill_id
            ON CONFLICT (bill_id, article_id) DO NOTHING
            "#,
    )
    .persistent(false)
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        r#"
            UPDATE committee_reports r SET bill_id = m.survivor
            FROM bill_merge_map m
            WHERE r.bill_id = m.duplicate
            "#,
    )
    .persistent(false)
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        r#"
            DELETE FROM bills WHERE id IN (SELECT duplicate FROM bill_merge_map)
            "#,
    )
    .persistent(false)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DROP TABLE bill_merge_map")
        .persistent(false)
        .execute(&mut **tx)
        .await?;
    // The survivor's sponsor comes from its movers, now including the
    // duplicates' debates, never from a duplicate's own sponsor fields.
    sitting_rows::refresh_bill_sponsors(tx, None).await?;
    Ok(())
}

/// Move the debates listed in the temp table `mention_move (mention,
/// target)` to their target bills inside `tx`. A debate landing on a bill
/// and stage the target already holds for that sitting folds into that row:
/// speech counts add up, speakers merge, and a summary carries over when the
/// kept row has none. Summaries of folded rows are marked stale.
async fn move_mentions_in(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> Result<()> {
    // A moved debate can land on a bill and stage that already has a row
    // for its sitting. Those rows fold into one before the rest move.
    sqlx::query(
        r#"
            CREATE TEMP TABLE bill_mention_map (
                duplicate UUID PRIMARY KEY,
                survivor  UUID NOT NULL
            ) ON COMMIT DROP
            "#,
    )
    .persistent(false)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        r#"
            WITH slots AS (
                SELECT bm.id, bm.sitting_id, bm.stage,
                       COALESCE(mv.target, bm.bill_id) AS survivor,
                       (mv.mention IS NULL) AS on_survivor
                FROM bill_mentions bm
                LEFT JOIN mention_move mv ON mv.mention = bm.id
                WHERE bm.id IN (SELECT mention FROM mention_move)
                   OR bm.bill_id IN (SELECT target FROM mention_move)
            ), ranked AS (
                SELECT id,
                       first_value(id) OVER (
                           PARTITION BY survivor, sitting_id, stage
                           ORDER BY on_survivor DESC, id
                       ) AS target
                FROM slots
            )
            INSERT INTO bill_mention_map (duplicate, survivor)
            SELECT id, target FROM ranked WHERE id <> target
            "#,
    )
    .persistent(false)
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        r#"
            WITH totals AS (
                SELECT mm.survivor,
                       sum(dm.speech_count)::int AS speech_count,
                       bool_or(dm.active) AS active,
                       (array_agg(dm.section_title
                                  ORDER BY length(dm.section_title) DESC))[1]
                           AS section_title,
                       (array_agg(dm.mover_id ORDER BY dm.id)
                            FILTER (WHERE dm.mover_id IS NOT NULL))[1] AS mover_id
                FROM bill_mention_map mm
                JOIN bill_mentions dm ON dm.id = mm.duplicate
                GROUP BY mm.survivor
            ), moved AS (
                SELECT DISTINCT ON (mm.survivor)
                       mm.survivor, dm.summary, dm.summary_model,
                       dm.summary_input_hash, dm.summary_prompt_version,
                       dm.summary_generated_at, dm.summary_stale_at
                FROM bill_mention_map mm
                JOIN bill_mentions dm ON dm.id = mm.duplicate
                WHERE dm.summary IS NOT NULL
                ORDER BY mm.survivor, dm.summary_generated_at DESC NULLS LAST
            )
            UPDATE bill_mentions sm SET
                speech_count = sm.speech_count + t.speech_count,
                section_title = CASE
                    WHEN length(t.section_title) > length(sm.section_title)
                    THEN t.section_title ELSE sm.section_title END,
                active = sm.active OR t.active,
                mover_id = COALESCE(sm.mover_id, t.mover_id),
                summary = COALESCE(sm.summary, mv.summary),
                summary_model = CASE WHEN sm.summary IS NULL
                    THEN mv.summary_model ELSE sm.summary_model END,
                summary_input_hash = CASE WHEN sm.summary IS NULL
                    THEN mv.summary_input_hash ELSE sm.summary_input_hash END,
                summary_prompt_version = CASE WHEN sm.summary IS NULL
                    THEN mv.summary_prompt_version ELSE sm.summary_prompt_version END,
                summary_generated_at = CASE WHEN sm.summary IS NULL
                    THEN mv.summary_generated_at ELSE sm.summary_generated_at END,
                -- The merged row is a new input, so an existing summary
                -- has to be regenerated rather than trusted.
                summary_stale_at = CASE WHEN sm.summary IS NOT NULL
                    THEN now() ELSE mv.summary_stale_at END
            FROM totals t
            LEFT JOIN moved mv ON mv.survivor = t.survivor
            WHERE sm.id = t.survivor
            "#,
    )
    .persistent(false)
    .execute(&mut **tx)
    .await?;

    // One speaker can appear in both rows. Aggregate first so the
    // upsert never touches the same key twice.
    sqlx::query(
        r#"
            INSERT INTO bill_mention_speakers AS bms (
                bill_mention_id, speaker_id, speech_count, contributions_text,
                active, first_seen_at, last_seen_at, input_hash
            )
            SELECT mm.survivor, d.speaker_id,
                   sum(d.speech_count)::int,
                   string_agg(DISTINCT d.contributions_text, E'\n'),
                   bool_or(d.active),
                   min(d.first_seen_at),
                   max(d.last_seen_at),
                   max(d.input_hash)
            FROM bill_mention_map mm
            JOIN bill_mention_speakers d ON d.bill_mention_id = mm.duplicate
            GROUP BY mm.survivor, d.speaker_id
            ON CONFLICT (bill_mention_id, speaker_id) DO UPDATE SET
                -- Colliding mentions come from different sections, so
                -- counts add up unless the same speech was copied twice.
                speech_count = CASE
                    WHEN strpos(bms.contributions_text,
                                EXCLUDED.contributions_text) > 0
                    THEN greatest(bms.speech_count, EXCLUDED.speech_count)
                    ELSE bms.speech_count + EXCLUDED.speech_count
                END,
                contributions_text = CASE
                    WHEN bms.contributions_text IS NULL
                    THEN EXCLUDED.contributions_text
                    WHEN EXCLUDED.contributions_text IS NULL
                    THEN bms.contributions_text
                    WHEN strpos(bms.contributions_text,
                                EXCLUDED.contributions_text) > 0
                    THEN bms.contributions_text
                    ELSE concat_ws(E'\n', bms.contributions_text,
                                   EXCLUDED.contributions_text)
                END,
                summary_stale_at = CASE WHEN bms.summary IS NOT NULL
                    THEN now() ELSE bms.summary_stale_at END,
                first_seen_at = least(bms.first_seen_at, EXCLUDED.first_seen_at),
                last_seen_at = greatest(bms.last_seen_at, EXCLUDED.last_seen_at),
                active = bms.active OR EXCLUDED.active
            "#,
    )
    .persistent(false)
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        r#"
            DELETE FROM bill_mentions
            WHERE id IN (SELECT duplicate FROM bill_mention_map)
            "#,
    )
    .persistent(false)
    .execute(&mut **tx)
    .await?;

    // Two bills can swap debates of one sitting and stage, and Postgres
    // checks the unique key row by row, so the moved rows first take a
    // placeholder stage of their own and then get their stage back.
    sqlx::query(
        r#"
        CREATE TEMP TABLE moving_stage ON COMMIT DROP AS
        SELECT bm.id, bm.stage
        FROM bill_mentions bm
        JOIN mention_move mv ON mv.mention = bm.id
        "#,
    )
    .persistent(false)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        r#"
        UPDATE bill_mentions bm
        SET bill_id = mv.target, stage = 'moving ' || bm.id::text
        FROM mention_move mv
        WHERE bm.id = mv.mention
        "#,
    )
    .persistent(false)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        r#"
        UPDATE bill_mentions bm SET stage = ms.stage
        FROM moving_stage ms
        WHERE bm.id = ms.id
        "#,
    )
    .persistent(false)
    .execute(&mut **tx)
    .await?;
    // Dropped here so one transaction can move debates more than once.
    sqlx::query("DROP TABLE bill_mention_map, mention_move, moving_stage")
        .persistent(false)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        BILL_DOCUMENT_MIGRATION, BILL_IDENTITY_MIGRATION, BILL_NAME_MIGRATION,
        BILL_STAGE_MIGRATION, COMMITTEE_REPORT_BILLS_MIGRATION,
        COMMITTEE_REPORT_SUMMARIES_MIGRATION, COMMITTEES_MIGRATION,
        DERIVED_RECONCILIATION_MIGRATION, FIND_CANONICAL_MEMBER_SQL,
        FIND_MEMBER_SOURCE_BY_EXTERNAL_KEY_SQL, FIND_MEMBER_SOURCE_BY_URL_SQL,
        INGESTION_RUN_ACCOUNTING_MIGRATION, INSERT_MEMBER_SOURCE_SQL, INSERT_SITTING_SQL,
        KENYA_LAW_MIGRATION, MEMBER_COUNTY_MIGRATION, MEMBER_STANDING_MIGRATION, MIGRATIONS,
        NEWS_MIGRATION, PARLIAMENT_SOURCE_MIGRATION, PARTY_ABBREVIATION_MIGRATION,
        SITTING_CAPTIONS_MIGRATION, SITTING_PARLIAMENT_MIGRATION,
        SITTING_SECTION_TIMESTAMPS_MIGRATION, SITTING_TRANSCRIPT_SEGMENTS_MIGRATION,
        SITTING_YOUTUBE_TRANSCRIPT_MIGRATION, SOURCE_IDENTITY_MIGRATION, SPEAKER_CONTEXT_MIGRATION,
        SPEAKER_NAME_CHECK_MIGRATION, SPEAKER_SEATS_MIGRATION, SUMMARY_SEARCH_MIGRATION,
        UPDATE_CANONICAL_MEMBER_SQL, UPDATE_SITTING_SQL,
    };

    #[test]
    fn source_identity_migration_is_in_runtime_migrations() {
        assert!(MIGRATIONS.contains(SOURCE_IDENTITY_MIGRATION));
        let derived_position = MIGRATIONS.find(DERIVED_RECONCILIATION_MIGRATION).unwrap();
        let run_position = MIGRATIONS.find(INGESTION_RUN_ACCOUNTING_MIGRATION).unwrap();
        let parliament_position = MIGRATIONS.find(SITTING_PARLIAMENT_MIGRATION).unwrap();
        let speaker_position = MIGRATIONS.find(SPEAKER_CONTEXT_MIGRATION).unwrap();
        assert!(derived_position < run_position);
        assert!(run_position < parliament_position);
        assert!(parliament_position < speaker_position);
    }

    #[test]
    fn transcript_migrations_are_registered_in_order() {
        assert!(MIGRATIONS.contains(SITTING_YOUTUBE_TRANSCRIPT_MIGRATION));
        assert!(MIGRATIONS.contains(SITTING_TRANSCRIPT_SEGMENTS_MIGRATION));
        assert!(MIGRATIONS.contains(SITTING_SECTION_TIMESTAMPS_MIGRATION));
        assert!(MIGRATIONS.contains(MEMBER_COUNTY_MIGRATION));
        let speaker_position = MIGRATIONS.find(SPEAKER_CONTEXT_MIGRATION).unwrap();
        let youtube_position = MIGRATIONS
            .find(SITTING_YOUTUBE_TRANSCRIPT_MIGRATION)
            .unwrap();
        let segments_position = MIGRATIONS
            .find(SITTING_TRANSCRIPT_SEGMENTS_MIGRATION)
            .unwrap();
        let timestamps_position = MIGRATIONS
            .find(SITTING_SECTION_TIMESTAMPS_MIGRATION)
            .unwrap();
        let county_position = MIGRATIONS.find(MEMBER_COUNTY_MIGRATION).unwrap();
        let standing_position = MIGRATIONS.find(MEMBER_STANDING_MIGRATION).unwrap();
        let bill_stage_position = MIGRATIONS.find(BILL_STAGE_MIGRATION).unwrap();
        assert!(speaker_position < youtube_position);
        assert!(youtube_position < segments_position);
        assert!(segments_position < timestamps_position);
        assert!(timestamps_position < county_position);
        assert!(county_position < standing_position);
        assert!(standing_position < bill_stage_position);
        let bill_document_position = MIGRATIONS.find(BILL_DOCUMENT_MIGRATION).unwrap();
        assert!(bill_stage_position < bill_document_position);
        let bill_name_position = MIGRATIONS.find(BILL_NAME_MIGRATION).unwrap();
        assert!(bill_document_position < bill_name_position);
        let news_position = MIGRATIONS.find(NEWS_MIGRATION).unwrap();
        assert!(bill_name_position < news_position);
        let speaker_seats_position = MIGRATIONS.find(SPEAKER_SEATS_MIGRATION).unwrap();
        assert!(news_position < speaker_seats_position);
        let speaker_name_check_position = MIGRATIONS.find(SPEAKER_NAME_CHECK_MIGRATION).unwrap();
        assert!(speaker_seats_position < speaker_name_check_position);
        let parliament_source_position = MIGRATIONS.find(PARLIAMENT_SOURCE_MIGRATION).unwrap();
        assert!(speaker_name_check_position < parliament_source_position);
        let kenya_law_position = MIGRATIONS.find(KENYA_LAW_MIGRATION).unwrap();
        assert!(parliament_source_position < kenya_law_position);
        let committees_position = MIGRATIONS.find(COMMITTEES_MIGRATION).unwrap();
        assert!(kenya_law_position < committees_position);
        let committees_position = MIGRATIONS.find(COMMITTEES_MIGRATION).unwrap();
        let captions_position = MIGRATIONS.find(SITTING_CAPTIONS_MIGRATION).unwrap();
        assert!(segments_position < captions_position);
        assert!(committees_position < captions_position);
        let party_position = MIGRATIONS.find(PARTY_ABBREVIATION_MIGRATION).unwrap();
        assert!(captions_position < party_position);
        let summary_search_position = MIGRATIONS.find(SUMMARY_SEARCH_MIGRATION).unwrap();
        assert!(party_position < summary_search_position);
        let bill_identity_position = MIGRATIONS.find(BILL_IDENTITY_MIGRATION).unwrap();
        assert!(summary_search_position < bill_identity_position);
        let report_bills_position = MIGRATIONS.find(COMMITTEE_REPORT_BILLS_MIGRATION).unwrap();
        assert!(bill_identity_position < report_bills_position);
        let report_summaries_position = MIGRATIONS
            .find(COMMITTEE_REPORT_SUMMARIES_MIGRATION)
            .unwrap();
        assert!(report_bills_position < report_summaries_position);
        assert!(MIGRATIONS.ends_with(COMMITTEE_REPORT_SUMMARIES_MIGRATION));
    }

    #[test]
    fn committee_report_summaries_migration_is_additive() {
        let sql = COMMITTEE_REPORT_SUMMARIES_MIGRATION;
        for column in [
            "summary ",
            "summary_model",
            "summary_input_hash",
            "summary_generated_at",
            "summary_checked_at",
            "summary_skip_reason",
        ] {
            assert!(
                sql.contains(&format!("ADD COLUMN IF NOT EXISTS {column}")),
                "{column}"
            );
        }
        assert!(!sql.contains("DROP "));
        assert!(!sql.contains("DELETE FROM"));
    }

    #[test]
    fn committee_report_bills_migration_is_additive() {
        let sql = COMMITTEE_REPORT_BILLS_MIGRATION;
        assert!(sql.contains(
            "ADD COLUMN IF NOT EXISTS bill_id UUID REFERENCES bills(id) ON DELETE SET NULL"
        ));
        assert!(sql.contains("CREATE INDEX IF NOT EXISTS committee_reports_bill_idx"));
        assert!(!sql.contains("DROP "));
        assert!(!sql.contains("DELETE FROM"));
    }

    #[test]
    fn bill_identity_migration_is_idempotent_and_generated() {
        let sql = BILL_IDENTITY_MIGRATION;
        assert!(sql.contains("CREATE OR REPLACE FUNCTION bill_key_of(number TEXT)"));
        assert!(sql.contains("IMMUTABLE"));
        assert!(sql.contains("ALTER TABLE bills ADD COLUMN IF NOT EXISTS bill_key TEXT"));
        assert!(sql.contains("GENERATED ALWAYS AS (bill_key_of(bill_number)) STORED"));
        assert!(sql.contains("CREATE INDEX IF NOT EXISTS bills_bill_key_idx"));
        assert!(sql.contains("ALTER TABLE bill_mentions ADD COLUMN IF NOT EXISTS mover_id UUID"));
        assert!(!sql.contains("DROP "));
        assert!(!sql.contains("DELETE FROM"));
    }

    #[test]
    fn summary_search_migration_is_idempotent_and_generated() {
        for table in ["bills", "topics"] {
            assert!(SUMMARY_SEARCH_MIGRATION.contains(&format!(
                "ALTER TABLE {table} ADD COLUMN IF NOT EXISTS summary_search_vector tsvector"
            )));
            assert!(SUMMARY_SEARCH_MIGRATION.contains(&format!(
                "CREATE INDEX IF NOT EXISTS {table}_summary_search_vector_idx"
            )));
        }
        assert_eq!(
            SUMMARY_SEARCH_MIGRATION
                .matches("GENERATED ALWAYS AS (to_tsvector('simple'::regconfig")
                .count(),
            2
        );
    }

    #[test]
    fn derived_migration_is_additive_and_backfills_hashes() {
        for table in [
            "sitting_speakers",
            "bill_mentions",
            "bill_mention_speakers",
            "topics",
            "topic_speakers",
        ] {
            assert!(
                DERIVED_RECONCILIATION_MIGRATION.contains(&format!("ALTER TABLE {table}")),
                "missing lifecycle metadata for {table}"
            );
        }
        for column in ["active", "first_seen_at", "last_seen_at", "input_hash"] {
            assert!(DERIVED_RECONCILIATION_MIGRATION.contains(column));
        }
        assert!(!DERIVED_RECONCILIATION_MIGRATION.contains("DELETE FROM"));
        assert!(DERIVED_RECONCILIATION_MIGRATION.contains("md5(speech_count::text"));
        assert!(DERIVED_RECONCILIATION_MIGRATION.contains("summary_input_hash"));
    }

    #[test]
    fn source_identity_migration_covers_required_tables_and_summary_lifecycle() {
        for table in [
            "data_sources",
            "ingestion_runs",
            "sitting_sources",
            "member_sources",
        ] {
            assert!(
                SOURCE_IDENTITY_MIGRATION.contains(&format!("CREATE TABLE IF NOT EXISTS {table}")),
                "missing idempotent creation for {table}"
            );
        }

        for table in [
            "sittings",
            "bills",
            "bill_mentions",
            "bill_mention_speakers",
            "topics",
            "topic_speakers",
        ] {
            let alter = format!("ALTER TABLE {table}");
            assert!(
                SOURCE_IDENTITY_MIGRATION.contains(&alter),
                "missing summary lifecycle metadata for {table}"
            );
        }

        assert!(SOURCE_IDENTITY_MIGRATION.contains("'mzalendo-current'"));
        assert!(SOURCE_IDENTITY_MIGRATION.contains("'mzalendo-archive'"));
        assert!(SOURCE_IDENTITY_MIGRATION.contains("INSERT INTO member_sources"));
        assert!(SOURCE_IDENTITY_MIGRATION.contains("external_key, source_url, normalized_url"));
        assert!(SOURCE_IDENTITY_MIGRATION.contains("ON CONFLICT DO NOTHING"));
    }

    #[test]
    fn storage_verdicts() {
        use crate::postgres::{StorageHealth, StorageVerdict};
        let health = |mb: u64, read_only| StorageHealth {
            size_bytes: mb * 1_000_000,
            read_only,
        };
        assert_eq!(
            health(883, true).verdict(Some(500)),
            StorageVerdict::ReadOnly { size_mb: 883 }
        );
        assert_eq!(
            health(400, false).verdict(Some(500)),
            StorageVerdict::NearLimit {
                size_mb: 400,
                limit_mb: 500
            }
        );
        assert_eq!(health(399, false).verdict(Some(500)), StorageVerdict::Ok);
        assert_eq!(health(9_000, false).verdict(None), StorageVerdict::Ok);
    }

    #[test]
    fn canonical_sitting_updates_do_not_overwrite_derived_or_lifecycle_data() {
        for protected_column in [
            "embedding",
            "generated_summary_prompt_version",
            "generated_summary_generated_at",
            "ingested_at",
        ] {
            assert!(
                !UPDATE_SITTING_SQL.contains(protected_column),
                "canonical update touches {protected_column}"
            );
            assert!(
                !INSERT_SITTING_SQL.contains(protected_column),
                "legacy URL conflict update touches {protected_column}"
            );
        }

        assert!(!UPDATE_SITTING_SQL.contains("generated_summary ="));
        assert!(!UPDATE_SITTING_SQL.contains("generated_summary_model ="));
        assert!(!UPDATE_SITTING_SQL.contains("generated_summary_input_hash ="));
        assert!(!INSERT_SITTING_SQL.contains("generated_summary ="));
        assert!(!INSERT_SITTING_SQL.contains("generated_summary_model ="));
        assert!(!INSERT_SITTING_SQL.contains("generated_summary_input_hash ="));
        assert!(UPDATE_SITTING_SQL.contains("WHERE id = $6"));
        assert!(UPDATE_SITTING_SQL.contains("generated_summary_input_hash IS DISTINCT FROM"));
        assert!(UPDATE_SITTING_SQL.contains("COALESCE(generated_summary_stale_at, now())"));
        assert!(INSERT_SITTING_SQL.contains("ON CONFLICT (url) DO UPDATE"));
    }

    #[test]
    fn member_resolution_sql_uses_source_aliases_and_a_unique_strict_fallback() {
        assert!(FIND_MEMBER_SOURCE_BY_EXTERNAL_KEY_SQL.contains("member_sources"));
        assert!(FIND_MEMBER_SOURCE_BY_EXTERNAL_KEY_SQL.contains("data_source_id = $1"));
        assert!(FIND_MEMBER_SOURCE_BY_EXTERNAL_KEY_SQL.contains("external_key = $2"));
        assert!(FIND_MEMBER_SOURCE_BY_URL_SQL.contains("normalized_url = $2"));

        for predicate in [
            "lower(regexp_replace(btrim(name), '\\s+', ' ', 'g')) = $1",
            "house = $2",
            "parliament = $3",
            "constituency IS NOT DISTINCT FROM $4",
            "LIMIT 2",
        ] {
            assert!(
                FIND_CANONICAL_MEMBER_SQL.contains(predicate),
                "missing conservative member predicate: {predicate}"
            );
        }
        assert!(!FIND_CANONICAL_MEMBER_SQL.contains("similarity"));
        assert!(INSERT_MEMBER_SOURCE_SQL.contains("member_sources"));
    }

    #[test]
    fn member_match_updates_preserve_uuid_url_and_profile_enrichment() {
        assert!(UPDATE_CANONICAL_MEMBER_SQL.contains("WHERE id = $5"));
        for protected_column in [
            "url",
            "photo_url",
            "biography",
            "party",
            "positions",
            "committees",
            "speeches_last_year",
            "speeches_total",
            "bills_total",
        ] {
            assert!(
                !UPDATE_CANONICAL_MEMBER_SQL.contains(protected_column),
                "member match update touches {protected_column}"
            );
        }
    }
}
