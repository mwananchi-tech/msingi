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

/// A speaker first seen in both Houses has no context, and once its sittings
/// are all joint sittings 0019 gives it one. When ingest already wrote the
/// same name with that context, 0019 must leave the old row alone rather than
/// fail every start on the unique key (#187).
#[tokio::test]
#[ignore = "requires the explicitly configured local integration database"]
async fn speaker_context_migration_skips_a_context_already_held() {
    let database_url = std::env::var("MSINGI_TEST_DATABASE_URL")
        .expect("MSINGI_TEST_DATABASE_URL must be explicitly set");
    assert_eq!(database_url, LOCAL_TEST_DATABASE_URL);

    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .unwrap();

    // Everything below rolls back, leaving the database as it was.
    let mut tx = pool.begin().await.unwrap();
    let marker = uuid::Uuid::new_v4();
    let name = format!("The Speaker of the Senate (Hon. Test {marker})");
    let sitting_id: uuid::Uuid = sqlx::query_scalar(
        r#"
        INSERT INTO sittings (url, house, date, session_type, source, raw_json, parliament)
        VALUES ($1, 'Joint Sitting', '2099-01-01', 'Afternoon Sitting', 'parliament', '{}',
                '13th-parliament')
        RETURNING id
        "#,
    )
    .bind(format!("https://example.test/joint/{marker}"))
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let old_row: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO speakers (name, url, house, parliament) VALUES ($1, NULL, NULL, NULL) RETURNING id",
    )
    .bind(&name)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO speakers (name, url, house, parliament) VALUES ($1, NULL, 'Joint Sitting', '13th-parliament')",
    )
    .bind(&name)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO sitting_speakers (sitting_id, speaker_id, speech_count) VALUES ($1, $2, 1)",
    )
    .bind(sitting_id)
    .bind(old_row)
    .execute(&mut *tx)
    .await
    .unwrap();

    sqlx::raw_sql(include_str!("../migrations/0019_speaker_context.sql"))
        .execute(&mut *tx)
        .await
        .expect("0019 must not collide with a context already held");

    let context: (Option<String>, Option<String>) =
        sqlx::query_as("SELECT house, parliament FROM speakers WHERE id = $1")
            .bind(old_row)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!(context, (None, None));
    tx.rollback().await.unwrap();
}
