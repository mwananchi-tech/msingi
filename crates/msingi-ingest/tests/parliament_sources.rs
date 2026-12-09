use chrono::NaiveDate;
use msingi::{DataSource, HansardSitting, House};
use msingi_ingest::parliament_sources::{MatchBasis, MatchOutcome, SessionSource, match_listing};
use msingi_ingest::{DataStore, PostgresStore};
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

const LOCAL_TEST_DATABASE_URL: &str = "postgres://msingi:msingi@localhost:5432/msingi";

fn sitting(document: u64, session_type: &str) -> HansardSitting {
    HansardSitting {
        house: House::Senate,
        date: NaiveDate::from_ymd_opt(1999, 12, 1).unwrap(),
        url: format!("https://mzalendo.com/democracy-tools/hansard/document/{document}/"),
        session_type: session_type.to_owned(),
        sections: Vec::new(),
        source: DataSource::MzalendoCurrent,
        day_of_week: Some("Wednesday".to_owned()),
        start_time: None,
        end_time: None,
        parliament_number: None,
        session_number: None,
        speaker_in_chair: None,
        summary: None,
        sentiment: None,
        pdf_url: None,
    }
}

/// A sitting held from mzalendo and listed by Parliament stays one sitting
/// with two sources, however often either is seen again.
#[tokio::test]
#[ignore = "requires the explicitly configured local integration database"]
async fn a_sitting_seen_from_both_sources_stays_one_row() {
    let database_url = std::env::var("MSINGI_TEST_DATABASE_URL")
        .expect("MSINGI_TEST_DATABASE_URL must be explicitly set");
    assert_eq!(database_url, LOCAL_TEST_DATABASE_URL);

    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .unwrap();
    let mut test_lock = pool.acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(734821950)")
        .execute(&mut *test_lock)
        .await
        .unwrap();
    let store = PostgresStore::from_pool(pool.clone());
    store.migrate().await.unwrap();

    let marker = Uuid::new_v4();
    let parliament = format!("test-parliament-sources-{marker}");
    let document = 900_000_000 + (marker.as_u128() % 99_000_000) as u64;
    let morning = sitting(document, "Morning Sitting");
    let afternoon = sitting(document + 1, "Afternoon Sitting · Mzalendo");
    let morning_id = store
        .reconcile_sitting(&morning, &parliament, &[], &[], &[])
        .await
        .unwrap()
        .sitting_id;
    let afternoon_id = store
        .reconcile_sitting(&afternoon, &parliament, &[], &[], &[])
        .await
        .unwrap()
        .sitting_id;

    // The matcher sees both, with the afternoon's loose label made canonical.
    let held = store.held_sittings(&parliament).await.unwrap();
    assert_eq!(held.len(), 2);
    let pdf = format!(
        "https://www.parliament.go.ke/sites/default/files/1999-12/Wednesday%2C%201st%20December%2C%201999%20at%202.30%20p.m.%20{marker}.pdf"
    );
    let day: Vec<_> = held.iter().collect();
    assert_eq!(
        match_listing(
            &pdf,
            Some(("Afternoon Sitting", SessionSource::FileName)),
            &day
        ),
        MatchOutcome::Matched {
            sitting_id: afternoon_id,
            basis: MatchBasis::FileNameSession,
        }
    );

    let metadata = serde_json::json!({ "match": "file_name_session" });
    assert_eq!(
        store
            .attach_parliament_pdf(afternoon_id, &pdf, &metadata)
            .await
            .unwrap(),
        afternoon_id
    );
    // Seen again, written without www and over http: the same source row.
    let same_pdf = pdf.replace("https://www.", "http://");
    assert_eq!(
        store
            .attach_parliament_pdf(afternoon_id, &same_pdf, &metadata)
            .await
            .unwrap(),
        afternoon_id
    );
    // A later match to another sitting never moves the PDF.
    assert_eq!(
        store
            .attach_parliament_pdf(morning_id, &pdf, &metadata)
            .await
            .unwrap(),
        afternoon_id
    );
    // Mzalendo refreshes the sitting: still the same canonical row.
    assert_eq!(
        store
            .reconcile_sitting(&afternoon, &parliament, &[], &[], &[])
            .await
            .unwrap()
            .sitting_id,
        afternoon_id
    );

    let (sittings,): (i64,) = sqlx::query_as("SELECT count(*) FROM sittings WHERE parliament = $1")
        .bind(&parliament)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(sittings, 2);
    let sources: Vec<(String,)> = sqlx::query_as(
        r#"
        SELECT ds.source_key
        FROM sitting_sources ss
        JOIN data_sources ds ON ds.id = ss.data_source_id
        WHERE ss.sitting_id = $1
        ORDER BY ds.source_key
        "#,
    )
    .bind(afternoon_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        sources,
        vec![
            ("mzalendo-current".to_owned(),),
            ("parliament-go-ke".to_owned(),)
        ]
    );
    let attached = store.parliament_pdf_sittings().await.unwrap();
    let key = format!(
        "/sites/default/files/1999-12/Wednesday%2C%201st%20December%2C%201999%20at%202.30%20p.m.%20{marker}.pdf"
    );
    assert_eq!(attached.get(&key), Some(&afternoon_id));
}

/// Parliament's listings for one joint sitting: each House lists its own
/// copy of the PDF, and each copy's cover says joint.
struct JointListings {
    date: NaiveDate,
    marker: Uuid,
}

impl JointListings {
    fn pdf_url(&self, house: House) -> String {
        format!(
            "https://www.parliament.go.ke/sites/default/files/test/{}-senate-{}.pdf",
            self.marker,
            house == House::Senate
        )
    }
}

#[async_trait::async_trait]
impl msingi::source::HansardPdfSource for JointListings {
    async fn hansard_pdfs(
        &self,
        house: House,
        parliament: &str,
    ) -> Result<msingi::parliament::types::ParliamentHansardCrawl, msingi::source::SourceError>
    {
        Ok(msingi::parliament::types::ParliamentHansardCrawl {
            listings: vec![msingi::parliament::types::ParliamentHansardListing {
                house,
                parliament: parliament.to_owned(),
                date: self.date,
                session_type: Some("Afternoon Sitting".to_owned()),
                pdf_url: self.pdf_url(house),
                file_name: "Joint Sitting".to_owned(),
                youtube_url: None,
            }],
            skipped: Vec::new(),
        })
    }

    async fn pdf_cover(
        &self,
        _pdf_url: &str,
    ) -> Result<msingi::hansard_pdf::HansardPdfCover, msingi::source::SourceError> {
        unreachable!("adding sittings reads the whole transcript")
    }
}

#[async_trait::async_trait]
impl msingi::source::TranscriptSource for JointListings {
    async fn transcript(&self, url: &str) -> Result<HansardSitting, msingi::source::SourceError> {
        Ok(HansardSitting {
            house: House::Joint,
            date: self.date,
            url: url.to_owned(),
            session_type: "Afternoon Sitting".to_owned(),
            sections: Vec::new(),
            source: DataSource::Parliament,
            day_of_week: None,
            start_time: None,
            end_time: None,
            parliament_number: None,
            session_number: None,
            speaker_in_chair: None,
            summary: None,
            sentiment: None,
            pdf_url: Some(url.to_owned()),
        })
    }
}

/// A joint sitting only Parliament lists is added once, as a joint sitting,
/// though both Houses list it and neither listing's House is the PDF's.
#[tokio::test]
#[ignore = "requires the explicitly configured local integration database"]
async fn a_joint_sitting_listed_by_both_houses_is_added_once() {
    let database_url = std::env::var("MSINGI_TEST_DATABASE_URL")
        .expect("MSINGI_TEST_DATABASE_URL must be explicitly set");
    assert_eq!(database_url, LOCAL_TEST_DATABASE_URL);

    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .unwrap();
    let mut test_lock = pool.acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(734821950)")
        .execute(&mut *test_lock)
        .await
        .unwrap();
    let store = PostgresStore::from_pool(pool.clone());
    store.migrate().await.unwrap();

    let marker = Uuid::new_v4();
    let parliament = format!("test-parliament-sources-{marker}");
    // A day no other test holds a sitting on.
    let date = NaiveDate::from_ymd_opt(1900, 1, 1).unwrap()
        + chrono::Days::new((marker.as_u128() % 20_000) as u64);
    let listings = JointListings { date, marker };
    let pipeline =
        msingi_ingest::IngestPipeline::new(msingi::MzalendoHansardScraper::new().unwrap(), store);

    let stats = pipeline
        .add_parliament_sittings(&listings, &parliament, Some(date), Some(date))
        .await
        .unwrap();
    assert_eq!((stats.added, stats.held_day, stats.failed), (1, 1, 0));

    let (joint, other): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE house = 'Joint Sitting'),
                count(*) FILTER (WHERE house <> 'Joint Sitting')
         FROM sittings WHERE date = $1",
    )
    .persistent(false)
    .bind(date)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((joint, other), (1, 0));

    sqlx::query("DELETE FROM sittings WHERE date = $1")
        .persistent(false)
        .bind(date)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("SELECT pg_advisory_unlock(734821950)")
        .execute(&mut *test_lock)
        .await
        .unwrap();
}

/// Folding a copy of a sitting keeps everything the copy had that the
/// survivor lacks, and relabelling reaches the stored transcript (#202).
#[tokio::test]
#[ignore = "requires the explicitly configured local integration database"]
async fn a_folded_copy_hands_over_its_sources_captions_and_timestamps() {
    use msingi_ingest::sessions::{SessionFold, SessionRelabel, SessionRepairPlan};

    let database_url = std::env::var("MSINGI_TEST_DATABASE_URL")
        .expect("MSINGI_TEST_DATABASE_URL must be explicitly set");
    assert_eq!(database_url, LOCAL_TEST_DATABASE_URL);

    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .unwrap();
    let mut test_lock = pool.acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(734821950)")
        .execute(&mut *test_lock)
        .await
        .unwrap();
    let store = PostgresStore::from_pool(pool.clone());
    store.migrate().await.unwrap();

    let marker = Uuid::new_v4();
    let parliament = format!("test-parliament-sources-{marker}");
    let document = 900_000_000 + (marker.as_u128() % 99_000_000) as u64;
    let survivor = store
        .reconcile_sitting(
            &sitting(document, "Afternoon Sitting"),
            &parliament,
            &[],
            &[],
            &[],
        )
        .await
        .unwrap()
        .sitting_id;
    let copy = store
        .reconcile_sitting(
            &sitting(document + 1, "Afternoon Sitting"),
            &parliament,
            &[],
            &[],
            &[],
        )
        .await
        .unwrap()
        .sitting_id;
    assert_ne!(survivor, copy);
    sqlx::query(
        "UPDATE sittings SET youtube_url = 'https://www.youtube.com/watch?v=x' WHERE id = $1",
    )
    .persistent(false)
    .bind(copy)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO sitting_captions (sitting_id, segments) VALUES ($1, '[]'::jsonb)")
        .persistent(false)
        .bind(copy)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO sitting_section_timestamps (sitting_id, section_type, start_ms)
         VALUES ($1, 'PRAYERS', 0)",
    )
    .persistent(false)
    .bind(copy)
    .execute(&pool)
    .await
    .unwrap();

    let date = NaiveDate::from_ymd_opt(1999, 12, 1).unwrap();
    let plan = SessionRepairPlan {
        relabels: vec![SessionRelabel {
            id: survivor,
            house: "Senate".to_owned(),
            date,
            from: "Afternoon Sitting".to_owned(),
            to: "Morning Sitting".to_owned(),
        }],
        folds: vec![SessionFold {
            house: "Senate".to_owned(),
            date,
            session_type: "Morning Sitting".to_owned(),
            survivor,
            duplicates: vec![copy],
        }],
        ..Default::default()
    };
    store.apply_session_repairs(&plan).await.unwrap();

    let (session, raw_session, video): (String, String, Option<String>) = sqlx::query_as(
        "SELECT session_type, raw_json->>'session_type', youtube_url FROM sittings WHERE id = $1",
    )
    .persistent(false)
    .bind(survivor)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(session, "Morning Sitting");
    assert_eq!(raw_session, "Morning Sitting");
    assert_eq!(video.as_deref(), Some("https://www.youtube.com/watch?v=x"));
    let (copies, sources, captions, timestamps): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM sittings WHERE id = $2),
                (SELECT count(*) FROM sitting_sources WHERE sitting_id = $1),
                (SELECT count(*) FROM sitting_captions WHERE sitting_id = $1),
                (SELECT count(*) FROM sitting_section_timestamps WHERE sitting_id = $1)",
    )
    .persistent(false)
    .bind(survivor)
    .bind(copy)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((copies, sources, captions, timestamps), (0, 2, 1, 1));

    sqlx::query("DELETE FROM sittings WHERE id = $1")
        .persistent(false)
        .bind(survivor)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("SELECT pg_advisory_unlock(734821950)")
        .execute(&mut *test_lock)
        .await
        .unwrap();
}

/// One day on Parliament's Senate listing: an afternoon PDF whose transcript
/// says the House met at 2.30 p.m., and a second "afternoon" PDF whose
/// transcript gives no start time.
struct SessionListings {
    date: NaiveDate,
    marker: Uuid,
}

impl SessionListings {
    fn pdf_url(&self, n: u8) -> String {
        format!(
            "https://www.parliament.go.ke/sites/default/files/test/{}-session-{n}.pdf",
            self.marker
        )
    }
}

#[async_trait::async_trait]
impl msingi::source::HansardPdfSource for SessionListings {
    async fn hansard_pdfs(
        &self,
        house: House,
        parliament: &str,
    ) -> Result<msingi::parliament::types::ParliamentHansardCrawl, msingi::source::SourceError>
    {
        let listing = |n| msingi::parliament::types::ParliamentHansardListing {
            house,
            parliament: parliament.to_owned(),
            date: self.date,
            session_type: Some("Afternoon Sitting".to_owned()),
            pdf_url: self.pdf_url(n),
            file_name: format!("Afternoon {n}"),
            youtube_url: None,
        };
        Ok(msingi::parliament::types::ParliamentHansardCrawl {
            listings: if house == House::Senate {
                vec![listing(1), listing(2)]
            } else {
                Vec::new()
            },
            skipped: Vec::new(),
        })
    }

    async fn pdf_cover(
        &self,
        _pdf_url: &str,
    ) -> Result<msingi::hansard_pdf::HansardPdfCover, msingi::source::SourceError> {
        unreachable!("adding sittings reads the whole transcript")
    }
}

#[async_trait::async_trait]
impl msingi::source::TranscriptSource for SessionListings {
    async fn transcript(&self, url: &str) -> Result<HansardSitting, msingi::source::SourceError> {
        let timed = url == self.pdf_url(1);
        Ok(HansardSitting {
            house: House::Senate,
            date: self.date,
            url: url.to_owned(),
            session_type: if timed {
                "Afternoon Sitting"
            } else {
                "Sitting"
            }
            .to_owned(),
            source: DataSource::Parliament,
            day_of_week: None,
            start_time: timed.then(|| chrono::NaiveTime::from_hms_opt(14, 30, 0).unwrap()),
            pdf_url: Some(url.to_owned()),
            ..sitting(0, "")
        })
    }
}

/// A day we hold only the morning of gets its afternoon from Parliament,
/// when the PDF's own start time says afternoon; a PDF with no start time is
/// left alone (#202).
#[tokio::test]
#[ignore = "requires the explicitly configured local integration database"]
async fn a_held_day_gets_the_session_it_lacks_from_parliament() {
    let database_url = std::env::var("MSINGI_TEST_DATABASE_URL")
        .expect("MSINGI_TEST_DATABASE_URL must be explicitly set");
    assert_eq!(database_url, LOCAL_TEST_DATABASE_URL);

    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .unwrap();
    let mut test_lock = pool.acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(734821950)")
        .execute(&mut *test_lock)
        .await
        .unwrap();
    let store = PostgresStore::from_pool(pool.clone());
    store.migrate().await.unwrap();

    let marker = Uuid::new_v4();
    let parliament = format!("test-parliament-sources-{marker}");
    let date = NaiveDate::from_ymd_opt(1900, 1, 1).unwrap()
        + chrono::Days::new((marker.as_u128() % 20_000) as u64);
    let document = 800_000_000 + (marker.as_u128() % 99_000_000) as u64;
    let morning = HansardSitting {
        date,
        start_time: chrono::NaiveTime::from_hms_opt(9, 30, 0),
        ..sitting(document, "Morning Sitting")
    };
    store
        .reconcile_sitting(&morning, &parliament, &[], &[], &[])
        .await
        .unwrap();

    let listings = SessionListings { date, marker };
    let pipeline =
        msingi_ingest::IngestPipeline::new(msingi::MzalendoHansardScraper::new().unwrap(), store);
    let stats = pipeline
        .add_parliament_sittings(&listings, &parliament, Some(date), Some(date))
        .await
        .unwrap();
    assert_eq!((stats.added, stats.held_day, stats.failed), (1, 1, 0));

    let sessions: Vec<String> = sqlx::query_scalar(
        "SELECT session_type FROM sittings WHERE date = $1 ORDER BY session_type",
    )
    .persistent(false)
    .bind(date)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(sessions, ["Afternoon Sitting", "Morning Sitting"]);

    sqlx::query("DELETE FROM sittings WHERE date = $1")
        .persistent(false)
        .bind(date)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("SELECT pg_advisory_unlock(734821950)")
        .execute(&mut *test_lock)
        .await
        .unwrap();
}
