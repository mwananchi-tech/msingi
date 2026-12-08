use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use msingi::HansardSitting;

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
}

// Matches formal bill numbers in contribution text.
// e.g. "National Assembly Bill No.20 of 2026" or "Senate Bill No. 5 of 2025"
static RE_BILL_NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(National Assembly|Senate)\s+Bill\s+No\.?\s*(\d+)\s+of\s+(\d{4})")
        .expect("invalid bill number regex")
});

// Matches reading stage in contribution text.
// e.g. "be read a Second Time"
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

static RE_READING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)be read a (First|Second|Third) Time").expect("invalid reading regex")
});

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
    if let Some(caps) = RE_READING.captures(text) {
        return Some(format!("{} Reading", title_case(&caps[1])));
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

fn extract_bill_number(text: &str) -> Option<String> {
    RE_BILL_NUMBER
        .captures(text)
        .map(|caps| caps[0].split_whitespace().collect::<Vec<_>>().join(" "))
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

/// Walk a sitting's sections and subsections and return every bill mention found.
pub fn extract_bills(sitting: &HansardSitting) -> Vec<ExtractedBillMention> {
    let mut mentions: Vec<ExtractedBillMention> = Vec::new();

    for section in &sitting.sections {
        // Check subsection titles
        for subsection in &section.subsections {
            let title = &subsection.title;

            let Some((bill_name, title_number, title_year)) = bill_from_title(title) else {
                continue;
            };

            let contrib_text: String = subsection
                .contributions
                .iter()
                .map(|c| c.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");

            let bill_number = title_number.or_else(|| extract_bill_number(&contrib_text));
            let year = bill_number
                .as_ref()
                .and_then(|n| {
                    RE_BILL_NUMBER
                        .captures(n)
                        .and_then(|c| c[3].parse::<i32>().ok())
                })
                .or(title_year);

            let sponsor = subsection.contributions.iter().find_map(|c| {
                if c.content.to_lowercase().contains("i beg to move") {
                    Some(c.speaker_name.clone())
                } else {
                    None
                }
            });

            let stage = stage_from_title(title).or_else(|| stage_from_text(&contrib_text));
            let contributors = tally_contributors(subsection.contributions.iter());

            mentions.push(ExtractedBillMention {
                bill: BillRecord {
                    name: bill_name,
                    bill_number,
                    year,
                    sponsor,
                },
                stage,
                section_title: title.clone(),
                speech_count: subsection.contributions.len() as u32,
                contributors,
            });
        }

        // Check the section_type itself (archive-style flat sections)
        if section.subsections.is_empty()
            && let Some((bill_name, title_number, title_year)) =
                bill_from_title(&section.section_type)
        {
            let contrib_text: String = section
                .contributions
                .iter()
                .map(|c| c.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");

            let bill_number = title_number.or_else(|| extract_bill_number(&contrib_text));
            let year = bill_number
                .as_ref()
                .and_then(|n| {
                    RE_BILL_NUMBER
                        .captures(n)
                        .and_then(|c| c[3].parse::<i32>().ok())
                })
                .or(title_year);

            let sponsor = section.contributions.iter().find_map(|c| {
                if c.content.contains("I beg to move") {
                    Some(c.speaker_name.clone())
                } else {
                    None
                }
            });

            let stage =
                stage_from_title(&section.section_type).or_else(|| stage_from_text(&contrib_text));
            let contributors = tally_contributors(section.contributions.iter());

            mentions.push(ExtractedBillMention {
                bill: BillRecord {
                    name: bill_name,
                    bill_number,
                    year,
                    sponsor,
                },
                stage,
                section_title: section.section_type.clone(),
                speech_count: section.contributions.len() as u32,
                contributors,
            });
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
            if let Some(s) = &b.bill.sponsor {
                println!("  sponsor:      {s}");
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

    #[test]
    fn bill_number_regex() {
        let text = "the Income Tax (Amendment) Bill (National Assembly Bill No.20 of 2026) be read";
        assert_eq!(
            extract_bill_number(text),
            Some("National Assembly Bill No.20 of 2026".into())
        );
    }
}
