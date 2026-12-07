//! `migrate` runs the script once per change and never twice at once (#171).

use msingi_ingest::{DataStore, PostgresStore};
use sqlx::postgres::PgPoolOptions;

const LOCAL_TEST_DATABASE_URL: &str = "postgres://msingi:msingi@localhost:5432/msingi";

#[tokio::test]
#[ignore = "requires the explicitly configured local integration database"]
async fn migrate_records_the_script_and_concurrent_starts_both_succeed() {
    let database_url = std::env::var("MSINGI_TEST_DATABASE_URL")
        .expect("MSINGI_TEST_DATABASE_URL must be explicitly set");
    assert_eq!(database_url, LOCAL_TEST_DATABASE_URL);

    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&database_url)
        .await
        .unwrap();
    let store = PostgresStore::from_pool(pool.clone());

    // Forget the record, so the next start runs the script under the lock.
    sqlx::query("DROP TABLE IF EXISTS msingi_migrations")
        .execute(&pool)
        .await
        .unwrap();

    // Two starts at once: one migrates, the other waits for the lock and
    // then finds the script recorded.
    let (first, second) = tokio::join!(store.migrate(), store.migrate());
    first.unwrap();
    second.unwrap();

    let (rows, applied_at): (i64, chrono::DateTime<chrono::Utc>) =
        sqlx::query_as("SELECT count(*), max(applied_at) FROM msingi_migrations")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(rows, 1);

    // A later start with the same script only reads the record.
    store.migrate().await.unwrap();
    let after: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT applied_at FROM msingi_migrations WHERE id = 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(after, applied_at, "an unchanged script must not run again");
}
