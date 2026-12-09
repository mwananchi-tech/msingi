use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use msingi::HansardSitting;

use crate::bill_identity::{BillKey, cannot_move_a_bill};
use crate::extract::speakers::is_noise_speaker;
use crate::store::BillRecord;

/// A member who spoke during a bill's debate segment.
#[derive(Debug, Clone)]
pub struct BillContributor {
    pub name: String,
    pub url: Option<String>,
    pub speech_count: u32,
    /// Concatenated text of all this speaker's contributions in the segment.
    pub contributions_text: String,
}

/// An extracted bill mention ready to be handed to the pipeline.
#[derive(Debug, Clone)]
pub struct ExtractedBillMention {
    pub bill: BillRecord,
    /// Legislative stage detected from title or contribution text.
    pub stage: Option<String>,
    /// The section / subsection title this mention was found under.
    pub section_title: String,
    /// Number of contributions in this debate segment.
    pub speech_count: u32,
    /// Members who spoke during this bill's debate segment.
    pub contributors: Vec<BillContributor>,
    /// Who moved the motion in this debate, if anyone did.
    pub mover: Option<BillContributorRef>,
}

/// A speaker as the transcript names them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BillContributorRef {
    pub name: String,
    pub url: Option<String>,
}

/// A bill number anywhere in a heading, as where two headings run together.
static RE_EARLIER_NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\(?\s*(National\s+Assembly|Senate)\s+Bills?\s+No\.?\s*\d+\s+of\s+\d{4}\s*\)?")
        .expect("invalid earlier number regex")
});

/// A bill number printed after the bill's name in a heading, bracketed or
/// not, and sometimes left unclosed: "… BILL (NATIONAL ASSEMBLY BILLS NO.28
/// OF 2025)", "… BILL SENATE BILLS NO.48 OF 2021".
static RE_TITLE_NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)[\s,]*\(?\s*(National\s+Assembly|Senate)\s+Bills?\s+No\.?\s*(\d+)\s+of\s+(\d{4})\s*\)?\s*$",
    )
    .expect("invalid title number regex")
});

/// A year printed after the bill's name: "… BILL, 2026".
static RE_TITLE_YEAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(BILL),?\s*(\d{4})\s*$").expect("invalid title year regex"));

/// A motion that something "be (now) read a First/Second/Third Time", with
/// what is to be read: "that the Health (Amendment) Bill (National Assembly
/// Bill No. 56 of 2024) be now read a Second Time".
static RE_READING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?is)\bthat\b[\s,:]*(.{1,240}?)[\s,]+be\s+(?:now\s+)?read\s+a\s+(First|Second|Third)\s+Time",
    )
    .expect("invalid reading regex")
});

/// "that" as a word, where a motion's subject starts.
static RE_THAT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bthat\b").expect("invalid that regex"));

/// The reading a text moves for the Bill itself, as "Second Reading". A
/// clause or schedule read a Second Time in the Committee of the whole
/// House is not a reading of the Bill.
fn bill_reading(text: &str) -> Option<String> {
    RE_READING.captures_iter(text).find_map(|caps| {
        // The match can start at an earlier motion's "that"; what is read
        // is what follows the last one.
        let subject = caps[1].to_lowercase();
        let subject = RE_THAT
            .find_iter(&subject)
            .last()
            .map_or(subject.as_str(), |that| &subject[that.end()..]);
        (subject.contains("bill") && !subject.contains("clause") && !subject.contains("schedule"))
            .then(|| format!("{} Reading", title_case(&caps[2])))
    })
}

// Normalises "No.X" / "No.  X" → "No. X" inside bill names
static RE_BILL_NO_SPACING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"No\.(\d)").expect("invalid bill no spacing regex"));

fn stage_from_title(title: &str) -> Option<String> {
    let u = title.to_uppercase();
    if u.contains("FIRST READING") {
        Some("First Reading".into())
    } else if u.contains("SECOND READING") {
        Some("Second Reading".into())
    } else if u.contains("THIRD READING") {
        Some("Third Reading".into())
    } else if u.contains("COMMITTEE OF THE WHOLE HOUSE") || u.contains("IN THE COMMITTEE") {
        Some("Committee Stage".into())
    } else if u.contains("CONSIDERATION OF REPORT")
        || u.contains("CONSIDERATION OF THE REPORT")
        || u.contains("CONSIDERATION OF SENATE AMENDMENTS")
        || u.contains("SENATE AMENDMENTS TO THE")
    {
        Some("Report Stage".into())
    } else if u.contains("APPROVAL OF MEDIATED VERSION") {
        Some("Mediation Approval".into())
    } else if u.contains("PRESIDENT'S RESERVATIONS")
        || u.contains("AMENDMENTS RECOMMENDED BY H. E.")
        || u.contains("PRESIDENTIAL MEMORANDA")
    {
        Some("Presidential Reservations".into())
    } else if u.contains("REDUCTION OF PUBLICATION PERIOD") {
        Some("Publication Period Reduction".into())
    } else {
        None
    }
}

fn stage_from_text(text: &str) -> Option<String> {
    if let Some(stage) = bill_reading(text) {
        return Some(stage);
    }
    if text.to_uppercase().contains("COMMITTEE OF THE WHOLE HOUSE") {
        return Some("Committee Stage".into());
    }
    None
}

/// Stage prefixes that appear before the actual bill name in subsection titles.
/// Ordered longest-first so more specific patterns are tried before generic ones.
static STAGE_PREFIXES: &[&str] = &[
    "REPORT ON CONSIDERATION OF AMENDMENTS TO THE ",
    "REPORT ON CONSIDERATION OF THE NATIONAL ASSEMBLY AMENDMENTS TO THE ",
    "REPORT ON CONSIDERATION OF THE SENATE AMENDMENTS TO THE ",
    "REPORT ON CONSIDERATION OF THE ",
    "APPROVAL OF SENATE AMENDMENTS TO THE ",
    "PASSAGE OF SENATE AMENDMENTS TO THE ",
    "PASSAGE OF NATIONAL ASSEMBLY AMENDMENTS TO THE ",
    "NATIONAL ASSEMBLY AMENDMENTS TO THE ",
    "AMENDMENTS TO THE ",
    "ADOPTION OF PETITION REPORT ON RE-INTRODUCTION OF THE ",
    "ADOPTION OF PETITION REPORT ON RE-INTRODUCTION OF ",
    "ADOPTION OF REPORT ON PETITION ON RE-INTRODUCTION OF THE ",
    "ADOPTION OF REPORT ON PETITION ON RE-INTRODUCTION OF ",
    "ADOPTION OF REPORT ON RE-INTRODUCTION OF ",
    "APPROVAL OF MEDIATED VERSION OF THE ",
    "CONSIDERATION OF THE REPORT ON THE ",
    "CONSIDERATION OF REPORT ON SENATE AMENDMENTS TO THE ",
    "CONSIDERATION OF SENATE AMENDMENTS TO THE ",
    "CONSIDERATION OF REPORT OF THE ",
    "CONSIDERATION OF REPORT ON THE ",
    "CONSIDERATION OF THE PRESIDENT'S RESERVATIONS ON THE ",
    "CONSIDERATION OF ",
    "ADOPTION OF REPORT ON PETITION TO AMEND THE ",
    "ADOPTION OF MEDIATION COMMITTEE REPORT ON THE ",
    "ADOPTION OF REPORT ON THE ",
    "SENATE AMENDMENTS TO THE ",
    "AMENDMENTS RECOMMENDED BY H. E. THE PRESIDENT TO THE ",
    "PROCEDURE FOR DISPOSAL OF PRESIDENTIAL MEMORANDA ON THE ",
    "REDUCTION OF PUBLICATION PERIOD OF THE ",
    "SECOND READING OF THE ",
    "THIRD READING OF THE ",
    "FIRST READING OF THE ",
    "ADJOURNMENT OF DEBATE ON THE ",
    "ADOPTION OF REPORT ON RE-INTRODUCTION OF THE ",
    "PETITION ON REINTRODUCTION OF THE ",
    "PASSAGE OF THE ",
    "STATUS OF THE ",
    "STATUS OF ",
];

/// Substrings that identify non-bill titles masquerading as bills.
static EXCLUSION_PATTERNS: &[&str] = &[
    "NG-CDF",
    "STATUTORY PROVISION",
    "CONSTITUENCY",
    "BIENNIAL REPORT",
    "MESSAGE FROM THE NATIONAL ASSEMBLY",
    "APPOINTMENT OF MEMBERS TO MEDIATION COMMITTEE",
    "ADJOURNMENT OF DEBATE",
];

/// Return the canonical bill name if the title describes a bill, or None.
/// The bill a heading names, with the number and year printed after the
/// name when there are any.
fn bill_from_title(title: &str) -> Option<(String, Option<String>, Option<i32>)> {
    let mut rest = title.trim().to_string();
    let mut number = None;
    let mut year = None;
    if let Some(captures) = RE_TITLE_NUMBER.captures(&rest) {
        let house = if captures[1].to_lowercase().starts_with("senate") {
            "Senate"
        } else {
            "National Assembly"
        };
        number = Some(format!(
            "{house} Bill No. {} of {}",
            &captures[2], &captures[3]
        ));
        year = captures[3].parse().ok();
        let end = captures.get(0).map_or(rest.len(), |m| m.start());
        rest.truncate(end);
        rest = rest.trim_end().trim_end_matches(',').to_string();
        // Two headings run together: the bill is the last one named.
        if let Some(earlier) = RE_EARLIER_NUMBER.find_iter(&rest).last() {
            rest = rest[earlier.end()..].trim().to_string();
        }
    }
    if let Some(captures) = RE_TITLE_YEAR.captures(&rest) {
        year = year.or_else(|| captures[2].parse().ok());
        let start = captures.get(2).map_or(rest.len(), |m| m.start());
        rest.truncate(start);
        rest = rest.trim_end().trim_end_matches(',').to_string();
    }
    let name = bill_name_from_title(&rest)?;
    Some((name, number, year))
}

fn bill_name_from_title(title: &str) -> Option<String> {
    let upper = title.trim().to_uppercase();

    // A bill's heading ends with "BILL". One ending in "ACT" is a motion,
    // statement or petition made under an existing Act, as in "APPROVAL OF
    // SENATORS TO SERVE IN THE MANAGEMENT COMMITTEE UNDER THE PARLIAMENTARY
    // PENSIONS ACT", and is a topic, not a bill (#189).
    if !upper.ends_with("BILL") {
        return None;
    }

    // Reject table-header and non-legislative titles
    if upper.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    for pattern in EXCLUSION_PATTERNS {
        if upper.contains(pattern) {
            return None;
        }
    }

    // Strip any known stage prefix
    // Prefixes nest ("CONSIDERATION OF NATIONAL ASSEMBLY AMENDMENTS TO THE"),
    // so strip until none is left.
    let mut stripped = upper.as_str();
    while let Some(rest) = STAGE_PREFIXES.iter().find_map(|prefix| {
        stripped
            .strip_prefix("THE ")
            .unwrap_or(stripped)
            .strip_prefix(prefix)
    }) {
        stripped = rest;
    }

    // Strip leading "THE "
    let stripped = stripped.strip_prefix("THE ").unwrap_or(stripped);

    let name = title_case(stripped);

    // Reject if the name doesn't start with a letter (e.g. bare "(Amendment) Bill")
    if !name.starts_with(|c: char| c.is_alphabetic()) {
        return None;
    }

    // Reject suspiciously short names
    if name.len() < 8 {
        return None;
    }

    // Normalise spacing around bill numbers: "No.2" → "No. 2"
    let name = RE_BILL_NO_SPACING.replace_all(&name, "No. $1").to_string();

    // Normalise possessives: "Judges'" → "Judges"
    let name = name.replace("s' ", "s ").replace("'s ", "s ");

    Some(name)
}

fn title_case(s: &str) -> String {
    s.split_whitespace()
        .map(|word| {
            // Strip leading punctuation like '(' to capitalise the letter, then reattach.
            let (prefix, rest) =
                word.split_at(word.find(|c: char| c.is_alphabetic()).unwrap_or(word.len()));
            let mut chars = rest.chars();
            match chars.next() {
                None => prefix.to_string(),
                Some(first) => {
                    format!(
                        "{}{}{}",
                        prefix,
                        first.to_uppercase(),
                        chars.as_str().to_lowercase()
                    )
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn tally_contributors<'a>(
    contribs: impl Iterator<Item = &'a msingi::Contribution>,
) -> Vec<BillContributor> {
    type Key = (String, Option<String>);
    type Val<'b> = (u32, Vec<&'b str>);
    let mut map: HashMap<Key, Val<'a>> = HashMap::new();
    for c in contribs {
        if is_noise_speaker(&c.speaker_name) {
            continue;
        }
        let entry = map
            .entry((c.speaker_name.clone(), c.speaker_url.clone()))
            .or_default();
        entry.0 += 1;
        entry.1.push(c.content.as_str());
    }
    map.into_iter()
        .map(|((name, url), (speech_count, texts))| BillContributor {
            name,
            url,
            speech_count,
            contributions_text: texts.join("\n\n"),
        })
        .collect()
}

/// The member moving the motion in a debate: the first to say "I beg to
/// move", leaving out presiding officers, who put motions without being the
/// bill's mover.
fn mover_of(contributions: &[msingi::Contribution]) -> Option<BillContributorRef> {
    contributions.iter().find_map(|c| {
        let moves =
            c.content.to_lowercase().contains("beg to move") && bill_reading(&c.content).is_some();
        (moves && !is_noise_speaker(&c.speaker_name) && !cannot_move_a_bill(&c.speaker_name)).then(
            || BillContributorRef {
                name: c.speaker_name.clone(),
                url: c.speaker_url.clone(),
            },
        )
    })
}

/// The bill a heading names and what its debate says about it, or None when
/// the heading is not a bill's.
fn mention_from(
    title: &str,
    contributions: &[msingi::Contribution],
) -> Option<ExtractedBillMention> {
    let (name, title_number, title_year) = bill_from_title(title)?;
    let contrib_text: String = contributions
        .iter()
        .map(|c| c.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    // The heading's own number first; the debate's only when the heading
    // prints none.
    let key = title_number
        .as_deref()
        .and_then(BillKey::parse)
        .or_else(|| BillKey::parse(&contrib_text));
    let year = key.map(|key| key.year).or(title_year);
    Some(ExtractedBillMention {
        bill: BillRecord {
            name,
            bill_number: key.map(|key| key.printed()),
            year,
        },
        stage: stage_from_title(title).or_else(|| stage_from_text(&contrib_text)),
        section_title: title.to_string(),
        speech_count: contributions.len() as u32,
        contributors: tally_contributors(contributions.iter()),
        mover: mover_of(contributions),
    })
}

/// Walk a sitting's sections and subsections and return every bill mention found.
pub fn extract_bills(sitting: &HansardSitting) -> Vec<ExtractedBillMention> {
    let mut mentions: Vec<ExtractedBillMention> = Vec::new();
    for section in &sitting.sections {
        for subsection in &section.subsections {
            mentions.extend(mention_from(&subsection.title, &subsection.contributions));
        }
        // Archive-style flat sections carry the bill in the section type.
        if section.subsections.is_empty() {
            mentions.extend(mention_from(&section.section_type, &section.contributions));
        }
    }
    mentions
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::speakers::extract_speakers;

    fn load_sitting(path: &str) -> msingi::HansardSitting {
        let json = std::fs::read_to_string(path).unwrap_or_else(|_| panic!("cannot read {path}"));
        serde_json::from_str(&json).unwrap_or_else(|e| panic!("deserialize {path}: {e}"))
    }

    #[test]
    fn extraction_against_current_sitting() {
        let path = "/tmp/current_sitting.json";
        if !std::path::Path::new(path).exists() {
            eprintln!("skip: {path} not present");
            return;
        }
        let sitting = load_sitting(path);

        println!("\n=== SITTING: {} {} ===\n", sitting.house, sitting.date);

        let bills = extract_bills(&sitting);
        println!("── Bills found: {} ──", bills.len());
        for b in &bills {
            println!("  name:         {}", b.bill.name);
            if let Some(n) = &b.bill.bill_number {
                println!("  bill_number:  {n}");
            }
            if let Some(y) = b.bill.year {
                println!("  year:         {y}");
            }
            if let Some(mover) = &b.mover {
                println!("  mover:        {}", mover.name);
            }
            println!(
                "  stage:        {}",
                b.stage.as_deref().unwrap_or("(unknown)")
            );
            println!("  section:      {}", b.section_title);
            println!("  speeches:     {}", b.speech_count);
            println!();
        }

        let speakers = extract_speakers(&sitting);
        println!("── Speakers found: {} ──", speakers.len());
        let mut sorted = speakers.clone();
        sorted.sort_by_key(|s| s.1);
        for (sp, count) in sorted.iter().take(10) {
            println!(
                "  {:>3} speech(es)  {}{}",
                count,
                sp.name,
                sp.url
                    .as_deref()
                    .map(|u| format!("  [{u}]"))
                    .unwrap_or_default()
            );
        }
        if speakers.len() > 10 {
            println!("  ... and {} more", speakers.len() - 10);
        }
    }

    #[test]
    fn bill_name_from_subsection_title() {
        assert_eq!(
            bill_name_from_title("THE INCOME TAX (AMENDMENT) BILL"),
            Some("Income Tax (Amendment) Bill".into())
        );
        assert_eq!(
            bill_name_from_title(
                "APPROVAL OF MEDIATED VERSION OF THE NATIONAL DISASTER RISK MANAGEMENT BILL"
            ),
            Some("National Disaster Risk Management Bill".into())
        );
        assert_eq!(
            bill_name_from_title(
                "CONSIDERATION OF REPORT ON THE FOREST CONSERVATION AND MANAGEMENT (AMENDMENT) BILL"
            ),
            Some("Forest Conservation And Management (Amendment) Bill".into())
        );
        assert_eq!(
            bill_name_from_title("KILLING OF CIVILIANS IN MWINGI NORTH"),
            None
        );
    }

    #[test]
    fn a_heading_under_an_act_is_not_a_bill() {
        for heading in [
            "APPROVAL OF SENATORS TO SERVE IN THE MANAGEMENT COMMITTEE UNDER THE PARLIAMENTARY PENSIONS ACT",
            "PROPOSAL TO AMEND THE CONSUMER PROTECTION ACT",
            "NON-OPERATIONALISATION OF SECTION 49 OF THE PREVENTION OF TERRORISM ACT",
            "EXTENSION OF THE AFRICAN GROWTH AND OPPORTUNITY ACT",
        ] {
            assert_eq!(bill_from_title(heading), None, "{heading}");
        }
    }

    #[test]
    fn headings_with_a_number_or_year_after_the_name() {
        let bill = |title: &str| bill_from_title(title);
        assert_eq!(
            bill("THE ELECTIONS (AMENDMENT) (NO. 2) BILL (SENATE BILL NO. 29 OF 2024)"),
            Some((
                "Elections (Amendment) (No. 2) Bill".into(),
                Some("Senate Bill No. 29 of 2024".into()),
                Some(2024)
            ))
        );
        assert_eq!(
            bill(
                "THE ENVIRONMENTAL PROFESSIONALS INSTITUTE OF KENYA BILL (NATIONAL ASSEMBLY BILL NO.36 OF 2024)"
            ),
            Some((
                "Environmental Professionals Institute Of Kenya Bill".into(),
                Some("National Assembly Bill No. 36 of 2024".into()),
                Some(2024)
            ))
        );
        assert_eq!(
            bill("PASSAGE OF THE PLANT PROTECTION BILL (NATIONAL ASSEMBLY BILLS NO.28 OF 2025"),
            Some((
                "Plant Protection Bill".into(),
                Some("National Assembly Bill No. 28 of 2025".into()),
                Some(2025)
            ))
        );
        assert_eq!(
            bill(
                "ADOPTION OF REPORT ON RE-INTRODUCTION OF THE ELECTIONS (AMENDMENT) (NO.3) BILL SENATE BILLS NO.48 OF 2021"
            ),
            Some((
                "Elections (Amendment) (No. 3) Bill".into(),
                Some("Senate Bill No. 48 of 2021".into()),
                Some(2021)
            ))
        );
        assert_eq!(
            bill("STATUS OF MACHAKOS COUNTY APPROPRIATION BILL, 2026"),
            Some((
                "Machakos County Appropriation Bill".into(),
                None,
                Some(2026)
            ))
        );
        // Headings that only mention bills in passing stay out.
        assert_eq!(
            bill("STATUS OF CONSIDERATION OF SIX EDUCATION SECTOR BILLS"),
            None
        );
        assert_eq!(bill("BILLS"), None);
        assert_eq!(
            bill("REPORT ON CONSIDERATION OF THE NATIONAL ASSEMBLY AMENDMENTS TO THE AGRICULTURAL AND LIVESTOCK EXTENSION SERVICES BILL (SENATE BILLS NO. 12 OF 2022)")
                .map(|(name, _, _)| name),
            Some("Agricultural And Livestock Extension Services Bill".into())
        );
        assert_eq!(
            bill("CONSIDERATION OF THE NATIONAL ASSEMBLY AMENDMENTS TO THE BUSINESS LAWS (AMENDMENT) BILL, (SENATE BILLS NO. 51 OF 2024)")
                .map(|(name, _, _)| name),
            Some("Business Laws (Amendment) Bill".into())
        );
        assert_eq!(
            bill("ADOPTION OF PETITION REPORT ON RE-INTRODUCTION OF ELECTIONS (AMENDMENT) (NO.3) BILL (SENATE BILLS NO.48 OF 2021)")
                .map(|(name, _, _)| name),
            Some("Elections (Amendment) (No. 3) Bill".into())
        );
    }

    #[test]
    fn stage_from_contribution_text() {
        assert_eq!(
            stage_from_text("I beg to move that the Bill be read a Second Time."),
            Some("Second Reading".into())
        );
        assert_eq!(stage_from_text("No stage here."), None);
    }

    fn contribution(speaker: &str, content: &str) -> msingi::Contribution {
        msingi::Contribution {
            speaker_name: speaker.to_string(),
            speaker_role: None,
            speaker_url: None,
            content: content.to_string(),
            procedural_notes: Vec::new(),
        }
    }

    #[test]
    fn a_heading_naming_two_bills_is_the_last_bill_with_its_own_number() {
        let mention = mention_from(
            "THE COUNTY WARDS (EQUITABLE DEVELOPMENT) BILL (SENATE BILLS NO. 20 OF 2024) THE REFERENDUM BILL (SENATE BILLS NO. 3 OF 2026)",
            &[contribution("Sen. Cherarkey", "I support.")],
        )
        .expect("a bill");
        assert_eq!(mention.bill.name, "Referendum Bill");
        assert_eq!(
            mention.bill.bill_number.as_deref(),
            Some("Senate Bill No. 3 of 2026")
        );
    }

    #[test]
    fn a_number_in_the_debate_is_printed_the_same_way_as_one_in_the_heading() {
        let mention = mention_from(
            "THE INCOME TAX (AMENDMENT) BILL",
            &[contribution(
                "Hon. Kuria Kimani (Molo, UDA)",
                "I beg to move that the Income Tax (Amendment) Bill (National Assembly Bills No.20 of 2026) be read a Second Time.",
            )],
        )
        .expect("a bill");
        assert_eq!(
            mention.bill.bill_number.as_deref(),
            Some("National Assembly Bill No. 20 of 2026")
        );
        assert_eq!(mention.bill.year, Some(2026));
        let headed = mention_from(
            "THE HEALTH (AMENDMENT) BILL (SENATE BILLS NO.12 OF 2025)",
            &[contribution(
                "Sen. Mandago",
                "This is like National Assembly Bill No. 56 of 2024.",
            )],
        )
        .expect("a bill");
        // The heading's number wins over one the debate quotes.
        assert_eq!(
            headed.bill.bill_number.as_deref(),
            Some("Senate Bill No. 12 of 2025")
        );
    }

    #[test]
    fn the_mover_is_the_first_member_to_move_not_the_chair() {
        let mention = mention_from(
            "THE HEALTH (AMENDMENT) BILL (National Assembly Bill No. 56 of 2024)",
            &[
                contribution("The Temporary Speaker (Hon. Farah Maalim)", "Hon. Members, I beg to move that the House do resume."),
                contribution("Hon. Njeri Maina (Kirinyaga County, UDA)", "Hon. Temporary Speaker, I beg to move that the Health (Amendment) Bill be now read a Second Time."),
                contribution("Hon. Didmus Barasa (Kimilili, UDA)", "I beg to move an amendment."),
            ],
        )
        .expect("a bill");
        assert_eq!(
            mention.mover.map(|mover| mover.name),
            Some("Hon. Njeri Maina (Kirinyaga County, UDA)".to_string())
        );
        let unmoved = mention_from(
            "THE HEALTH (AMENDMENT) BILL",
            &[contribution("Hon. Speaker", "Next Order.")],
        )
        .expect("a bill");
        assert_eq!(unmoved.mover, None);
    }

    #[test]
    fn a_clause_read_a_second_time_is_not_the_bill_moved() {
        // Committee of the whole House on NA Bill No. 56 of 2024, 11 November
        // 2026: the committee's chair moves a new clause, then the Member in
        // charge moves the Third Reading.
        let mention = mention_from(
            "THE HEALTH (AMENDMENT) BILL (National Assembly Bill No. 56 of 2024)",
            &[
                contribution("Hon. (Dr) James Nyikal (Seme, ODM)", "I beg to move that the New Clause 4A be read a Second Time."),
                contribution("Hon. Njeri Maina (Kirinyaga County, UDA)", "I beg to move: THAT the proposed new Clause 4A be amended by deleting Subsection (3)."),
                contribution("Hon. Njeri Maina (Kirinyaga County, UDA)", "Hon. Temporary Speaker, I beg to move that the Health Amendment Bill (National Assembly Bill No. 56 of 2024) be now read a Third Time."),
            ],
        )
        .expect("a bill");
        assert_eq!(
            mention.mover.map(|mover| mover.name),
            Some("Hon. Njeri Maina (Kirinyaga County, UDA)".to_string())
        );
        assert_eq!(mention.stage.as_deref(), Some("Third Reading"));
        assert_eq!(
            stage_from_text("I beg to move that the Bill be now read a Second Time."),
            Some("Second Reading".into())
        );
        assert_eq!(
            stage_from_text("I beg to move that the New Clause 4A be read a Second Time."),
            None
        );
        // Sen. Omogeni, 17 March 2026.
        assert_eq!(
            stage_from_text(
                "I beg to move that, the Health Amendment Bill, Senate Bill No.12 of 2025, be read a Second Time."
            ),
            Some("Second Reading".into())
        );
    }
}
