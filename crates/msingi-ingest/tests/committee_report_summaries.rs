//! Committee report summaries against a real database (#223): only active
//! reports about a bill are pending, a stored summary takes a report out, and
//! a skipped report waits 30 days before it is tried again.

use msingi_ingest::{DataStore, PostgresStore};
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

const LOCAL_TEST_DATABASE_URL: &str = "postgres://msingi:msingi@localhost:5432/msingi";

async fn connect() -> (
    sqlx::PgPool,
    sqlx::pool::PoolConnection<sqlx::Postgres>,
    PostgresStore,
) {
    let database_url = std::env::var("MSINGI_TEST_DATABASE_URL")
        .expect("MSINGI_TEST_DATABASE_URL must be explicitly set");
    assert_eq!(database_url, LOCAL_TEST_DATABASE_URL);
    let pool = PgPoolOptions::new()
        .max_connections(3)
        .connect(&database_url)
        .await
        .unwrap();
    let mut lock = pool.acquire().await.unwrap();
    // The same lock as the other bill tests: they change bills too.
    sqlx::query("SELECT pg_advisory_lock(734821950)")
        .execute(&mut *lock)
        .await
        .unwrap();
    let store = PostgresStore::from_pool(pool.clone());
    store.migrate().await.unwrap();
    cleanup(&pool, "Reportsum").await;
    (pool, lock, store)
}

async fn cleanup(pool: &sqlx::PgPool, marker: &str) {
    let pattern = format!("%{marker}%");
    for table in ["committees", "bills"] {
        sqlx::query(&format!("DELETE FROM {table} WHERE name ILIKE $1"))
            .bind(&pattern)
            .execute(pool)
            .await
            .unwrap();
    }
}

async fn pending_ids(store: &PostgresStore) -> Vec<Uuid> {
    store
        .pending_report_summaries(100_000)
        .await
        .unwrap()
        .into_iter()
        .map(|p| p.report_id)
        .collect()
}

#[tokio::test]
#[ignore = "requires the explicitly configured local integration database"]
async fn a_report_is_pending_until_summarised_or_skipped() {
    let (pool, _lock, store) = connect().await;
    let marker = format!("Reportsum{}", &Uuid::new_v4().simple().to_string()[..8]);

    let bill: Uuid = sqlx::query_scalar(
        r#"
        INSERT INTO bills (id, name, year, house, updated_at)
        VALUES (uuid_generate_v4(), $1, 2099, 'National Assembly', now())
        RETURNING id
        "#,
    )
    .bind(format!("{marker} Bill, 2099"))
    .fetch_one(&pool)
    .await
    .unwrap();
    let committee: Uuid = sqlx::query_scalar(
        r#"
        INSERT INTO committees (house, parliament, name, url, external_key)
        VALUES ('National Assembly', '13th-parliament', $1, 'https://example.org/c', $1)
        RETURNING id
        "#,
    )
    .bind(format!("{marker} Committee"))
    .fetch_one(&pool)
    .await
    .unwrap();

    // About the bill (twice), about nothing, and an inactive one.
    let mut reports = Vec::new();
    for (about, active, month) in [
        (Some(bill), true, "2099-05-01"),
        (Some(bill), true, "2099-07-01"),
        (None, true, "2099-06-01"),
        (Some(bill), false, "2099-06-01"),
    ] {
        let id: Uuid = sqlx::query_scalar(
            r#"
            INSERT INTO committee_reports (committee_id, title, url, uploaded_month, bill_id, active)
            VALUES ($1, $2, $3, $4::date, $5, $6)
            RETURNING id
            "#,
        )
        .bind(committee)
        .bind(format!("Report on the {marker} Bill"))
        .bind(format!("https://example.org/{}", Uuid::new_v4()))
        .bind(month)
        .bind(about)
        .bind(active)
        .fetch_one(&pool)
        .await
        .unwrap();
        reports.push(id);
    }

    let pending = store.pending_report_summaries(100_000).await.unwrap();
    let ours: Vec<_> = pending
        .iter()
        .filter(|p| reports.contains(&p.report_id))
        .collect();
    // Only the two active reports about the bill, newest first.
    assert_eq!(
        ours.iter().map(|p| p.report_id).collect::<Vec<_>>(),
        vec![reports[1], reports[0]]
    );
    assert_eq!(ours[0].bill, format!("{marker} Bill, 2099"));
    assert_eq!(ours[0].committee, format!("{marker} Committee"));
    assert_eq!(ours[0].house.as_deref(), Some("National Assembly"));

    // A summary takes the newer one out; a skip takes the older one out.
    store
        .store_report_summary(
            reports[1],
            "The committee recommends...",
            "test-model",
            "text",
        )
        .await
        .unwrap();
    store
        .skip_report_summary(reports[0], "unreadable")
        .await
        .unwrap();
    let now_pending = pending_ids(&store).await;
    assert!(!now_pending.contains(&reports[1]));
    assert!(!now_pending.contains(&reports[0]));

    let (summary, model, hash, reason): (Option<String>, Option<String>, Option<String>, Option<String>) =
        sqlx::query_as(
            "SELECT summary, summary_model, summary_input_hash, summary_skip_reason FROM committee_reports WHERE id = $1",
        )
        .bind(reports[1])
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(summary.as_deref(), Some("The committee recommends..."));
    assert_eq!(model.as_deref(), Some("test-model"));
    assert_eq!(hash.as_deref(), Some("1cb251ec0d568de6a929b520c4aed8d1"));
    assert_eq!(reason, None);

    // After 30 days the skipped report is tried again.
    sqlx::query(
        "UPDATE committee_reports SET summary_checked_at = now() - interval '31 days' WHERE id = $1",
    )
    .bind(reports[0])
    .execute(&pool)
    .await
    .unwrap();
    assert!(pending_ids(&store).await.contains(&reports[0]));

    cleanup(&pool, &marker).await;
}
