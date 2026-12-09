//! The rows one sitting's reconciliation writes, grouped by table so each
//! table takes a single `UNNEST` upsert instead of one statement per row
//! (#76).
//!
//! An upsert fails when the same key appears twice in one statement, so each
//! table's rows are unique by its conflict key here. Where the extraction
//! repeats a key, the result is what the old row-at-a-time writes left: the
//! later row wins, and a bill keeps the latest value given for each field.
//!
//! Bills are not upserted by name: each planned bill is resolved to the
//! stored bill with its printed number and a similar name, or the namesake
//! debated nearest in time ([`crate::bill_identity::resolve_bill`]).

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use chrono::NaiveDate;
use msingi::HansardSitting;

use crate::bill_identity::{BillKey, HeldBill, Resolved, resolve_bill};
use crate::extract::bills::ExtractedBillMention;
use crate::extract::topics::ExtractedTopic;
use crate::store::SpeakerRecord;

/// One speaker, by the key `speakers` is unique on within a sitting's house
/// and parliament.
pub(super) type SpeakerKey<'a> = (&'a str, Option<&'a str>);

#[derive(Debug, PartialEq, Eq)]
pub(super) struct BillRow<'a> {
    pub name: &'a str,
    pub bill_number: Option<&'a str>,
    pub key: Option<BillKey>,
    pub year: Option<i32>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct MentionRow<'a> {
    /// Index into [`SittingRows::bills`].
    pub bill: usize,
    pub stage: Option<&'a str>,
    pub section_title: &'a str,
    pub speech_count: i32,
    /// Index into [`SittingRows::speakers`] of who moved the motion.
    pub mover: Option<usize>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct TopicRow<'a> {
    pub section_type: &'a str,
    pub title: &'a str,
    pub speech_count: i32,
}

/// A speaker's part in a bill mention or topic: indexes into the parent rows
/// and [`SittingRows::speakers`].
#[derive(Debug, PartialEq, Eq)]
pub(super) struct ContributorRow<'a> {
    pub parent: usize,
    pub speaker: usize,
    pub speech_count: i32,
    pub contributions_text: &'a str,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct SittingRows<'a> {
    pub speakers: Vec<SpeakerKey<'a>>,
    /// (speaker index, speech count).
    pub sitting_speakers: Vec<(usize, i32)>,
    pub bills: Vec<BillRow<'a>>,
    pub mentions: Vec<MentionRow<'a>>,
    pub mention_speakers: Vec<ContributorRow<'a>>,
    pub topics: Vec<TopicRow<'a>>,
    pub topic_speakers: Vec<ContributorRow<'a>>,
}

/// Rows unique by key, in first-seen order; a repeated key replaces the
/// earlier row in place.
struct Keyed<K, V> {
    index: HashMap<K, usize>,
    rows: Vec<V>,
}

impl<K: Eq + Hash, V> Keyed<K, V> {
    fn new() -> Self {
        Self {
            index: HashMap::new(),
            rows: Vec::new(),
        }
    }

    /// Insert or replace; returns the row's index.
    fn put(&mut self, key: K, row: V) -> usize {
        self.merge(key, row, |held, new| *held = new)
    }

    /// Insert, or fold into the row already held for the key.
    fn merge(&mut self, key: K, row: V, combine: impl FnOnce(&mut V, V)) -> usize {
        if let Some(&at) = self.index.get(&key) {
            combine(&mut self.rows[at], row);
            return at;
        }
        self.rows.push(row);
        self.index.insert(key, self.rows.len() - 1);
        self.rows.len() - 1
    }

    fn into_rows(self) -> Vec<V> {
        self.rows
    }
}

/// A plain index map for keys whose only value is their position.
struct Interned<K> {
    index: HashMap<K, usize>,
    keys: Vec<K>,
}

impl<K: Eq + Hash + Copy> Interned<K> {
    fn new() -> Self {
        Self {
            index: HashMap::new(),
            keys: Vec::new(),
        }
    }

    fn intern(&mut self, key: K) -> usize {
        *self.index.entry(key).or_insert_with(|| {
            self.keys.push(key);
            self.keys.len() - 1
        })
    }
}

impl<'a> SittingRows<'a> {
    pub fn plan(
        speakers: &'a [(SpeakerRecord, u32)],
        bill_mentions: &'a [ExtractedBillMention],
        topics: &'a [ExtractedTopic],
    ) -> Self {
        let mut speaker_keys = Interned::new();
        let mut sitting_speakers = Keyed::new();
        for (speaker, speech_count) in speakers {
            let at = speaker_keys.intern((speaker.name.as_str(), speaker.url.as_deref()));
            sitting_speakers.put(at, (at, *speech_count as i32));
        }

        // A heading without a number names the same bill as one with a
        // number in the same sitting, when only one number goes with that
        // name.
        let mut numbers_by_name: HashMap<&str, HashSet<BillKey>> = HashMap::new();
        for mention in bill_mentions {
            if let Some(key) = mention.bill.bill_number.as_deref().and_then(BillKey::parse) {
                numbers_by_name
                    .entry(mention.bill.name.as_str())
                    .or_default()
                    .insert(key);
            }
        }
        let mut bills = Keyed::new();
        let mut mentions = Keyed::new();
        let mut mention_speakers = Keyed::new();
        for mention in bill_mentions {
            let bill = &mention.bill;
            let key = bill
                .bill_number
                .as_deref()
                .and_then(BillKey::parse)
                .or_else(|| match numbers_by_name.get(bill.name.as_str()) {
                    Some(keys) if keys.len() == 1 => keys.iter().next().copied(),
                    _ => None,
                });
            // The old writes ran COALESCE(new, held) once per mention, so a
            // field ends up with the latest value any mention gave for it.
            let bill_at = bills.merge(
                (bill.name.as_str(), key),
                BillRow {
                    name: &bill.name,
                    bill_number: bill.bill_number.as_deref(),
                    key,
                    year: bill.year,
                },
                |held, new| {
                    held.bill_number = new.bill_number.or(held.bill_number);
                    held.year = new.year.or(held.year);
                },
            );
            let mover = mention
                .mover
                .as_ref()
                .map(|mover| speaker_keys.intern((mover.name.as_str(), mover.url.as_deref())));
            let mention_at = mentions.merge(
                (bill_at, mention.stage.as_deref()),
                MentionRow {
                    bill: bill_at,
                    stage: mention.stage.as_deref(),
                    section_title: &mention.section_title,
                    speech_count: mention.speech_count as i32,
                    mover,
                },
                |held, new| {
                    let mover = held.mover.or(new.mover);
                    *held = MentionRow { mover, ..new };
                },
            );
            for contributor in &mention.contributors {
                let speaker =
                    speaker_keys.intern((contributor.name.as_str(), contributor.url.as_deref()));
                mention_speakers.put(
                    (mention_at, speaker),
                    ContributorRow {
                        parent: mention_at,
                        speaker,
                        speech_count: contributor.speech_count as i32,
                        contributions_text: &contributor.contributions_text,
                    },
                );
            }
        }

        let mut topic_rows = Keyed::new();
        let mut topic_speakers = Keyed::new();
        for topic in topics {
            let topic_at = topic_rows.put(
                (topic.section_type.as_str(), topic.title.as_str()),
                TopicRow {
                    section_type: &topic.section_type,
                    title: &topic.title,
                    speech_count: topic.speech_count as i32,
                },
            );
            for contributor in &topic.contributors {
                let speaker = speaker_keys.intern((
                    contributor.speaker.name.as_str(),
                    contributor.speaker.url.as_deref(),
                ));
                topic_speakers.put(
                    (topic_at, speaker),
                    ContributorRow {
                        parent: topic_at,
                        speaker,
                        speech_count: contributor.speech_count as i32,
                        contributions_text: &contributor.contributions_text,
                    },
                );
            }
        }

        Self {
            speakers: speaker_keys.keys,
            sitting_speakers: sitting_speakers.into_rows(),
            bills: bills.into_rows(),
            mentions: mentions.into_rows(),
            mention_speakers: mention_speakers.into_rows(),
            topics: topic_rows.into_rows(),
            topic_speakers: topic_speakers.into_rows(),
        }
    }
}

/// Upsert the planned rows for a sitting already written as `sitting_id`,
/// one statement per table.
pub(super) async fn write(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    sitting_id: uuid::Uuid,
    sitting: &HansardSitting,
    parliament: &str,
    rows: &SittingRows<'_>,
) -> Result<(), sqlx::Error> {
    use uuid::Uuid;

    let house = sitting.house.to_string();

    // Speakers: every name the sitting's turns, bill debates and topics
    // mention, keyed back by (name, url).
    let speaker_ids: Vec<Uuid> = if rows.speakers.is_empty() {
        Vec::new()
    } else {
        let names: Vec<&str> = rows.speakers.iter().map(|(name, _)| *name).collect();
        let urls: Vec<Option<&str>> = rows.speakers.iter().map(|(_, url)| *url).collect();
        let returned: Vec<(Uuid, String, Option<String>)> = sqlx::query_as(
            r#"
            INSERT INTO speakers (id, name, url, house, parliament)
            SELECT uuid_generate_v4(), t.name, t.url, $3, $4
            FROM UNNEST($1::TEXT[], $2::TEXT[]) AS t(name, url)
            ON CONFLICT (name, url, house, parliament) DO UPDATE
                SET name = EXCLUDED.name
            RETURNING id, name, url
            "#,
        )
        .persistent(false)
        .bind(&names)
        .bind(&urls)
        .bind(&house)
        .bind(parliament)
        .fetch_all(&mut **tx)
        .await?;
        let by_key: HashMap<(&str, Option<&str>), Uuid> = returned
            .iter()
            .map(|(id, name, url)| ((name.as_str(), url.as_deref()), *id))
            .collect();
        rows.speakers
            .iter()
            .map(|key| by_key.get(key).copied().ok_or_else(|| missing("speaker")))
            .collect::<Result<_, _>>()?
    };

    if !rows.sitting_speakers.is_empty() {
        let ids: Vec<Uuid> = rows
            .sitting_speakers
            .iter()
            .map(|(speaker, _)| speaker_ids[*speaker])
            .collect();
        let counts: Vec<i32> = rows.sitting_speakers.iter().map(|(_, n)| *n).collect();
        sqlx::query(
            r#"
            INSERT INTO sitting_speakers
                (sitting_id, speaker_id, speech_count, active, input_hash)
            SELECT $1, t.speaker_id, t.speech_count, true, md5(t.speech_count::text)
            FROM UNNEST($2::UUID[], $3::INT4[]) AS t(speaker_id, speech_count)
            ON CONFLICT (sitting_id, speaker_id) DO UPDATE SET
                speech_count = EXCLUDED.speech_count,
                active = true,
                last_seen_at = now(),
                input_hash = EXCLUDED.input_hash
            "#,
        )
        .persistent(false)
        .bind(sitting_id)
        .bind(&ids)
        .bind(&counts)
        .execute(&mut **tx)
        .await?;
    }

    if !rows.bills.is_empty() {
        let bill_ids = resolve_bills(tx, sitting.date, rows).await?;
        let slots = Slots::new(rows, &bill_ids);

        let mention_bills: Vec<Uuid> = slots.mentions.iter().map(|m| m.bill_id).collect();
        let stages: Vec<Option<&str>> = slots.mentions.iter().map(|m| m.stage).collect();
        let titles: Vec<&str> = slots.mentions.iter().map(|m| m.section_title).collect();
        let counts: Vec<i32> = slots.mentions.iter().map(|m| m.speech_count).collect();
        let movers: Vec<Option<Uuid>> = slots
            .mentions
            .iter()
            .map(|m| m.mover.map(|speaker| speaker_ids[speaker]))
            .collect();
        let returned: Vec<(Uuid, Uuid, Option<String>)> = sqlx::query_as(
            r#"
            INSERT INTO bill_mentions
                (id, bill_id, sitting_id, house, date, stage, section_title,
                 speech_count, mover_id, active)
            SELECT uuid_generate_v4(), t.bill_id, $6, $7, $8, t.stage, t.section_title,
                   t.speech_count, t.mover_id, true
            FROM UNNEST($1::UUID[], $2::TEXT[], $3::TEXT[], $4::INT4[], $5::UUID[])
                AS t(bill_id, stage, section_title, speech_count, mover_id)
            ON CONFLICT (bill_id, sitting_id, stage) DO UPDATE SET
                house = EXCLUDED.house,
                date = EXCLUDED.date,
                section_title = EXCLUDED.section_title,
                speech_count = EXCLUDED.speech_count,
                mover_id = EXCLUDED.mover_id,
                active = true,
                last_seen_at = now()
            RETURNING id, bill_id, stage
            "#,
        )
        .persistent(false)
        .bind(&mention_bills)
        .bind(&stages)
        .bind(&titles)
        .bind(&counts)
        .bind(&movers)
        .bind(sitting_id)
        .bind(&house)
        .bind(sitting.date)
        .fetch_all(&mut **tx)
        .await?;
        let by_key: HashMap<(Uuid, Option<&str>), Uuid> = returned
            .iter()
            .map(|(id, bill, stage)| ((*bill, stage.as_deref()), *id))
            .collect();
        let mention_ids: Vec<Uuid> = slots
            .mentions
            .iter()
            .map(|m| {
                by_key
                    .get(&(m.bill_id, m.stage))
                    .copied()
                    .ok_or_else(|| missing("bill mention"))
            })
            .collect::<Result<_, _>>()?;

        if !slots.speakers.is_empty() {
            let (parents, speakers, counts, texts) =
                contributor_columns(&slots.speakers, &mention_ids, &speaker_ids);
            sqlx::query(
                r#"
                INSERT INTO bill_mention_speakers
                    (bill_mention_id, speaker_id, speech_count, contributions_text,
                     active, input_hash)
                SELECT t.parent, t.speaker_id, t.speech_count, t.contributions_text, true,
                       md5(t.speech_count::text || chr(31) || COALESCE(t.contributions_text, ''))
                FROM UNNEST($1::UUID[], $2::UUID[], $3::INT4[], $4::TEXT[])
                    AS t(parent, speaker_id, speech_count, contributions_text)
                ON CONFLICT (bill_mention_id, speaker_id) DO UPDATE SET
                    summary_stale_at = CASE
                        WHEN bill_mention_speakers.summary IS NOT NULL
                         AND bill_mention_speakers.input_hash IS DISTINCT FROM EXCLUDED.input_hash
                        THEN COALESCE(bill_mention_speakers.summary_stale_at, now())
                        ELSE bill_mention_speakers.summary_stale_at
                    END,
                    speech_count = EXCLUDED.speech_count,
                    contributions_text = EXCLUDED.contributions_text,
                    active = true,
                    last_seen_at = now(),
                    input_hash = EXCLUDED.input_hash
                "#,
            )
            .persistent(false)
            .bind(&parents)
            .bind(&speakers)
            .bind(&counts)
            .bind(&texts)
            .execute(&mut **tx)
            .await?;
        }
    }

    // Every bill debated in this sitting, including those whose debate here
    // was just deactivated, takes its sponsor from its movers again.
    refresh_bill_sponsors(tx, Some(sitting_id)).await?;

    if !rows.topics.is_empty() {
        let types: Vec<&str> = rows.topics.iter().map(|t| t.section_type).collect();
        let titles: Vec<&str> = rows.topics.iter().map(|t| t.title).collect();
        let counts: Vec<i32> = rows.topics.iter().map(|t| t.speech_count).collect();
        let returned: Vec<(Uuid, String, String)> = sqlx::query_as(
            r#"
            INSERT INTO topics
                (id, sitting_id, section_type, title, speech_count, active)
            SELECT uuid_generate_v4(), $4, t.section_type, t.title, t.speech_count, true
            FROM UNNEST($1::TEXT[], $2::TEXT[], $3::INT4[])
                AS t(section_type, title, speech_count)
            ON CONFLICT (sitting_id, section_type, title) DO UPDATE SET
                speech_count = EXCLUDED.speech_count,
                active = true,
                last_seen_at = now()
            RETURNING id, section_type, title
            "#,
        )
        .persistent(false)
        .bind(&types)
        .bind(&titles)
        .bind(&counts)
        .bind(sitting_id)
        .fetch_all(&mut **tx)
        .await?;
        let by_key: HashMap<(&str, &str), Uuid> = returned
            .iter()
            .map(|(id, section_type, title)| ((section_type.as_str(), title.as_str()), *id))
            .collect();
        let topic_ids: Vec<Uuid> = rows
            .topics
            .iter()
            .map(|t| {
                by_key
                    .get(&(t.section_type, t.title))
                    .copied()
                    .ok_or_else(|| missing("topic"))
            })
            .collect::<Result<_, _>>()?;

        if !rows.topic_speakers.is_empty() {
            let (parents, speakers, counts, texts) =
                contributor_columns(&rows.topic_speakers, &topic_ids, &speaker_ids);
            sqlx::query(
                r#"
                INSERT INTO topic_speakers
                    (topic_id, speaker_id, speech_count, contributions_text, active, input_hash)
                SELECT t.parent, t.speaker_id, t.speech_count, t.contributions_text, true,
                       md5(t.speech_count::text || chr(31) || COALESCE(t.contributions_text, ''))
                FROM UNNEST($1::UUID[], $2::UUID[], $3::INT4[], $4::TEXT[])
                    AS t(parent, speaker_id, speech_count, contributions_text)
                ON CONFLICT (topic_id, speaker_id) DO UPDATE SET
                    summary_stale_at = CASE
                        WHEN topic_speakers.summary IS NOT NULL
                         AND topic_speakers.input_hash IS DISTINCT FROM EXCLUDED.input_hash
                        THEN COALESCE(topic_speakers.summary_stale_at, now())
                        ELSE topic_speakers.summary_stale_at
                    END,
                    speech_count = EXCLUDED.speech_count,
                    contributions_text = EXCLUDED.contributions_text,
                    active = true,
                    last_seen_at = now(),
                    input_hash = EXCLUDED.input_hash
                "#,
            )
            .persistent(false)
            .bind(&parents)
            .bind(&speakers)
            .bind(&counts)
            .bind(&texts)
            .execute(&mut **tx)
            .await?;
        }
    }

    Ok(())
}

type ContributorColumns<'a> = (Vec<uuid::Uuid>, Vec<uuid::Uuid>, Vec<i32>, Vec<&'a str>);

fn contributor_columns<'a>(
    rows: &[ContributorRow<'a>],
    parent_ids: &[uuid::Uuid],
    speaker_ids: &[uuid::Uuid],
) -> ContributorColumns<'a> {
    (
        rows.iter().map(|r| parent_ids[r.parent]).collect(),
        rows.iter().map(|r| speaker_ids[r.speaker]).collect(),
        rows.iter().map(|r| r.speech_count).collect(),
        rows.iter().map(|r| r.contributions_text).collect(),
    )
}

/// Resolve each planned bill to a stored bill, creating the ones we do not
/// hold. Returns the stored id of each of [`SittingRows::bills`].
async fn resolve_bills(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    date: NaiveDate,
    rows: &SittingRows<'_>,
) -> Result<Vec<uuid::Uuid>, sqlx::Error> {
    use uuid::Uuid;

    let keys: Vec<String> = rows
        .bills
        .iter()
        .filter_map(|bill| bill.key.map(|key| key.to_string()))
        .collect();
    let names: Vec<&str> = rows.bills.iter().map(|bill| bill.name).collect();
    // Every name a new bill could take starts with its own: "X", "X, 2025",
    // "X (Senate Bill No. …)", "X [2]".
    let patterns: Vec<String> = names
        .iter()
        .flat_map(|name| {
            let escaped = escape_like(name);
            [
                format!("{escaped}, %"),
                format!("{escaped} (%"),
                format!("{escaped} [%"),
            ]
        })
        .collect();
    let found: Vec<(Uuid, String, Option<String>, Vec<NaiveDate>)> = sqlx::query_as(
        r#"
        SELECT b.id, b.name, b.bill_number,
               COALESCE(array_agg(bm.date) FILTER (WHERE bm.active), '{}')
        FROM bills b
        LEFT JOIN bill_mentions bm ON bm.bill_id = b.id
        WHERE b.bill_key = ANY($1) OR b.name = ANY($2) OR b.name LIKE ANY($3)
        GROUP BY b.id
        "#,
    )
    .persistent(false)
    .bind(&keys)
    .bind(&names)
    .bind(&patterns)
    .fetch_all(&mut **tx)
    .await?;
    let mut held: Vec<HeldBill> = found
        .into_iter()
        .map(|(id, name, number, dates)| HeldBill {
            id,
            name,
            key: number.as_deref().and_then(BillKey::parse),
            dates,
        })
        .collect();
    let mut taken: HashSet<String> = held.iter().map(|bill| bill.name.clone()).collect();

    let mut ids = Vec::with_capacity(rows.bills.len());
    for bill in &rows.bills {
        let resolved = resolve_bill(bill.name, bill.key, bill.year, date, &held, &|name| {
            taken.contains(name)
        });
        let number = bill.key.map(|key| key.printed());
        let id = match resolved {
            Resolved::Held(id) => {
                // A number or year we did not have fills in; one we have is
                // never replaced by another bill's.
                sqlx::query(
                    r#"
                    UPDATE bills SET
                        bill_number = COALESCE(bill_number, $2),
                        year = COALESCE(year, $3),
                        house = CASE
                            WHEN COALESCE(bill_number, $2) IS NULL THEN house
                            WHEN bill_key_of(COALESCE(bill_number, $2)) LIKE 'senate-%'
                                THEN 'Senate'
                            ELSE 'National Assembly' END,
                        updated_at = now()
                    WHERE id = $1
                    "#,
                )
                .persistent(false)
                .bind(id)
                .bind(number.as_deref())
                .bind(bill.year)
                .execute(&mut **tx)
                .await?;
                id
            }
            Resolved::New { name } => {
                let inserted: Option<(Uuid,)> = sqlx::query_as(
                    r#"
                    INSERT INTO bills (id, name, bill_number, year, house, updated_at)
                    VALUES (uuid_generate_v4(), $1, $2, $3, $4, now())
                    ON CONFLICT (name) DO NOTHING
                    RETURNING id
                    "#,
                )
                .persistent(false)
                .bind(&name)
                .bind(number.as_deref())
                .bind(bill.year)
                .bind(bill.key.map(|key| key.house()))
                .fetch_optional(&mut **tx)
                .await?;
                // Another sitting written at the same time added it first.
                let id = match inserted {
                    Some((id,)) => id,
                    None => {
                        let (id,): (Uuid,) = sqlx::query_as("SELECT id FROM bills WHERE name = $1")
                            .persistent(false)
                            .bind(&name)
                            .fetch_one(&mut **tx)
                            .await?;
                        id
                    }
                };
                taken.insert(name.clone());
                held.push(HeldBill {
                    id,
                    name,
                    key: bill.key,
                    dates: Vec::new(),
                });
                id
            }
        };
        if let Some(entry) = held.iter_mut().find(|held| held.id == id) {
            entry.dates.push(date);
        }
        ids.push(id);
    }
    Ok(ids)
}

/// `name` with LIKE's wildcards escaped.
fn escape_like(name: &str) -> String {
    name.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// Set every numbered bill's House to the House its number names. Returns
/// how many changed.
pub(crate) async fn house_from_number(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<u64, sqlx::Error> {
    let updated = sqlx::query(
        r#"
        UPDATE bills SET
            house = CASE WHEN bill_key LIKE 'senate-%' THEN 'Senate'
                         ELSE 'National Assembly' END,
            updated_at = now()
        WHERE bill_key IS NOT NULL
          AND house IS DISTINCT FROM CASE WHEN bill_key LIKE 'senate-%'
                                          THEN 'Senate' ELSE 'National Assembly' END
        "#,
    )
    .persistent(false)
    .execute(&mut **tx)
    .await?;
    Ok(updated.rows_affected())
}

/// Give every bill debated in `sitting` (or, with `None`, every debated
/// bill) the sponsor its movers name: the mover of its earliest Second
/// Reading, or failing that of its earliest debate. The sponsor's member is
/// the mover's speaker's, so it can never disagree with the name shown. A
/// bill debated with no mover found has no sponsor.
pub(crate) async fn refresh_bill_sponsors(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    sitting: Option<uuid::Uuid>,
) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        r#"
        WITH target AS (
            SELECT DISTINCT bill_id FROM bill_mentions
            WHERE $1::uuid IS NULL OR sitting_id = $1
        ), first_mover AS (
            SELECT DISTINCT ON (bm.bill_id) bm.bill_id, sp.name, sp.member_id
            FROM bill_mentions bm
            JOIN speakers sp ON sp.id = bm.mover_id
            WHERE bm.active AND bm.bill_id IN (SELECT bill_id FROM target)
            ORDER BY bm.bill_id,
                     (bm.stage IS DISTINCT FROM 'Second Reading'),
                     bm.date, bm.id
        )
        UPDATE bills b SET
            sponsor = f.name,
            sponsor_id = f.member_id,
            updated_at = now()
        FROM target t
        LEFT JOIN first_mover f ON f.bill_id = t.bill_id
        WHERE b.id = t.bill_id
          AND (b.sponsor IS DISTINCT FROM f.name OR b.sponsor_id IS DISTINCT FROM f.member_id)
        "#,
    )
    .persistent(false)
    .bind(sitting)
    .execute(&mut **tx)
    .await?;
    Ok(result.rows_affected())
}

/// One stored debate row: a bill and stage in this sitting.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Slot<'a> {
    pub bill_id: uuid::Uuid,
    pub stage: Option<&'a str>,
    pub section_title: &'a str,
    pub speech_count: i32,
    pub mover: Option<usize>,
}

/// The planned debates regrouped once bills are resolved: two planned bills
/// can be one stored bill ("Health Amendment Bill" and "Health (Amendment)
/// Bill" with one number), and the store holds one row per bill and stage.
/// The later debate wins, as in planning, and keeps an earlier mover.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Slots<'a> {
    pub mentions: Vec<Slot<'a>>,
    /// Contributors, with `parent` indexing [`Slots::mentions`].
    pub speakers: Vec<ContributorRow<'a>>,
}

impl<'a> Slots<'a> {
    pub fn new(rows: &SittingRows<'a>, bill_ids: &[uuid::Uuid]) -> Self {
        let mut mentions = Keyed::new();
        let mut slot_of = Vec::with_capacity(rows.mentions.len());
        for mention in &rows.mentions {
            let bill_id = bill_ids[mention.bill];
            let at = mentions.merge(
                (bill_id, mention.stage),
                Slot {
                    bill_id,
                    stage: mention.stage,
                    section_title: mention.section_title,
                    speech_count: mention.speech_count,
                    mover: mention.mover,
                },
                |held, new| {
                    let mover = held.mover.or(new.mover);
                    *held = Slot { mover, ..new };
                },
            );
            slot_of.push(at);
        }
        let mut speakers = Keyed::new();
        for contributor in &rows.mention_speakers {
            let parent = slot_of[contributor.parent];
            speakers.put(
                (parent, contributor.speaker),
                ContributorRow {
                    parent,
                    speaker: contributor.speaker,
                    speech_count: contributor.speech_count,
                    contributions_text: contributor.contributions_text,
                },
            );
        }
        Self {
            mentions: mentions.into_rows(),
            speakers: speakers.into_rows(),
        }
    }
}

/// An upsert's RETURNING always covers every input row, so a key missing
/// from it means the statement and its key lookup disagree.
fn missing(what: &str) -> sqlx::Error {
    sqlx::Error::Protocol(format!("bulk upsert returned no row for a {what}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::bills::{BillContributor, BillContributorRef};
    use crate::extract::topics::TopicContributor;
    use crate::store::BillRecord;

    fn speaker(name: &str, url: Option<&str>) -> SpeakerRecord {
        SpeakerRecord {
            name: name.to_owned(),
            url: url.map(str::to_owned),
        }
    }

    fn mention(
        name: &str,
        stage: Option<&str>,
        number: Option<&str>,
        mover: Option<&str>,
        contributors: &[(&str, u32, &str)],
    ) -> ExtractedBillMention {
        ExtractedBillMention {
            bill: BillRecord {
                name: name.to_owned(),
                bill_number: number.map(str::to_owned),
                year: None,
            },
            mover: mover.map(|name| BillContributorRef {
                name: name.to_owned(),
                url: None,
            }),
            stage: stage.map(str::to_owned),
            section_title: format!("{name} {}", stage.unwrap_or("-")),
            speech_count: contributors.len() as u32,
            contributors: contributors
                .iter()
                .map(|(name, count, text)| BillContributor {
                    name: (*name).to_owned(),
                    url: None,
                    speech_count: *count,
                    contributions_text: (*text).to_owned(),
                })
                .collect(),
        }
    }

    #[test]
    fn every_speaker_is_written_once_whichever_rows_name_them() {
        let speakers = vec![
            (speaker("Sen. Kinyua", None), 3),
            (speaker("Sen. Osotsi", Some("/osotsi")), 1),
        ];
        let mentions = vec![mention(
            "The Finance Bill",
            Some("Second Reading"),
            None,
            None,
            &[("Sen. Kinyua", 2, "a"), ("Sen. Maanzo", 1, "b")],
        )];
        let topics = vec![ExtractedTopic {
            section_type: "STATEMENTS".to_owned(),
            title: "Fuel prices".to_owned(),
            speech_count: 1,
            contributors: vec![TopicContributor {
                speaker: speaker("Sen. Osotsi", Some("/osotsi")),
                speech_count: 1,
                contributions_text: "c".to_owned(),
            }],
        }];

        let rows = SittingRows::plan(&speakers, &mentions, &topics);

        assert_eq!(
            rows.speakers,
            vec![
                ("Sen. Kinyua", None),
                ("Sen. Osotsi", Some("/osotsi")),
                ("Sen. Maanzo", None)
            ]
        );
        assert_eq!(rows.sitting_speakers, vec![(0, 3), (1, 1)]);
        let mention_speakers: Vec<usize> =
            rows.mention_speakers.iter().map(|r| r.speaker).collect();
        assert_eq!(mention_speakers, vec![0, 2]);
        assert_eq!(rows.topic_speakers[0].speaker, 1);
    }

    #[test]
    fn a_repeated_key_keeps_the_later_row_as_the_old_writes_did() {
        let speakers = vec![
            (speaker("Sen. Kinyua", None), 3),
            (speaker("Sen. Kinyua", None), 5),
        ];
        let mentions = vec![
            mention(
                "The Finance Bill",
                Some("Second Reading"),
                Some("Senate Bill No. 1 of 2026"),
                None,
                &[("Sen. Kinyua", 1, "first")],
            ),
            mention(
                "The Finance Bill",
                Some("Second Reading"),
                None,
                Some("Sen. Cherarkey"),
                &[("Sen. Kinyua", 2, "second")],
            ),
            mention("The Finance Bill", None, None, None, &[]),
        ];

        let rows = SittingRows::plan(&speakers, &mentions, &[]);

        assert_eq!(rows.sitting_speakers, vec![(0, 5)]);
        // The unnumbered debates take the sitting's only number for that
        // name, so they are one bill.
        assert_eq!(
            rows.bills,
            vec![BillRow {
                name: "The Finance Bill",
                bill_number: Some("Senate Bill No. 1 of 2026"),
                key: BillKey::parse("Senate Bill No. 1 of 2026"),
                year: None,
            }]
        );
        // The mover is a speaker of the sitting.
        assert_eq!(rows.mentions[0].mover, Some(1));
        assert_eq!(rows.speakers[1], ("Sen. Cherarkey", None));
        // Same bill and stage: one mention row, with the later mention's
        // fields and contributor text.
        assert_eq!(rows.mentions.len(), 2);
        assert_eq!(rows.mentions[0].stage, Some("Second Reading"));
        assert_eq!(rows.mentions[1].stage, None);
        assert_eq!(rows.mention_speakers.len(), 1);
        assert_eq!(rows.mention_speakers[0].contributions_text, "second");
        assert_eq!(rows.mention_speakers[0].speech_count, 2);
    }

    #[test]
    fn one_title_with_two_numbers_in_a_sitting_is_two_bills() {
        let mentions = vec![
            mention(
                "Health (Amendment) Bill",
                Some("Second Reading"),
                Some("Senate Bill No. 12 of 2025"),
                Some("Sen. Mandago"),
                &[],
            ),
            mention(
                "Health (Amendment) Bill",
                Some("Second Reading"),
                Some("National Assembly Bill No. 56 of 2024"),
                Some("Hon. Njeri Maina (Kirinyaga County, UDA)"),
                &[],
            ),
            // Unnumbered, with two numbers for the name in this sitting:
            // left for the store to place by date.
            mention("Health (Amendment) Bill", None, None, None, &[]),
        ];
        let rows = SittingRows::plan(&[], &mentions, &[]);
        let keys: Vec<Option<String>> = rows
            .bills
            .iter()
            .map(|bill| bill.key.map(|key| key.to_string()))
            .collect();
        assert_eq!(
            keys,
            vec![
                Some("senate-12-2025".to_string()),
                Some("na-56-2024".to_string()),
                None
            ]
        );
        assert_eq!(rows.mentions.len(), 3);
        assert_eq!(
            rows.mentions.iter().map(|m| m.bill).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
        let movers: Vec<Option<&str>> = rows
            .mentions
            .iter()
            .map(|m| m.mover.map(|speaker| rows.speakers[speaker].0))
            .collect();
        assert_eq!(
            movers,
            vec![
                Some("Sen. Mandago"),
                Some("Hon. Njeri Maina (Kirinyaga County, UDA)"),
                None
            ]
        );
    }

    #[test]
    fn debates_resolved_to_one_stored_bill_become_one_row_keeping_the_first_mover() {
        let mentions = vec![
            mention(
                "Health Amendment Bill",
                Some("Second Reading"),
                Some("National Assembly Bill No. 56 of 2024"),
                Some("Hon. Njeri Maina (Kirinyaga County, UDA)"),
                &[("Hon. Pukose", 1, "first")],
            ),
            mention(
                "Health (Amendment) Bill",
                Some("Second Reading"),
                Some("National Assembly Bill No. 56 of 2024"),
                None,
                &[("Hon. Pukose", 2, "second"), ("Hon. Nyikal", 1, "third")],
            ),
        ];
        let rows = SittingRows::plan(&[], &mentions, &[]);
        assert_eq!(rows.bills.len(), 2);
        let one = uuid::Uuid::from_u128(7);
        let slots = Slots::new(&rows, &[one, one]);
        assert_eq!(slots.mentions.len(), 1);
        assert_eq!(slots.mentions[0].bill_id, one);
        assert_eq!(
            slots.mentions[0].section_title,
            "Health (Amendment) Bill Second Reading"
        );
        assert_eq!(
            slots.mentions[0]
                .mover
                .map(|speaker| rows.speakers[speaker].0),
            Some("Hon. Njeri Maina (Kirinyaga County, UDA)")
        );
        // Each speaker once; the later debate's count and text.
        assert_eq!(slots.speakers.len(), 2);
        assert!(slots.speakers.iter().all(|s| s.parent == 0));
        let pukose = slots
            .speakers
            .iter()
            .find(|s| rows.speakers[s.speaker].0 == "Hon. Pukose")
            .expect("Pukose");
        assert_eq!(
            (pukose.speech_count, pukose.contributions_text),
            (2, "second")
        );

        // Resolved to two bills, they stay two rows.
        let slots = Slots::new(&rows, &[one, uuid::Uuid::from_u128(8)]);
        assert_eq!(slots.mentions.len(), 2);
        assert_eq!(slots.speakers.len(), 3);
    }

    #[test]
    fn like_wildcards_in_a_bill_name_are_escaped() {
        assert_eq!(escape_like("100% Bill_x"), "100\\% Bill\\_x");
    }

    #[test]
    fn a_sitting_with_nothing_extracted_plans_no_rows() {
        assert_eq!(SittingRows::plan(&[], &[], &[]), SittingRows::default());
    }
}
