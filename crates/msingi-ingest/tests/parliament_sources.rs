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
