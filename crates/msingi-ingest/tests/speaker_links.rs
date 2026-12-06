//! Speaker links that contradict the seat printed with the speaker's name.
//!
//! Runs against the local database only. Every row it writes lives under a
//! parliament of its own and is removed before and after the test, but the
//! repair pass also checks the local database's real speakers, like a
//! members ingest would.

use msingi_ingest::{DataStore, PostgresStore};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

const LOCAL_TEST_DATABASE_URL: &str = "postgres://msingi:msingi@localhost:5432/msingi";
const PARLIAMENT: &str = "test-speaker-links";
const SITTING_URL: &str = "test://speaker-links";

async fn connect() -> PgPool {
    let database_url = std::env::var("MSINGI_TEST_DATABASE_URL")
        .expect("MSINGI_TEST_DATABASE_URL must be explicitly set");
    assert_eq!(database_url, LOCAL_TEST_DATABASE_URL);
    PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .unwrap()
}

async fn clean_up(pool: &PgPool) {
    sqlx::query("DELETE FROM sittings WHERE url = $1")
        .bind(SITTING_URL)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM speakers WHERE parliament = $1")
        .bind(PARLIAMENT)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM members WHERE parliament = $1")
        .bind(PARLIAMENT)
        .execute(pool)
        .await
        .unwrap();
}

async fn member(pool: &PgPool, name: &str, constituency: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO members (name, url, house, parliament, constituency)
         VALUES ($1, $2, 'National Assembly', $3, $4) RETURNING id",
    )
    .bind(name)
    .bind(format!("test://members/{name}"))
    .bind(PARLIAMENT)
    .bind(constituency)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn speaker(
    pool: &PgPool,
    sitting_id: Uuid,
    name: &str,
    url: Option<&str>,
    member_id: Uuid,
) -> Uuid {
    let speaker_id = sqlx::query_scalar(
        "INSERT INTO speakers (name, url, house, parliament, member_id)
         VALUES ($1, $2, 'National Assembly', $3, $4) RETURNING id",
    )
    .bind(name)
    .bind(url)
    .bind(PARLIAMENT)
    .bind(member_id)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO sitting_speakers (sitting_id, speaker_id) VALUES ($1, $2)")
        .bind(sitting_id)
        .bind(speaker_id)
        .execute(pool)
        .await
        .unwrap();
    speaker_id
}

async fn linked_member(pool: &PgPool, speaker_id: Uuid) -> Option<Uuid> {
    sqlx::query_scalar("SELECT member_id FROM speakers WHERE id = $1")
        .bind(speaker_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires the explicitly configured local integration database"]
async fn seat_functions_read_printed_names() {
    let pool = connect().await;
    PostgresStore::from_pool(pool.clone())
        .migrate()
        .await
        .unwrap();

    for (name, seat) in [
        ("Hon. Alice Ng’ang’a (Thika Town, UDA)", Some("thika")),
        (
            "Hon. Geoffrey Mulanya (Independent, Nambale)",
            Some("nambale"),
        ),
        (
            "Hon. David Gikaria (UDA, Nakuru Town East)",
            Some("nakurueast"),
        ),
        ("Hon. Njeri Maina (Kirinyaga CWR, UDA)", Some("kirinyaga")),
        (
            "Hon. (Dr) Makali Mulu (Kitui Central, WDM)",
            Some("kituicentral"),
        ),
        ("The Temporary Speaker (Hon. Martha Wangari, UDA)", None),
        ("Hon. Peter Kaluma (Homa Bay Town)", Some("homabay")),
        ("Hon. Peter Kaluma (Homa Bay Town (ODM)", Some("homabay")),
        ("The Temporary Speaker (David Ochieng’)", None),
        ("Hon. Kimani Ichung'wah (UDA)", None),
        ("Hon. (Dr) Makali Mulu", None),
        ("Hon. Speaker", None),
    ] {
        let found: Option<String> = sqlx::query_scalar("SELECT speaker_seat($1)")
            .bind(name)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(found.as_deref(), seat, "seat of {name}");
    }

    for (name, constituency, conflict) in [
        // A different place.
        (
            "Hon. Alice Ng’ang’a (Thika Town, UDA)",
            "MP for Ijara constituency",
            true,
        ),
        // Misspellings of the same place.
        (
            "Hon. Farah Maalim (Daadab, WDM)",
            "MP for Dadaab constituency",
            false,
        ),
        (
            "Hon. Robert Pukose (Endebes, UDA)",
            "MP for Endebess constituency",
            false,
        ),
        // A woman representative's county.
        (
            "Hon. Njeri Maina (Kirinyaga CWR, UDA)",
            "Woman Representative for Kirinyaga",
            false,
        ),
        // Nominated members hold no seat to disagree with.
        (
            "Hon. Sabina Chege (Nominated, JP)",
            "Nominated member",
            false,
        ),
    ] {
        let found: bool = sqlx::query_scalar("SELECT seats_conflict($1, $2)")
            .bind(name)
            .bind(constituency)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(found, conflict, "{name} against {constituency}");
    }
}

#[tokio::test]
#[ignore = "requires the explicitly configured local integration database"]
async fn repair_relinks_speakers_whose_seat_and_name_contradict_their_member() {
    let pool = connect().await;
    let mut test_lock = pool.acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(734821951)")
        .execute(&mut *test_lock)
        .await
        .unwrap();
    let store = PostgresStore::from_pool(pool.clone());
    store.migrate().await.unwrap();
    clean_up(&pool).await;

    let alice = member(
        &pool,
        "Nganga Alice Wambui",
        "MP for Thika Town constituency",
    )
    .await;
    let abdi = member(&pool, "Abdi Ali Abdi", "MP for Ijara constituency").await;
    let kaluma = member(
        &pool,
        "Kaluma George Peter Opondo",
        "MP for Homa Bay Town constituency",
    )
    .await;
    let salasya = member(
        &pool,
        "Salasya Peter Kalerwa",
        "MP for Mumias East constituency",
    )
    .await;
    let kuria = member(&pool, "Kimani Francis Kuria", "MP for Molo constituency").await;
    let mumma = member(&pool, "Catherine Muyeka Mumma", "Nominated member").await;
    let juma = member(&pool, "Boy Issa Juma", "Nominated member").await;
    let ochieng = member(&pool, "Ochieng David Ouma", "MP for Ugenya constituency").await;

    let sitting_id: Uuid = sqlx::query_scalar(
        "INSERT INTO sittings (url, house, date, session_type, source, raw_json, parliament)
         VALUES ($1, 'National Assembly', '2024-12-03', 'afternoon', 'test', '{}', $2)
         RETURNING id",
    )
    .bind(SITTING_URL)
    .bind(PARLIAMENT)
    .fetch_one(&pool)
    .await
    .unwrap();

    // Mzalendo linked her name to Abdi Ali Abdi's profile.
    let alice_speaker = speaker(
        &pool,
        sitting_id,
        "Hon. Alice Ng’ang’a (Thika Town, UDA)",
        Some("/eye-on-parliament/national-assembly/test-speaker-links/abdi-ali/"),
        abdi,
    )
    .await;
    // The name match let a shared "Peter" pick the wrong member.
    let kaluma_speaker = speaker(
        &pool,
        sitting_id,
        "Hon. Peter Kaluma (Homa Bay Town, ODM)",
        None,
        salasya,
    )
    .await;
    // The transcript printed the wrong seat for the right member.
    let kuria_speaker = speaker(
        &pool,
        sitting_id,
        "Hon. Kimani Kuria (Kikuyu, UDA)",
        Some("/mps-performance/national-assembly/test-speaker-links/kimani-kuria/"),
        kuria,
    )
    .await;
    // A cabinet secretary is no member; a shared "Alice" linked her anyway.
    let wahome_speaker = speaker(
        &pool,
        sitting_id,
        "Hon. Alice Wahome (Kandara, UDA)",
        None,
        alice,
    )
    .await;
    // A presiding officer's tag names a person, not a seat.
    let chair_speaker = speaker(
        &pool,
        sitting_id,
        "The Temporary Speaker (Hon. Peter Kaluma, ODM)",
        None,
        kaluma,
    )
    .await;

    // No seat to check, but the name is plainly someone else's: mzalendo
    // linked "Sen. Mumma" to Boy Issa Juma.
    let mumma_speaker = speaker(
        &pool,
        sitting_id,
        "Sen. Mumma:",
        Some("/mps-performance/senate/test-speaker-links/boy-issa-juma/"),
        juma,
    )
    .await;
    // A presiding officer's brackets hold a person, not a seat.
    let ochieng_chair = speaker(
        &pool,
        sitting_id,
        "The Temporary Speaker (David Ochieng’)",
        None,
        ochieng,
    )
    .await;

    let topic_id: Uuid = sqlx::query_scalar(
        "INSERT INTO topics (sitting_id, section_type, title)
         VALUES ($1, 'test', 'Bursaries') RETURNING id",
    )
    .bind(sitting_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    for speaker_id in [alice_speaker, kuria_speaker] {
        sqlx::query(
            "INSERT INTO topic_speakers (topic_id, speaker_id, summary)
             VALUES ($1, $2, 'A summary')",
        )
        .bind(topic_id)
        .bind(speaker_id)
        .execute(&pool)
        .await
        .unwrap();
    }

    store
        .link_speakers_to_members(Some(PARLIAMENT))
        .await
        .unwrap();

    assert_eq!(linked_member(&pool, alice_speaker).await, Some(alice));
    assert_eq!(linked_member(&pool, kaluma_speaker).await, Some(kaluma));
    assert_eq!(linked_member(&pool, kuria_speaker).await, Some(kuria));
    assert_eq!(linked_member(&pool, wahome_speaker).await, None);
    assert_eq!(linked_member(&pool, chair_speaker).await, Some(kaluma));
    assert_eq!(linked_member(&pool, mumma_speaker).await, Some(mumma));
    assert_eq!(linked_member(&pool, ochieng_chair).await, Some(ochieng));

    let stale: Vec<(Uuid, bool)> = sqlx::query_as(
        "SELECT speaker_id, summary_stale_at IS NOT NULL FROM topic_speakers WHERE topic_id = $1",
    )
    .bind(topic_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    for (speaker_id, is_stale) in stale {
        assert_eq!(
            is_stale,
            speaker_id == alice_speaker,
            "only the relinked speaker's summary goes stale"
        );
    }

    // A second pass over every parliament, as the speaker-links target
    // runs, finds nothing left to repair.
    store.link_speakers_to_members(None).await.unwrap();
    assert_eq!(linked_member(&pool, alice_speaker).await, Some(alice));
    assert_eq!(linked_member(&pool, wahome_speaker).await, None);

    clean_up(&pool).await;
}
