//! Committee reports linked to bills against a real database (#221): a
//! report is linked to the bill its title names, relinking changes nothing,
//! and a bill merge carries the link to the surviving bill.

use msingi_ingest::bill_name::{BillMerge, BillNamePlan};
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
    cleanup(&pool, "Reportbill").await;
    (pool, lock, store)
}

async fn cleanup(pool: &sqlx::PgPool, marker: &str) {
    let pattern = format!("%{marker}%");
    sqlx::query("DELETE FROM committees WHERE name ILIKE $1")
        .bind(&pattern)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM bills WHERE name ILIKE $1")
        .bind(&pattern)
        .execute(pool)
        .await
        .unwrap();
}

async fn insert_bill(pool: &sqlx::PgPool, name: &str, number: Option<&str>, year: i32) -> Uuid {
    sqlx::query_scalar(
        r#"
        INSERT INTO bills (id, name, bill_number, year, house, updated_at)
        VALUES (uuid_generate_v4(), $1, $2, $3, 'National Assembly', now())
        RETURNING id
        "#,
    )
    .bind(name)
    .bind(number)
    .bind(year)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn report_bill(pool: &sqlx::PgPool, report: Uuid) -> Option<Uuid> {
    sqlx::query_scalar("SELECT bill_id FROM committee_reports WHERE id = $1")
        .bind(report)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires the explicitly configured local integration database"]
async fn a_report_is_linked_to_its_bill_and_follows_it_through_a_merge() {
    let (pool, _lock, store) = connect().await;
    let marker = format!("Reportbill{}", &Uuid::new_v4().simple().to_string()[..8]);

    // Two bills of one name in different years, and a copy of the newer.
    let older = insert_bill(
        &pool,
        &format!("{marker} Bill, 2098"),
        Some("National Assembly Bill No. 7 of 2098"),
        2098,
    )
    .await;
    let newer = insert_bill(
        &pool,
        &format!("{marker} Bill, 2099"),
        Some("National Assembly Bill No. 9 of 2099"),
        2099,
    )
    .await;
    let copy = insert_bill(&pool, &format!("{marker} (Copy) Bill"), None, 2099).await;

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
    let mut reports = Vec::new();
    for (title, uploaded) in [
        (
            format!("Report on the {marker} Bill (National Assembly Bill No. 9 of 2099)"),
            "2099-05-01",
        ),
        (format!("Report on the {marker} Bill, 2098"), "2098-05-01"),
        (
            format!("Report on the Inquiry into {marker} Roads"),
            "2099-05-01",
        ),
    ] {
        let id: Uuid = sqlx::query_scalar(
            r#"
            INSERT INTO committee_reports (committee_id, title, url, uploaded_month)
            VALUES ($1, $2, $3, $4::date)
            RETURNING id
            "#,
        )
        .bind(committee)
        .bind(&title)
        .bind(format!("https://example.org/{}", Uuid::new_v4()))
        .bind(uploaded)
        .fetch_one(&pool)
        .await
        .unwrap();
        reports.push(id);
    }

    let links = store.link_committee_reports(false).await.unwrap();
    assert!(links.changed >= 2, "{links}");
    assert_eq!(report_bill(&pool, reports[0]).await, Some(newer));
    assert_eq!(report_bill(&pool, reports[1]).await, Some(older));
    assert_eq!(report_bill(&pool, reports[2]).await, None);

    // Nothing to change the second time.
    let again = store.link_committee_reports(true).await.unwrap();
    assert_eq!(again.changed, 0, "{again}");

    // The newer bill is folded into the copy: its report follows.
    let plan = BillNamePlan {
        merges: vec![BillMerge {
            duplicate: newer,
            survivor: copy,
        }],
        ..Default::default()
    };
    store.apply_bill_names(&plan, &[]).await.unwrap();
    assert_eq!(report_bill(&pool, reports[0]).await, Some(copy));

    cleanup(&pool, &marker).await;
}
