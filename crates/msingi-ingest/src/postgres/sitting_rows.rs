//! The rows one sitting's reconciliation writes, grouped by table so each
//! table takes a single `UNNEST` upsert instead of one statement per row
//! (#76).
//!
//! An upsert fails when the same key appears twice in one statement, so each
//! table's rows are unique by its conflict key here. Where the extraction
//! repeats a key, the result is what the old row-at-a-time writes left: the
//! later row wins, and a bill keeps the latest value given for each field.

use std::collections::HashMap;
use std::hash::Hash;

use msingi::HansardSitting;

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
    pub year: Option<i32>,
    pub sponsor: Option<&'a str>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct MentionRow<'a> {
    /// Index into [`SittingRows::bills`].
    pub bill: usize,
    pub stage: Option<&'a str>,
    pub section_title: &'a str,
    pub speech_count: i32,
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

        let mut bills = Keyed::new();
        let mut mentions = Keyed::new();
        let mut mention_speakers = Keyed::new();
        for mention in bill_mentions {
            let bill = &mention.bill;
            // The old writes ran COALESCE(new, held) once per mention, so a
            // field ends up with the latest value any mention gave for it.
            let bill_at = bills.merge(
                bill.name.as_str(),
                BillRow {
                    name: &bill.name,
                    bill_number: bill.bill_number.as_deref(),
                    year: bill.year,
                    sponsor: bill.sponsor.as_deref(),
                },
                |held, new| {
                    held.bill_number = new.bill_number.or(held.bill_number);
                    held.year = new.year.or(held.year);
                    held.sponsor = new.sponsor.or(held.sponsor);
                },
            );
            let mention_at = mentions.put(
                (bill_at, mention.stage.as_deref()),
                MentionRow {
                    bill: bill_at,
                    stage: mention.stage.as_deref(),
                    section_title: &mention.section_title,
                    speech_count: mention.speech_count as i32,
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
        let names: Vec<&str> = rows.bills.iter().map(|b| b.name).collect();
        let numbers: Vec<Option<&str>> = rows.bills.iter().map(|b| b.bill_number).collect();
        let years: Vec<Option<i32>> = rows.bills.iter().map(|b| b.year).collect();
        let sponsors: Vec<Option<&str>> = rows.bills.iter().map(|b| b.sponsor).collect();
        let returned: Vec<(Uuid, String)> = sqlx::query_as(
            r#"
            INSERT INTO bills (id, name, bill_number, year, sponsor, updated_at)
            SELECT uuid_generate_v4(), t.name, t.bill_number, t.year, t.sponsor, now()
            FROM UNNEST($1::TEXT[], $2::TEXT[], $3::INT4[], $4::TEXT[])
                AS t(name, bill_number, year, sponsor)
            ON CONFLICT (name) DO UPDATE SET
                bill_number = COALESCE(EXCLUDED.bill_number, bills.bill_number),
                year = COALESCE(EXCLUDED.year, bills.year),
                sponsor = COALESCE(EXCLUDED.sponsor, bills.sponsor),
                updated_at = now()
            RETURNING id, name
            "#,
        )
        .persistent(false)
        .bind(&names)
        .bind(&numbers)
        .bind(&years)
        .bind(&sponsors)
        .fetch_all(&mut **tx)
        .await?;
        let by_name: HashMap<&str, Uuid> = returned
            .iter()
            .map(|(id, name)| (name.as_str(), *id))
            .collect();
        let bill_ids: Vec<Uuid> = rows
            .bills
            .iter()
            .map(|b| by_name.get(b.name).copied().ok_or_else(|| missing("bill")))
            .collect::<Result<_, _>>()?;

        let mention_bills: Vec<Uuid> = rows.mentions.iter().map(|m| bill_ids[m.bill]).collect();
        let stages: Vec<Option<&str>> = rows.mentions.iter().map(|m| m.stage).collect();
        let titles: Vec<&str> = rows.mentions.iter().map(|m| m.section_title).collect();
        let counts: Vec<i32> = rows.mentions.iter().map(|m| m.speech_count).collect();
        let returned: Vec<(Uuid, Uuid, Option<String>)> = sqlx::query_as(
            r#"
            INSERT INTO bill_mentions
                (id, bill_id, sitting_id, house, date, stage, section_title,
                 speech_count, active)
            SELECT uuid_generate_v4(), t.bill_id, $5, $6, $7, t.stage, t.section_title,
                   t.speech_count, true
            FROM UNNEST($1::UUID[], $2::TEXT[], $3::TEXT[], $4::INT4[])
                AS t(bill_id, stage, section_title, speech_count)
            ON CONFLICT (bill_id, sitting_id, stage) DO UPDATE SET
                house = EXCLUDED.house,
                date = EXCLUDED.date,
                section_title = EXCLUDED.section_title,
                speech_count = EXCLUDED.speech_count,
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
        .bind(sitting_id)
        .bind(&house)
        .bind(sitting.date)
        .fetch_all(&mut **tx)
        .await?;
        let by_key: HashMap<(Uuid, Option<&str>), Uuid> = returned
            .iter()
            .map(|(id, bill, stage)| ((*bill, stage.as_deref()), *id))
            .collect();
        let mention_ids: Vec<Uuid> = rows
            .mentions
            .iter()
            .map(|m| {
                by_key
                    .get(&(bill_ids[m.bill], m.stage))
                    .copied()
                    .ok_or_else(|| missing("bill mention"))
            })
            .collect::<Result<_, _>>()?;

        if !rows.mention_speakers.is_empty() {
            let (parents, speakers, counts, texts) =
                contributor_columns(&rows.mention_speakers, &mention_ids, &speaker_ids);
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

/// An upsert's RETURNING always covers every input row, so a key missing
/// from it means the statement and its key lookup disagree.
fn missing(what: &str) -> sqlx::Error {
    sqlx::Error::Protocol(format!("bulk upsert returned no row for a {what}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::bills::BillContributor;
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
        sponsor: Option<&str>,
        contributors: &[(&str, u32, &str)],
    ) -> ExtractedBillMention {
        ExtractedBillMention {
            bill: BillRecord {
                name: name.to_owned(),
                bill_number: number.map(str::to_owned),
                year: None,
                sponsor: sponsor.map(str::to_owned),
            },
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
                Some("No. 1"),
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
        // A bill keeps the latest value each mention gave a field.
        assert_eq!(
            rows.bills,
            vec![BillRow {
                name: "The Finance Bill",
                bill_number: Some("No. 1"),
                year: None,
                sponsor: Some("Sen. Cherarkey"),
            }]
        );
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
    fn a_sitting_with_nothing_extracted_plans_no_rows() {
        assert_eq!(SittingRows::plan(&[], &[], &[]), SittingRows::default());
    }
}
