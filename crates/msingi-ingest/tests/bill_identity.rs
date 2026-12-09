//! Bill identity against a real database (#213): one title with two printed
//! numbers is two bills, a bill's sponsor is its mover and links to that
//! speaker's member, and `fix-bills` repairs a page that held two bills and
//! then finds nothing more to do.

use msingi_ingest::bill_identity::BillKey;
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
    sqlx::query("SELECT pg_advisory_lock(734821950)")
        .execute(&mut *lock)
        .await
        .unwrap();
    let store = PostgresStore::from_pool(pool.clone());
    store.migrate().await.unwrap();
    // Whatever an earlier run left behind when it failed.
    for prefix in ["Billident", "Billfix", "Billswap"] {
        cleanup(&pool, prefix).await;
    }
    (pool, lock, store)
}

fn contribution(speaker: &str, content: &str) -> msingi::Contribution {
    msingi::Contribution {
        speaker_name: speaker.into(),
        speaker_role: None,
        speaker_url: None,
        content: content.into(),
        procedural_notes: vec![],
    }
}

fn sitting(
    marker: &str,
    house: msingi::House,
    date: (i32, u32, u32),
    title: &str,
    contributions: Vec<msingi::Contribution>,
) -> msingi::HansardSitting {
    let date = chrono::NaiveDate::from_ymd_opt(date.0, date.1, date.2).unwrap();
    msingi::HansardSitting {
        house,
        date,
        url: format!(
            "https://mzalendo.com/democracy-tools/hansard/bill-identity-{marker}-{date}-{house}"
        ),
        session_type: "Integration Test".into(),
        sections: vec![msingi::HansardSection {
            section_type: "BILLS".into(),
            subsections: vec![msingi::HansardSubsection {
                title: title.into(),
                contributions,
            }],
            contributions: vec![],
        }],
        source: msingi::DataSource::MzalendoCurrent,
        day_of_week: None,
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

async fn reconcile(store: &PostgresStore, sitting: &msingi::HansardSitting) -> Uuid {
    let speakers = msingi_ingest::extract::extract_speakers(sitting);
    let bills = msingi_ingest::extract::extract_bills(sitting);
    let topics = msingi_ingest::extract::extract_topics(sitting);
    store
        .reconcile_sitting(sitting, "13th-parliament", &speakers, &bills, &topics)
        .await
        .unwrap()
        .sitting_id
}

/// (bill id, name, bill_key, sponsor, sponsor_id) of the test's bills.
async fn bills(
    pool: &sqlx::PgPool,
    marker: &str,
) -> Vec<(Uuid, String, Option<String>, Option<String>, Option<Uuid>)> {
    sqlx::query_as(
        "SELECT id, name, bill_key, sponsor, sponsor_id FROM bills WHERE name ILIKE $1 ORDER BY bill_key NULLS LAST, name",
    )
    .bind(format!("%{marker}%"))
    .fetch_all(pool)
    .await
    .unwrap()
}

/// The bill each of the test's active debates is on, by sitting.
async fn debate_bill(pool: &sqlx::PgPool, sitting_id: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT bill_id FROM bill_mentions WHERE sitting_id = $1 AND active")
        .bind(sitting_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn cleanup(pool: &sqlx::PgPool, marker: &str) {
    let pattern = format!("%{marker}%");
    sqlx::query("DELETE FROM sittings WHERE url ILIKE $1")
        .bind(&pattern)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM bills WHERE name ILIKE $1")
        .bind(&pattern)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM speakers WHERE name ILIKE $1")
        .bind(&pattern)
        .execute(pool)
        .await
        .unwrap();
}

/// The Health (Amendment) Bill case: a Senate bill and a National Assembly
/// bill of one title, each with its own mover.
fn two_bills_of_one_title(marker: &str) -> [msingi::HansardSitting; 3] {
    let title = format!("THE {marker} (AMENDMENT) BILL");
    [
        sitting(
            marker,
            msingi::House::Senate,
            (2099, 3, 1),
            &format!("{title} (SENATE BILLS NO.12 OF 2099)"),
            vec![contribution(
                &format!("Sen. Alpha {marker}"),
                "Mr. Speaker, Sir, I beg to move that the Bill be now read a Second Time.",
            )],
        ),
        sitting(
            marker,
            msingi::House::NationalAssembly,
            (2099, 4, 1),
            &format!("{title} (National Assembly Bill No. 56 of 2099)"),
            vec![
                contribution(
                    "The Temporary Speaker (Hon. Farah Maalim)",
                    "Hon. Members, I beg to move that the House do resume.",
                ),
                contribution(
                    &format!("Hon. Beta {marker} (Somewhere, UDA)"),
                    "Hon. Temporary Speaker, I beg to move that the Bill be now read a Second Time.",
                ),
            ],
        ),
        // No number: the bill of this name debated nearest, in the
        // National Assembly a day earlier.
        sitting(
            marker,
            msingi::House::NationalAssembly,
            (2099, 4, 2),
            &title,
            vec![contribution(
                &format!("Hon. Gamma {marker}"),
                "I support the Bill.",
            )],
        ),
    ]
}

#[tokio::test]
#[ignore = "requires the explicitly configured local integration database"]
async fn one_title_with_two_numbers_is_two_bills_each_sponsored_by_its_mover() {
    let (pool, _lock, store) = connect().await;
    let marker = format!("Billident{}", &Uuid::new_v4().simple().to_string()[..8]);
    let sittings = two_bills_of_one_title(&marker);
    let mut ids = Vec::new();
    for sitting in &sittings {
        ids.push(reconcile(&store, sitting).await);
    }

    let held = bills(&pool, &marker).await;
    assert_eq!(held.len(), 2, "{held:?}");
    let (na, senate) = (&held[0], &held[1]);
    assert_eq!(na.2.as_deref(), Some("na-56-2099"));
    assert_eq!(senate.2.as_deref(), Some("senate-12-2099"));
    assert_ne!(na.1, senate.1, "each bill has its own name");
    // The chair who moved that the House resume is not the sponsor.
    assert_eq!(
        na.3.as_deref(),
        Some(format!("Hon. Beta {marker} (Somewhere, UDA)").as_str())
    );
    assert_eq!(
        senate.3.as_deref(),
        Some(format!("Sen. Alpha {marker}").as_str())
    );
    assert_eq!(debate_bill(&pool, ids[0]).await, senate.0);
    assert_eq!(debate_bill(&pool, ids[1]).await, na.0);
    assert_eq!(debate_bill(&pool, ids[2]).await, na.0);

    // Writing the sittings again changes nothing.
    for sitting in &sittings {
        reconcile(&store, sitting).await;
    }
    assert_eq!(bills(&pool, &marker).await, held);

    // The sponsor's member is the mover's speaker's member, whatever any
    // name matching would say.
    let member: Option<Uuid> = sqlx::query_scalar("SELECT id FROM members LIMIT 1")
        .fetch_optional(&pool)
        .await
        .unwrap();
    if let Some(member) = member {
        sqlx::query("UPDATE speakers SET member_id = $1 WHERE name = $2")
            .bind(member)
            .bind(format!("Hon. Beta {marker} (Somewhere, UDA)"))
            .execute(&pool)
            .await
            .unwrap();
        store.link_bill_sponsors_to_members().await.unwrap();
        let held = bills(&pool, &marker).await;
        assert_eq!(held[0].4, Some(member));
        assert_eq!(held[1].4, None);
    }

    cleanup(&pool, &marker).await;
}

#[tokio::test]
#[ignore = "requires the explicitly configured local integration database"]
async fn fix_bills_splits_a_page_that_held_two_bills_and_then_finds_nothing_to_do() {
    let (pool, _lock, store) = connect().await;
    // Bring the rest of the database to the repaired state first, so this
    // test only sees its own bills change.
    store.fix_bills(false).await.unwrap();

    let marker = format!("Billfix{}", &Uuid::new_v4().simple().to_string()[..8]);
    let sittings = two_bills_of_one_title(&marker);
    let mut ids = Vec::new();
    for sitting in &sittings {
        ids.push(reconcile(&store, sitting).await);
    }
    let held = bills(&pool, &marker).await;
    let (na, senate) = (held[0].0, held[1].0);

    // What storing bills by name did: everything on one page, the number
    // and sponsor of whichever debate came last, and a member matched by
    // name to someone else.
    let other_member: Option<Uuid> = sqlx::query_scalar("SELECT id FROM members LIMIT 1")
        .fetch_optional(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE bill_mentions SET bill_id = $1, mover_id = NULL WHERE bill_id = $2")
        .bind(senate)
        .bind(na)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE bill_mentions SET mover_id = NULL WHERE bill_id = $1")
        .bind(senate)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM bills WHERE id = $1")
        .bind(na)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE bills SET sponsor = $2, sponsor_id = $3, house = 'National Assembly', summary = 'A journey of two bills.' WHERE id = $1",
    )
    .bind(senate)
    .bind(format!("Hon. Beta {marker} (Somewhere, UDA)"))
    .bind(other_member)
    .execute(&pool)
    .await
    .unwrap();

    let report = store.fix_bills(true).await.unwrap();
    assert!(!report.is_clean(), "{report}");
    assert!(report.applied.is_none());

    let report = store.fix_bills(false).await.unwrap();
    let applied = report.applied.expect("applied");
    assert_eq!(applied.created, 1, "{report}");
    assert_eq!(applied.moved, 2, "{report}");

    let held = bills(&pool, &marker).await;
    assert_eq!(held.len(), 2, "{held:?}");
    assert_eq!(held[0].2.as_deref(), Some("na-56-2099"));
    assert_eq!(held[1].2.as_deref(), Some("senate-12-2099"));
    // The page keeps its id and its Senate bill; the National Assembly
    // bill's debates have their own page again.
    assert_eq!(held[1].0, senate);
    assert_eq!(debate_bill(&pool, ids[0]).await, senate);
    assert_eq!(debate_bill(&pool, ids[1]).await, held[0].0);
    assert_eq!(debate_bill(&pool, ids[2]).await, held[0].0);
    // Sponsors come from the movers again, and the stray member link is gone.
    assert_eq!(
        held[0].3.as_deref(),
        Some(format!("Hon. Beta {marker} (Somewhere, UDA)").as_str())
    );
    assert_eq!(
        held[1].3.as_deref(),
        Some(format!("Sen. Alpha {marker}").as_str())
    );
    assert_eq!(held[1].4, None);
    // The page's House is its number's again.
    let house: String = sqlx::query_scalar("SELECT house FROM bills WHERE id = $1")
        .bind(senate)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(house, "Senate");
    // The journey written over both bills is marked for rewriting.
    let stale: bool =
        sqlx::query_scalar("SELECT summary_stale_at IS NOT NULL FROM bills WHERE id = $1")
            .bind(senate)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(stale);

    let again = store.fix_bills(false).await.unwrap();
    assert!(again.is_clean(), "{again}");
    assert_eq!(
        again.applied.map(|counts| (counts.movers, counts.sponsors)),
        Some((0, 0))
    );

    cleanup(&pool, &marker).await;
}

#[tokio::test]
#[ignore = "requires the explicitly configured local integration database"]
async fn fix_bills_swaps_back_debates_two_bills_had_swapped() {
    let (pool, _lock, store) = connect().await;
    store.fix_bills(false).await.unwrap();

    let marker = format!("Billswap{}", &Uuid::new_v4().simple().to_string()[..8]);
    let title = format!("THE {marker} (AMENDMENT) BILL");
    // One sitting debates both bills, at the same (unknown) stage.
    let mut both = sitting(
        &marker,
        msingi::House::Senate,
        (2099, 5, 1),
        &format!("{title} (SENATE BILLS NO.12 OF 2099)"),
        vec![contribution(&format!("Sen. Alpha {marker}"), "I support.")],
    );
    both.sections[0]
        .subsections
        .push(msingi::HansardSubsection {
            title: format!("{title} (National Assembly Bill No. 56 of 2099)"),
            contributions: vec![contribution(&format!("Sen. Beta {marker}"), "I support.")],
        });
    let sitting_id = reconcile(&store, &both).await;
    // Each bill has debates of its own, so each page keeps its bill and only
    // the shared sitting's debates have to change places.
    for (day, number, house) in [
        (2, "SENATE BILLS NO.12 OF 2099", msingi::House::Senate),
        (3, "SENATE BILLS NO.12 OF 2099", msingi::House::Senate),
        (
            4,
            "National Assembly Bill No. 56 of 2099",
            msingi::House::NationalAssembly,
        ),
        (
            5,
            "National Assembly Bill No. 56 of 2099",
            msingi::House::NationalAssembly,
        ),
    ] {
        let own = sitting(
            &marker,
            house,
            (2099, 5, day),
            &format!("{title} ({number})"),
            vec![contribution(&format!("Hon. Delta {marker}"), "I support.")],
        );
        reconcile(&store, &own).await;
    }
    let held = bills(&pool, &marker).await;
    assert_eq!(held.len(), 2, "{held:?}");
    let (na, senate) = (held[0].0, held[1].0);

    // Swap the two debates' bills (through a placeholder stage, as the
    // unique key allows nothing else).
    sqlx::query(
        r#"
        UPDATE bill_mentions SET
            bill_id = CASE WHEN bill_id = $1 THEN $2 ELSE $1 END,
            stage = 'swapping ' || id::text
        WHERE sitting_id = $3
        "#,
    )
    .bind(na)
    .bind(senate)
    .bind(sitting_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE bill_mentions SET stage = NULL WHERE sitting_id = $1")
        .bind(sitting_id)
        .execute(&pool)
        .await
        .unwrap();

    let report = store.fix_bills(false).await.unwrap();
    assert_eq!(
        report.applied.map(|counts| counts.moved),
        Some(2),
        "{report}"
    );
    let placed: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT bill_id, section_title FROM bill_mentions WHERE sitting_id = $1 AND active ORDER BY section_title",
    )
    .bind(sitting_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(placed.len(), 2);
    for (bill, title) in &placed {
        let expected = if title.contains("SENATE") { senate } else { na };
        assert_eq!(*bill, expected, "{title}");
    }
    assert!(store.fix_bills(false).await.unwrap().is_clean());

    cleanup(&pool, &marker).await;
}

#[tokio::test]
#[ignore = "requires the explicitly configured local integration database"]
async fn a_folded_copy_never_brings_its_own_sponsor() {
    let (pool, _lock, store) = connect().await;
    store.fix_bills(false).await.unwrap();

    let marker = format!("Billident{}", &Uuid::new_v4().simple().to_string()[..8]);
    let [senate, _, _] = two_bills_of_one_title(&marker);
    reconcile(&store, &senate).await;
    // A copy the bill tracker added, carrying a sponsor and a member link
    // from somewhere else.
    let member: Option<Uuid> = sqlx::query_scalar("SELECT id FROM members LIMIT 1")
        .fetch_optional(&pool)
        .await
        .unwrap();
    let survivor = bills(&pool, &marker).await[0].0;
    // Before its sponsor was taken from its movers.
    sqlx::query("UPDATE bills SET sponsor = NULL, sponsor_id = NULL WHERE id = $1")
        .bind(survivor)
        .execute(&pool)
        .await
        .unwrap();
    let copy = Uuid::new_v4();
    sqlx::query(
        r#"
        INSERT INTO bills (id, name, bill_number, year, house, sponsor, sponsor_id, tracker_url, updated_at)
        VALUES ($3, $1, 'Senate Bill No. 12 of 2099', 2099, 'Senate', 'Hon. Someone Else', $2,
                'https://example.org/tracker', now())
        "#,
    )
    .bind(format!("{marker} (Amendment) (No. 2) Bill, 2099"))
    .bind(member)
    .bind(copy)
    .execute(&pool)
    .await
    .unwrap();

    // The bill tracker's naming run folds the copy into the bill.
    let plan = msingi_ingest::bill_name::BillNamePlan {
        merges: vec![msingi_ingest::bill_name::BillMerge {
            duplicate: copy,
            survivor,
        }],
        ..Default::default()
    };
    store.apply_bill_names(&plan, &[]).await.unwrap();
    let held = bills(&pool, &marker).await;
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(
        held[0].3.as_deref(),
        Some(format!("Sen. Alpha {marker}").as_str())
    );
    assert_eq!(held[0].4, None);
    let tracker: Option<String> = sqlx::query_scalar("SELECT tracker_url FROM bills WHERE id = $1")
        .bind(held[0].0)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(tracker.as_deref(), Some("https://example.org/tracker"));

    cleanup(&pool, &marker).await;
}

#[tokio::test]
#[ignore = "requires the explicitly configured local integration database"]
async fn the_database_reads_bill_numbers_as_the_code_does() {
    let (pool, _lock, _store) = connect().await;
    for text in [
        "National Assembly Bill No. 56 of 2024",
        "NATIONAL ASSEMBLY BILLS NO.56 OF 2024",
        "national assembly bills no 56 of 2024",
        "Senate Bill No. 12 of 2025",
        "SENATE BILLS NO.12 OF 2025",
        "Senate Bills No. 007 of 2023",
        "Health (Amendment) Bill, 2025",
        "",
    ] {
        let sql: Option<String> = sqlx::query_scalar("SELECT bill_key_of($1)")
            .bind(text)
            .fetch_one(&pool)
            .await
            .unwrap();
        let rust = BillKey::parse(text).map(|key| key.to_string());
        assert_eq!(sql, rust, "{text}");
    }
}
