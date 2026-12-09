//! Parliament of Kenya's Hansard PDFs: text extraction, the cover page, and
//! the transcript. Parliament publishes these; mzalendo re-hosts the same
//! files, so both sources read them with this module.

use std::sync::LazyLock;

use chrono::{NaiveDate, NaiveTime, Timelike};
use pdf_inspector::{MarkdownOptions, PdfOptions, process_pdf_mem_with_options};
use regex::Regex;

use serde::{Deserialize, Serialize};

// The transcript is built in the current site's shapes, which the unified
// types convert from; they are shared with the PDF reader via `transcript`.
use crate::transcript::{Contribution, HansardSection, HansardSitting, HansardSubsection};
use crate::types::House;

/// What a Hansard PDF's first page says about its sitting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct HansardPdfCover {
    pub house: House,
    pub date: NaiveDate,
    /// When the House met ("The House met at 2.30 p.m."), if printed.
    pub start_time: Option<NaiveTime>,
}

static DATE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(Monday|Tuesday|Wednesday|Thursday|Friday|Saturday|Sunday),?\s+(\d{1,2})\s*(?:st|nd|rd|th)?\s+(January|February|March|April|May|June|July|August|September|October|November|December),?\s+(\d{4})",
    )
    .expect("valid PDF date regex")
});
/// The running header on every transcript page: "June 7, 2023 NATIONAL
/// ASSEMBLY DEBATES" (Senate style) or "7th June 2023 NATIONAL ASSEMBLY
/// DEBATES" (National Assembly style).
static RUNNING_HEADER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:(January|February|March|April|May|June|July|August|September|October|November|December)\s+(\d{1,2}),\s*(\d{4})|(\d{1,2})\s*(?:st|nd|rd|th)?\s+(January|February|March|April|May|June|July|August|September|October|November|December),?\s*(\d{4}))\s+(?:NATIONAL\s+ASSEMBLY|SENATE|PARLIAMENT)\s+DEBATES",
    )
    .expect("valid running header regex")
});
static TIME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:The (?:House|Senate)|Parliament) met (?:at|in)(?:[^\n\d]{0,120}\bat)?\s+(\d{1,2})[.:](\d{2})\s*([ap])\.?m\.?",
    )
    .expect("valid PDF time regex")
});
/// The cover of a joint sitting of both Houses.
static JOINT_SITTING_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\bJOINT\s+SITTING\s+OF\s+(?:THE\s+)?NATIONAL\s+ASSEMBLY\s+AND\s+(?:THE\s+)?SENATE\b",
    )
    .expect("valid joint sitting regex")
});
static SPEAKER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?P<speaker>(?:Hon\. |Sen\.? |The (?:Deputy |Temporary )?Speaker|An Hon\. Member|The (?:Temporary )?Chairperson)[^:]{0,150}):\s*(?P<content>.*)$",
    )
    .expect("valid PDF speaker regex")
});
static MARKED_SPEAKER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\*\*(?P<speaker>(?:Hon\. |Sen\.? |The (?:Deputy |Temporary )?Speaker|An Hon\. Member|The (?:Temporary )?Chairperson)[^*:\n]{0,150})\*\*(?P<suffix>\s*\([^:*\n]{0,100}\))?(?:\*\*)?:",
    )
    .expect("valid marked speaker regex")
});
static MARKED_SPEAKER_INNER_COLON_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\*\*(?P<speaker>(?:Hon\. |Sen\.? |The (?:Deputy |Temporary )?Speaker|An Hon\. Member|The (?:Temporary )?Chairperson)[^*:\n]{0,150}):\*\*",
    )
    .expect("valid marked speaker regex")
});

static MARKED_HEADING_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\*\*(?P<heading>[A-Z][A-Z0-9 &'(),./-]{2,150})\*\*")
        .expect("valid marked heading regex")
});

// Before 2013 the National Assembly printed members as "Mr. Ogeka",
// "Dr. Khalwale" or "Prof. Mzee", and ministers by office with the name in
// brackets: "**The Assistant Minister for Energy** (Mr. Marita):". A
// question opens "**Mr. Cheserek** asked the Minister ...:-".
const OLD_TITLE: &str = r"(?:Mr|Mrs|Ms|Dr|Prof|Capt|Maj|Gen|Col|Lt|Eng|Rev|Amb)\.";
static MARKED_OLD_SPEAKER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"\*\*(?P<speaker>{OLD_TITLE}\s[^*:\n]{{1,80}}?)(?::\*\*|\*\*\s*:)"
    ))
    .expect("valid old-style marked speaker regex")
});
static MARKED_OLD_ASKED_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"\*\*(?P<speaker>{OLD_TITLE}\s[^*:\n]{{1,80}})\*\*\s+asked\b"
    ))
    .expect("valid old-style question regex")
});
// An office split over two bold runs, on one line or two:
// "**The Deputy Prime Minister and Minister for**\n**Finance** (Dr. Oburu):".
static MARKED_SPLIT_OFFICE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"\*\*(?P<first>The [^*\n]{{3,150}})\*\*[ \t]*\n?[ \t]*\*\*(?P<second>[^*\n]{{1,120}})\*\*(?P<suffix>\s*\((?:{OLD_TITLE}|Hon\.|Sen\.)\s[^():\n]{{1,80}}\)):"
    ))
    .expect("valid split office regex")
});
static MARKED_OFFICE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"\*\*(?P<office>The [^*:\n]{{3,200}})\*\*(?P<suffix>,?\s*\((?:{OLD_TITLE}|Hon\.|Sen\.)\s[^:*\n]{{1,80}}?\))(?:\*\*)?:"
    ))
    .expect("valid office regex")
});
// An office whose bold run closes inside the bracket, as in quick
// question-and-answer exchanges: "**The Counsel for the Deputy Governor
// (**Mr. Katwa Kigen):" or "**The Deputy Speaker (**Sen. Kathuri):". It
// may come mid-paragraph, right after the previous speaker's answer (#177).
static MALFORMED_MARKED_SPEAKER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"\*\*(?P<office>The [^*:(\n]{{2,200}}?)\s*\(\*\*(?P<name>(?:{OLD_TITLE}|Hon\.|Sen\.)\s[^():*\n]{{1,80}})\):"
    ))
    .expect("valid malformed marked speaker regex")
});
// The same labels once on a line of their own. A member's name is a few
// capitalised words, so "Mr. Speaker, Sir, as amended, the Motion reads:"
// is speech, not a label.
static OLD_SPEAKER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"^(?P<speaker>{OLD_TITLE}\s+(?:(?:[A-Z][\w'’.-]*|ole|arap|wa)\s*){{1,6}})\s*:\s*(?P<content>.*)$"
    ))
    .expect("valid old-style speaker regex")
});
static OFFICE_SPEAKER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"^(?P<speaker>(?:The|(?:His|Her) Excellency the) [A-Z][^:()]{{2,180}}\((?:{OLD_TITLE}|Hon\.|Sen\.)\s[^:]{{1,80}}?\))\s*:\s*(?P<content>.*)$"
    ))
    .expect("valid office speaker regex")
});

// pdf-inspector renders ordinal suffixes as HTML tags: "12<sup>th</sup>
// November 2026". Strip them before any other normalisation so date,
// heading, and speaker regexes see plain text ("12th November 2026").
static SUPERSCRIPT_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"</?su[bp]>").expect("valid sup/sub tag regex"));

#[derive(Debug, thiserror::Error)]
pub enum PdfError {
    #[error("PDF inspection failed: {0}")]
    Inspector(#[source] pdf_inspector::PdfError),
    #[error("PDF inspection task failed: {0}")]
    InspectorTask(#[source] tokio::task::JoinError),
    #[error("PDF pages require OCR: {0:?}")]
    RequiresOcr(Vec<u32>),
    #[error("PDF contains no extractable text")]
    NoExtractableText,
    #[error("Missing required PDF field: {0}")]
    MissingField(&'static str),
    #[error("Invalid PDF metadata: {0}")]
    InvalidMetadata(String),
    #[error("PDF transcript failed validation: {0}")]
    Validation(String),
}

pub async fn extract_text(pdf: Vec<u8>) -> Result<String, PdfError> {
    let result = tokio::task::spawn_blocking(move || {
        process_pdf_mem_with_options(
            &pdf,
            PdfOptions::new().markdown(MarkdownOptions {
                strip_headers_footers: true,
                ..MarkdownOptions::default()
            }),
        )
    })
    .await
    .map_err(PdfError::InspectorTask)?
    .map_err(PdfError::Inspector)?;
    if !result.pages_needing_ocr.is_empty() {
        return Err(PdfError::RequiresOcr(result.pages_needing_ocr));
    }
    let text = prepare_markdown(&result.markdown.unwrap_or_default());
    if text.trim().len() < 100 {
        return Err(PdfError::NoExtractableText);
    }
    Ok(text)
}

/// The session a sitting that started at `time` belongs to: before noon is
/// the morning sitting, before 5 p.m. the afternoon, later the evening.
///
/// A transcript's start time is the most reliable session label there is.
/// mzalendo titles the National Assembly's 9.30 a.m. Wednesday and Thursday
/// sittings "Afternoon Sitting", and Parliament's file names leave the
/// session out as often as not (#202).
pub fn session_from_start_time(time: NaiveTime) -> &'static str {
    match time.hour() {
        0..12 => "Morning Sitting",
        12..17 => "Afternoon Sitting",
        _ => "Evening Sitting",
    }
}

pub fn parse_sitting(text: &str, pdf_url: &str) -> Result<HansardSitting, PdfError> {
    let house = parse_house(text)?;
    let (date, day_of_week) = parse_date(text)?;
    let time = parse_time(text)?;
    let session_type = time.map_or("Sitting", session_from_start_time).to_owned();
    let sections = parse_sections(&extract_blocks(text));

    validate_sections(&sections)?;

    Ok(HansardSitting {
        house,
        date,
        day_of_week,
        session_type,
        time,
        summary: None,
        sentiment: None,
        pdf_url: Some(pdf_url.to_owned()),
        sections,
    })
}

/// The house, date and start time printed at the top of a Hansard PDF,
/// without parsing the transcript itself.
pub fn parse_cover(text: &str) -> Result<HansardPdfCover, PdfError> {
    let house = parse_house(text)?;
    let (date, _) = parse_date(text)?;
    let start_time = parse_time(text)?;
    Ok(HansardPdfCover {
        house,
        date,
        start_time,
    })
}

fn parse_house(text: &str) -> Result<House, PdfError> {
    // A joint sitting's cover says "JOINT SITTING OF THE NATIONAL ASSEMBLY
    // AND THE SENATE", often split over two lines, and its running header
    // may still name one House ("NATIONAL ASSEMBLY DEBATES"). Look for it
    // first, in the opening lines only, so a regular sitting that mentions a
    // past joint sitting is not taken for one.
    let opening: String = text
        .lines()
        .take(40)
        .map(clean_markdown_line)
        .collect::<Vec<_>>()
        .join(" ");
    if JOINT_SITTING_RE.is_match(&opening) {
        return Ok(House::Joint);
    }
    for line in text.lines() {
        match clean_markdown_line(line).as_str() {
            "NATIONAL ASSEMBLY" | "THE NATIONAL ASSEMBLY" => {
                return Ok(House::NationalAssembly);
            }
            "SENATE" | "THE SENATE" => return Ok(House::Senate),
            _ => {}
        }
    }
    Err(PdfError::MissingField("house"))
}

/// Parse the sitting date from the earliest calendar-consistent candidate.
///
/// Official PDFs occasionally misprint a cover-page date: the Senate morning
/// sitting of 5 August 2026 is cover-dated "Wednesday, 9th August, 2026" —
/// a Sunday — while its masthead carries the correct date. Candidates whose
/// weekday label disagrees with the calendar are skipped; the masthead date
/// then parses. If no candidate validates, the first candidate's error is
/// reported, so single-candidate behaviour is unchanged.
fn parse_date(text: &str) -> Result<(NaiveDate, String), PdfError> {
    if let Some(date) = running_header_date(text) {
        return Ok((date, weekday_name(date).to_owned()));
    }
    let mut first_invalid = None;
    for captures in DATE_RE.captures_iter(text) {
        match date_from_captures(&captures) {
            Ok(parsed) => return Ok(parsed),
            Err(error) => first_invalid = first_invalid.or(Some(error)),
        }
    }
    Err(first_invalid.unwrap_or(PdfError::MissingField("date")))
}

/// The date the running page headers carry, when they agree on one.
///
/// Parliament builds each Hansard PDF from the last one, and its cover is
/// where a stale date survives: the National Assembly's "7th June 2023 (P)"
/// is cover-dated "Tuesday, 7th June 2023" (a Wednesday) and the Senate's
/// "Thursday, 14th March, 2024 (1)" is cover-dated 29 February. The header
/// on every page is right in every such PDF seen so far, so the commonest
/// header date wins. A tie between two dates is not trusted.
fn running_header_date(text: &str) -> Option<NaiveDate> {
    let mut counts: std::collections::HashMap<NaiveDate, usize> = std::collections::HashMap::new();
    for captures in RUNNING_HEADER_RE.captures_iter(text) {
        let (month, day, year) = match captures.get(1) {
            Some(month) => (month.as_str(), &captures[2], &captures[3]),
            None => (&captures[5], &captures[4], &captures[6]),
        };
        let date = crate::dates::month_number(month).and_then(|month| {
            NaiveDate::from_ymd_opt(year.parse().ok()?, month, day.parse().ok()?)
        });
        if let Some(date) = date {
            *counts.entry(date).or_default() += 1;
        }
    }
    let mut ranked: Vec<(NaiveDate, usize)> = counts.into_iter().collect();
    ranked.sort_by_key(|&(_, count)| std::cmp::Reverse(count));
    match ranked.as_slice() {
        [] => None,
        [(date, _)] => Some(*date),
        [(date, top), (_, next), ..] => (top > next).then_some(*date),
    }
}

fn weekday_name(date: NaiveDate) -> &'static str {
    use chrono::Datelike;
    match date.weekday() {
        chrono::Weekday::Mon => "Monday",
        chrono::Weekday::Tue => "Tuesday",
        chrono::Weekday::Wed => "Wednesday",
        chrono::Weekday::Thu => "Thursday",
        chrono::Weekday::Fri => "Friday",
        chrono::Weekday::Sat => "Saturday",
        chrono::Weekday::Sun => "Sunday",
    }
}

fn date_from_captures(captures: &regex::Captures<'_>) -> Result<(NaiveDate, String), PdfError> {
    let day = captures[2]
        .parse::<u32>()
        .map_err(|error| PdfError::InvalidMetadata(error.to_string()))?;
    let month = crate::dates::month_number(&captures[3])
        .ok_or_else(|| PdfError::InvalidMetadata(captures[3].to_owned()))?;
    let year = captures[4]
        .parse::<i32>()
        .map_err(|error| PdfError::InvalidMetadata(error.to_string()))?;
    let date = NaiveDate::from_ymd_opt(year, month, day)
        .ok_or_else(|| PdfError::InvalidMetadata(captures[0].to_owned()))?;
    if !crate::dates::weekday_matches(date, &captures[1]) {
        return Err(PdfError::InvalidMetadata(format!(
            "{} was labelled {}",
            date, &captures[1]
        )));
    }
    Ok((date, captures[1].to_owned()))
}

fn parse_time(text: &str) -> Result<Option<NaiveTime>, PdfError> {
    let Some(captures) = TIME_RE.captures(text) else {
        return Ok(None);
    };
    let mut hour = captures[1]
        .parse::<u32>()
        .map_err(|error| PdfError::InvalidMetadata(error.to_string()))?;
    let minute = captures[2]
        .parse::<u32>()
        .map_err(|error| PdfError::InvalidMetadata(error.to_string()))?;
    let afternoon = captures[3].eq_ignore_ascii_case("p");
    if afternoon && hour != 12 {
        hour += 12;
    } else if !afternoon && hour == 12 {
        hour = 0;
    }
    NaiveTime::from_hms_opt(hour, minute, 0)
        .map(Some)
        .ok_or_else(|| PdfError::InvalidMetadata(captures[0].to_owned()))
}

fn extract_blocks(text: &str) -> Vec<String> {
    let pages: Vec<&str> = text.split('\u{c}').collect();
    let first_transcript_page = pages
        .iter()
        .position(|page| page.lines().any(is_sitting_start))
        .unwrap_or(0);
    let mut blocks = Vec::new();
    let mut transcript_started = false;

    for page in pages.into_iter().skip(first_transcript_page) {
        let mut current = Vec::new();
        let mut current_is_heading = false;
        let mut current_is_note = false;

        for raw_line in page.lines() {
            let cleaned = clean_markdown_line(raw_line);
            let line = cleaned.trim();
            if !transcript_started {
                if is_sitting_start(line) {
                    transcript_started = true;
                    continue;
                } else {
                    continue;
                }
            }
            if is_page_header(line) {
                continue;
            }
            if line == "th" {
                continue;
            }
            if line.starts_with("Disclaimer: The electronic version") {
                flush_block(&mut current, &mut blocks);
                current_is_heading = false;
                current_is_note = false;
                continue;
            }
            if line.is_empty() {
                flush_block(&mut current, &mut blocks);
                current_is_heading = false;
                current_is_note = false;
                continue;
            }

            let line_is_heading = is_heading(line);
            let line_starts_speaker = split_speaker(line).is_some();
            let line_starts_item = LIST_ITEM_RE.is_match(line);
            let line_starts_note =
                !line_starts_item && (line.starts_with('(') || line.starts_with('['));
            if line_starts_speaker
                || line_starts_item
                || (line_is_heading && !current_is_heading)
                || (line_starts_note && !current_is_note)
                || (current_is_heading && !line_is_heading)
            {
                flush_block(&mut current, &mut blocks);
                current_is_heading = false;
                current_is_note = false;
            }

            if current.is_empty() {
                current_is_heading = line_is_heading;
                current_is_note = line_starts_note;
            }
            current.push(line.to_owned());

            if current_is_note && (line.ends_with(')') || line.ends_with(']')) {
                flush_block(&mut current, &mut blocks);
                current_is_note = false;
            }
        }
        flush_block(&mut current, &mut blocks);
    }

    blocks
}

fn is_page_header(line: &str) -> bool {
    line.chars()
        .next()
        .is_some_and(|value| value.is_ascii_digit())
        && line.contains("Debates")
}

fn is_sitting_start(line: &str) -> bool {
    [
        "The House met at",
        "The House met in",
        "The Senate met at",
        "The Senate met in",
        // A joint sitting of both Houses: "(Parliament met at 2.52 p.m. in
        // the National Assembly Chamber)".
        "Parliament met at",
        "Parliament met in",
    ]
    .iter()
    .any(|marker| line.contains(marker))
}

fn flush_block(current: &mut Vec<String>, blocks: &mut Vec<String>) {
    if !current.is_empty() {
        blocks.push(normalize(&current.join(" ")));
        current.clear();
    }
}

fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn prepare_markdown(markdown: &str) -> String {
    // A label's closing bracket and colon set in bold on their own, as in
    // "**The Speaker** (Hon. Kingi**):**", reads as the plain "(Hon. Kingi):".
    let markdown = markdown.replace("**):**", "):");
    let without_superscript_tags = SUPERSCRIPT_TAG_RE.replace_all(&markdown, "");
    let with_split_offices = MARKED_SPLIT_OFFICE_RE
        .replace_all(
            &without_superscript_tags,
            "\n${first} ${second}${suffix}:\n",
        )
        .into_owned();
    let with_offices = MARKED_OFFICE_RE
        .replace_all(&with_split_offices, "\n${office}${suffix}:\n")
        .into_owned();
    let with_old_questions = MARKED_OLD_ASKED_RE
        .replace_all(&with_offices, "\n${speaker}:\nasked")
        .into_owned();
    let with_old_speakers = MARKED_OLD_SPEAKER_RE
        .replace_all(&with_old_questions, "\n${speaker}:\n")
        .into_owned();
    let with_malformed_speakers = MALFORMED_MARKED_SPEAKER_RE
        .replace_all(&with_old_speakers, "\n${office} (${name}):\n")
        .into_owned();
    let with_inner_colons = MARKED_SPEAKER_INNER_COLON_RE
        .replace_all(&with_malformed_speakers, "\n${speaker}:\n")
        .into_owned();
    let with_speaker_boundaries = MARKED_SPEAKER_RE
        .replace_all(&with_inner_colons, "\n${speaker}${suffix}:\n")
        .into_owned();
    let with_heading_boundaries = MARKED_HEADING_RE
        .replace_all(&with_speaker_boundaries, "\n${heading}\n")
        .into_owned();
    with_heading_boundaries
        .lines()
        .map(clean_markdown_line)
        .collect::<Vec<_>>()
        .join("\n")
}

fn clean_markdown_line(line: &str) -> String {
    line.trim_start_matches('#')
        .trim()
        .replace("**", "")
        .replace('*', "")
}

/// A bill's number printed after its name in a heading, in the House's
/// mixed case: "THE ELECTIONS (AMENDMENT) (NO. 2) BILL (Senate Bill No. 29 of
/// 2024)".
static HEADING_BILL_NUMBER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(?P<name>.*\bBILLS?),?\s*\((?:National\s+Assembly|Senate)\s+Bills?\s+No\.?\s*\d+\s+of\s+\d{4}\)$",
    )
    .expect("valid heading bill number regex")
});

fn is_heading(text: &str) -> bool {
    // The number after a bill's name is printed in mixed case; the name
    // decides.
    if let Some(captures) = HEADING_BILL_NUMBER_RE.captures(text.trim()) {
        let name = &captures["name"];
        return (name.ends_with("BILL") || name.ends_with("BILLS")) && is_heading(name);
    }
    let letters: Vec<char> = text.chars().filter(|value| value.is_alphabetic()).collect();
    if letters.len() < 3
        || letters.iter().any(|value| value.is_lowercase())
        || text.len() > 190
        || text.ends_with('.')
    {
        return false;
    }
    text.split_whitespace().count() >= 2 || is_major_heading(text)
}

fn is_major_heading(text: &str) -> bool {
    matches!(
        text,
        "PRAYER"
            | "PRAYERS"
            | "QUORUM"
            | "COMMUNICATION FROM THE CHAIR"
            | "COMMUNICATIONS FROM THE CHAIR"
            | "MESSAGES"
            | "PETITION"
            | "PETITIONS"
            | "PAPERS"
            | "PAPERS LAID"
            | "NOTICES OF MOTION"
            | "NOTICES OF MOTIONS"
            | "QUESTIONS AND STATEMENTS"
            | "PROCEDURAL MOTIONS"
            | "STATEMENT"
            | "STATEMENTS"
            | "MOTION"
            | "MOTIONS"
            | "BILL"
            | "BILLS"
            | "COMMITTEE OF THE WHOLE"
            | "COMMITTEE OF THE WHOLE HOUSE"
            | "ADJOURNMENT"
            // A joint sitting's address by the President.
            | "PRESIDENTIAL ADDRESS"
    )
}

fn split_speaker(text: &str) -> Option<(&str, &str)> {
    let captures = SPEAKER_RE
        .captures(text)
        .or_else(|| OLD_SPEAKER_RE.captures(text))
        .or_else(|| OFFICE_SPEAKER_RE.captures(text))?;
    let speaker = captures.name("speaker")?.as_str().trim();
    // Speech that opens with a title and has a colon later, such as "Hon.
    // Members, the results are as follows:", is not a label. A label never
    // runs on into a clause after a comma or past a question or exclamation.
    if NOT_A_LABEL_RE.is_match(speaker) {
        return None;
    }
    Some((speaker, captures.name("content")?.as_str().trim()))
}

static NOT_A_LABEL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r",\s+[a-z]|[?!]\s").expect("valid not-a-label regex"));

// A numbered or lettered item, as in "(a) by deleting subclause (2)" or
// "(iv) the Controller of Budget": part of the speech, though it opens with a
// bracket the way a procedural note such as "(Applause)" does (#40).
static LIST_ITEM_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\((?:\d{1,3}|[a-z]{1,3}|[ivxlIVXL]{1,6}|[A-Z])\)(?:\s|$)")
        .expect("valid list item regex")
});

fn is_procedural_note(text: &str) -> bool {
    !LIST_ITEM_RE.is_match(text)
        && ((text.starts_with('(') && text.ends_with(')'))
            || (text.starts_with('[') && text.ends_with(']')))
}

/// Whether a block is only a date, like a page header's "Thursday, 9th
/// November 2023", with nothing else around it.
fn is_bare_date(block: &str) -> bool {
    DATE_RE.find(block).is_some_and(|date| {
        block[..date.start()].trim().is_empty() && block[date.end()..].trim().is_empty()
    })
}

fn parse_sections(blocks: &[String]) -> Vec<HansardSection> {
    let mut sections = Vec::new();
    let mut section: Option<HansardSection> = None;
    let mut subsection: Option<HansardSubsection> = None;
    let mut contribution: Option<Contribution> = None;

    for block in blocks {
        // A page's running header: the bare date or "THE HANSARD". Speech
        // that mentions a date, as in "the House stands adjourned until
        // Tuesday, 14th November 2023", is kept.
        if block == "THE HANSARD" || is_bare_date(block) {
            continue;
        }
        if is_heading(block) {
            flush_contribution(&mut contribution, &mut subsection, &mut section);
            if is_major_heading(block) {
                flush_subsection(&mut subsection, &mut section);
                if let Some(previous) = section.take() {
                    sections.push(previous);
                }
                section = Some(HansardSection {
                    section_type: block.clone(),
                    subsections: Vec::new(),
                    contributions: Vec::new(),
                });
            } else if section.is_some() {
                flush_subsection(&mut subsection, &mut section);
                subsection = Some(HansardSubsection {
                    title: block.clone(),
                    contributions: Vec::new(),
                });
            } else {
                section = Some(HansardSection {
                    section_type: block.clone(),
                    subsections: Vec::new(),
                    contributions: Vec::new(),
                });
            }
            continue;
        }

        if let Some((speaker_name, content)) = split_speaker(block) {
            flush_contribution(&mut contribution, &mut subsection, &mut section);
            contribution = Some(Contribution {
                speaker_name: speaker_name.to_owned(),
                speaker_url: None,
                content: content.to_owned(),
                procedural_notes: Vec::new(),
            });
            continue;
        }

        let active = contribution.get_or_insert_with(|| Contribution {
            speaker_name: String::new(),
            speaker_url: None,
            content: String::new(),
            procedural_notes: Vec::new(),
        });
        if is_procedural_note(block) {
            active.procedural_notes.push(block.clone());
        } else {
            if !active.content.is_empty() {
                active.content.push_str("\n\n");
            }
            active.content.push_str(block);
        }
    }

    flush_contribution(&mut contribution, &mut subsection, &mut section);
    flush_subsection(&mut subsection, &mut section);
    if let Some(section) = section {
        sections.push(section);
    }
    sections
}

fn flush_contribution(
    contribution: &mut Option<Contribution>,
    subsection: &mut Option<HansardSubsection>,
    section: &mut Option<HansardSection>,
) {
    let Some(contribution) = contribution.take() else {
        return;
    };
    let section = section.get_or_insert_with(|| HansardSection {
        section_type: "OPENING".to_owned(),
        subsections: Vec::new(),
        contributions: Vec::new(),
    });
    if let Some(subsection) = subsection {
        subsection.contributions.push(contribution);
    } else {
        section.contributions.push(contribution);
    }
}

fn flush_subsection(
    subsection: &mut Option<HansardSubsection>,
    section: &mut Option<HansardSection>,
) {
    if let Some(subsection) = subsection.take()
        && let Some(section) = section
    {
        section.subsections.push(subsection);
    }
}

fn validate_sections(sections: &[HansardSection]) -> Result<(), PdfError> {
    if sections.is_empty() {
        return Err(PdfError::Validation("no sections were parsed".to_owned()));
    }
    let contributions = sections.iter().flat_map(|section| {
        section.contributions.iter().chain(
            section
                .subsections
                .iter()
                .flat_map(|subsection| subsection.contributions.iter()),
        )
    });
    if !contributions
        .into_iter()
        .any(|contribution| !contribution.content.trim().is_empty())
    {
        return Err(PdfError::Validation(
            "no contribution content was parsed".to_owned(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
                    NATIONAL ASSEMBLY
                     THE HANSARD

                    20th August 2026
20th August 2026          National Assembly Debates          1

                     THE HANSARD
                  Thursday, 20th August 2026

                   The House met at 2.30 p.m.

       [The Deputy Speaker (Hon. Gladys Boss) in the Chair]

                             PRAYERS

       Hon. Deputy Speaker: First Order.

                            PETITIONS

                COMPLIANCE WITH STATUTORY OBLIGATIONS

       Hon. Deputy Speaker: Hon. Members, this is the first
paragraph of the Petition.

                         (Several Members entered the
                          Chamber and took their seats)

       Hon. Example Member (Example, TEST): I support this
Petition.

 Disclaimer: The electronic version of the Official Hansard Report is for information
 purposes only. A certified copy can be obtained from the Hansard Editor.
20th August 2026          National Assembly Debates          2

       My contribution continues on the next page.

                            ADJOURNMENT

       Hon. Deputy Speaker: The House stands adjourned.
"#;

    #[test]
    fn parses_pdf_text_into_the_existing_sitting_shape() {
        let sitting = parse_sitting(SAMPLE, "https://parliament.go.ke/hansard.pdf").unwrap();

        assert_eq!(sitting.house, House::NationalAssembly);
        assert_eq!(sitting.date.to_string(), "2026-08-20");
        assert_eq!(sitting.day_of_week, "Thursday");
        assert_eq!(sitting.session_type, "Afternoon Sitting");
        assert_eq!(sitting.time.unwrap().to_string(), "14:30:00");
        assert_eq!(sitting.sections.len(), 4);
        assert_eq!(sitting.sections[2].section_type, "PETITIONS");
        assert_eq!(
            sitting.sections[2].subsections[0].title,
            "COMPLIANCE WITH STATUTORY OBLIGATIONS"
        );
        let contributions = &sitting.sections[2].subsections[0].contributions;
        assert_eq!(contributions.len(), 2);
        assert_eq!(contributions[0].speaker_name, "Hon. Deputy Speaker");
        assert_eq!(contributions[0].procedural_notes.len(), 1);
        assert!(
            contributions[1]
                .content
                .contains("continues on the next page")
        );
    }

    #[test]
    fn rejects_structurally_empty_transcripts() {
        let text = "NATIONAL ASSEMBLY\nThursday, 20th August 2026\nThe House met at 2.30 p.m.";
        assert!(matches!(
            parse_sitting(text, "https://parliament.go.ke/empty.pdf"),
            Err(PdfError::Validation(_))
        ));
    }

    #[test]
    fn recognizes_senate_speakers_and_plural_notices_heading() {
        assert_eq!(
            split_speaker("Sen. Example Member: Thank you.").unwrap(),
            ("Sen. Example Member", "Thank you.")
        );
        assert!(is_major_heading("NOTICES OF MOTIONS"));
        for heading in [
            "PRAYER",
            "PAPERS LAID",
            "PETITION",
            "STATEMENTS",
            "MOTION",
            "COMMUNICATIONS FROM THE CHAIR",
            "COMMITTEE OF THE WHOLE",
        ] {
            assert!(is_major_heading(heading), "missing heading: {heading}");
        }
    }

    #[test]
    fn parses_senate_house_and_chamber_time() {
        let text = "THE SENATE\nThursday, 20th August 2026\n\
            The House met in the Senate Chamber, Parliament Buildings, at 2.33 p.m.\n\
            THE NATIONAL ASSEMBLY";

        assert_eq!(parse_house(text).unwrap(), House::Senate);
        assert_eq!(parse_time(text).unwrap().unwrap().to_string(), "14:33:00");
    }

    #[test]
    fn prepares_markdown_speaker_boundaries() {
        let markdown = "Opening. **Hon. First Member** (Place, PARTY): First. \
            **Hon. Deputy Speaker:** Second. **PAPERS** **Sen Cherarkey:** Third. \
            **The Speaker (**Hon. Kingi): Fourth.";

        assert_eq!(
            prepare_markdown(markdown),
            "Opening.\nHon. First Member (Place, PARTY):\nFirst.\nHon. Deputy Speaker:\nSecond.\nPAPERS\n\nSen Cherarkey:\nThird.\nThe Speaker (Hon. Kingi):\nFourth."
        );
    }

    #[tokio::test]
    async fn rejects_non_pdf_downloads_before_running_the_extractor() {
        assert!(matches!(
            extract_text(b"<html>not a pdf</html>".to_vec()).await,
            Err(PdfError::Inspector(_))
        ));
    }

    #[tokio::test]
    async fn parses_hansard_pdf_with_superscript_ordinals() {
        // Mzalendo's Hansard PDFs render ordinal suffixes as HTML tags
        // ("12<sup>th</sup> November 2026"). Saved from document/3301; before
        // the sup-tag strip these failed with "Missing required PDF field:
        // date".
        let bytes = std::fs::read(
            "fixtures/current/hansard_pdf_superscript_ordinals_national_assembly.pdf",
        )
        .expect("fixture PDF must be readable");
        let text = extract_text(bytes).await.unwrap();
        let sitting = parse_sitting(&text, "https://mzalendo.com/source.pdf").unwrap();

        assert_eq!(sitting.house, House::NationalAssembly);
        assert_eq!(sitting.date.to_string(), "2026-11-12");
        assert_eq!(sitting.day_of_week, "Thursday");
        assert!(
            sitting
                .sections
                .iter()
                .flat_map(|section| {
                    section.contributions.iter().chain(
                        section
                            .subsections
                            .iter()
                            .flat_map(|sub| sub.contributions.iter()),
                    )
                })
                .any(|contribution| !contribution.content.trim().is_empty())
        );
    }

    #[tokio::test]
    async fn parses_senate_hansard_pdf_without_picking_up_a_body_date() {
        // Saved from document/3165: the header date is wrapped in <sup> tags,
        // so DATE_RE used to skip it and capture a stray date from the body,
        // which then failed listing-identity validation in the scraper.
        let bytes = std::fs::read("fixtures/current/hansard_pdf_superscript_ordinals_senate.pdf")
            .expect("fixture PDF must be readable");
        let text = extract_text(bytes).await.unwrap();
        let sitting = parse_sitting(&text, "https://mzalendo.com/source.pdf").unwrap();

        assert_eq!(sitting.house, House::Senate);
        assert_eq!(sitting.date.to_string(), "2026-07-15");
        assert_eq!(sitting.day_of_week, "Wednesday");
    }

    #[tokio::test]
    async fn reads_the_cover_without_the_transcript() {
        let bytes = std::fs::read("fixtures/current/hansard_pdf_superscript_ordinals_senate.pdf")
            .expect("fixture PDF must be readable");
        let text = extract_text(bytes).await.unwrap();
        let cover = parse_cover(&text).unwrap();
        let sitting = parse_sitting(&text, "https://mzalendo.com/source.pdf").unwrap();

        assert_eq!(cover.house, House::Senate);
        assert_eq!(cover.date, sitting.date);
        assert_eq!(cover.start_time, sitting.time);
        assert!(cover.start_time.is_some());
    }

    #[tokio::test]
    async fn joint_sittings_are_read_as_joint() {
        // The State of the Nation address, 9 November 2023: "PARLIAMENT OF
        // KENYA / JOINT SITTING OF THE NATIONAL / ASSEMBLY AND THE SENATE",
        // and "Parliament met at 2.52 p.m.".
        let bytes = std::fs::read("fixtures/parliament/hansard_pdf_joint_sitting_2023.pdf")
            .expect("fixture PDF must be readable");
        let text = extract_text(bytes).await.unwrap();
        let cover = parse_cover(&text).unwrap();
        assert_eq!(cover.house, House::Joint);
        assert_eq!(cover.date.to_string(), "2023-11-09");
        assert_eq!(
            cover.start_time,
            NaiveTime::from_hms_opt(14, 52, 0),
            "\"Parliament met at 2.52 p.m.\" is the start time"
        );
        let sitting = parse_sitting(&text, "https://www.parliament.go.ke/x.pdf").unwrap();
        assert_eq!(sitting.house, House::Joint);
        assert!(!sitting.sections.is_empty());

        // 29 September 2022: the running header says "NATIONAL ASSEMBLY
        // DEBATES", but the cover is a joint sitting's.
        let bytes = std::fs::read("fixtures/parliament/hansard_pdf_joint_sitting_2022.pdf")
            .expect("fixture PDF must be readable");
        let text = extract_text(bytes).await.unwrap();
        let cover = parse_cover(&text).unwrap();
        assert_eq!(cover.house, House::Joint);
        assert_eq!(cover.date.to_string(), "2022-09-29");
        assert_eq!(cover.start_time, NaiveTime::from_hms_opt(15, 5, 0));
        let sitting = parse_sitting(&text, "https://www.parliament.go.ke/y.pdf").unwrap();
        assert_eq!(sitting.house, House::Joint);
        assert_eq!(sitting.session_type, "Afternoon Sitting");
    }

    #[tokio::test]
    async fn a_joint_sitting_keeps_the_presidents_address_and_dated_speech() {
        let bytes = std::fs::read("fixtures/parliament/hansard_pdf_joint_sitting_2023.pdf")
            .expect("fixture PDF must be readable");
        let text = extract_text(bytes).await.unwrap();
        let sitting = parse_sitting(&text, "https://www.parliament.go.ke/x.pdf").unwrap();

        // "His Excellency the President (Hon. (Dr) William Ruto):" names the
        // speaker, and the address is a section of its own.
        let address = sitting
            .sections
            .iter()
            .find(|section| section.section_type == "PRESIDENTIAL ADDRESS")
            .expect("a PRESIDENTIAL ADDRESS section");
        let speech = &address.subsections[0].contributions[0];
        assert_eq!(
            speech.speaker_name,
            "His Excellency the President (Hon. (Dr) William Ruto)"
        );
        assert!(
            speech
                .content
                .starts_with("Thank you very much, Hon. Members.")
        );
        assert!(speech.content.len() > 40_000);

        // The Speakers' closing turns name the next sitting's date, and are
        // kept rather than read as a page header.
        let adjournment = sitting
            .sections
            .iter()
            .find(|section| section.section_type == "ADJOURNMENT")
            .expect("an ADJOURNMENT section");
        assert!(adjournment.contributions.iter().any(|c| c.speaker_name
            == "The Speaker of the Senate (Hon. Amason Kingi)"
            && c.content.contains("Hon. Members, please, be upstanding.")));
        assert!(adjournment.contributions.iter().any(|c| {
            c.content
                .contains("stands adjourned until Tuesday, 14th November 2023")
        }));
    }

    #[test]
    fn only_a_bare_date_is_a_page_header() {
        assert!(is_bare_date("Thursday, 9th November 2023"));
        assert!(is_bare_date(" Tuesday, 14th November, 2023 "));
        assert!(!is_bare_date(
            "Hon. Members, the National Assembly now stands adjourned until Tuesday, 14th November 2023 at 2.30 p.m."
        ));
    }

    #[test]
    fn a_regular_sitting_is_not_a_joint_one() {
        assert_eq!(
            parse_house("NATIONAL ASSEMBLY\nTHE HANSARD\nThe House met at 2.30 p.m.").unwrap(),
            House::NationalAssembly
        );
    }

    fn contributions(sitting: &HansardSitting) -> Vec<&Contribution> {
        sitting
            .sections
            .iter()
            .flat_map(|section| {
                section.contributions.iter().chain(
                    section
                        .subsections
                        .iter()
                        .flat_map(|subsection| subsection.contributions.iter()),
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn parses_speakers_in_a_1995_national_assembly_hansard() {
        // From hansardna.parliament.go.ke: "Hansard Report - Wednesday, 26
        // April , 1995(A)". Members are "Mr. Ogeka", ministers are named by
        // office, and questions open "Mr. Cheserek asked the Minister".
        let bytes = std::fs::read("fixtures/current/hansard_pdf_national_assembly_1995.pdf")
            .expect("fixture PDF must be readable");
        let text = extract_text(bytes).await.unwrap();
        let sitting = parse_sitting(&text, "https://hansardna.parliament.go.ke/x").unwrap();
        assert_eq!(sitting.date.to_string(), "1995-04-26");
        assert_eq!(sitting.session_type, "Morning Sitting");

        let contributions = contributions(&sitting);
        let named = contributions
            .iter()
            .filter(|c| !c.speaker_name.is_empty())
            .count();
        assert!(named >= 130, "only {named} named contributions");
        let spoke = |speaker: &str, opening: &str| {
            contributions
                .iter()
                .any(|c| c.speaker_name == speaker && c.content.starts_with(opening))
        };
        assert!(spoke("Mr. Cheserek", "asked the Minister of State"));
        assert!(spoke("Mr. Speaker", "Mr. Ndilinge is not here?"));
        assert!(spoke(
            "The Assistant Minister for Energy (Mr. Marita)",
            "Mr. Speaker, sir, I beg to reply."
        ));
        assert!(spoke("Mr. Ogeka", "Mr. Speaker, Sir, without defeating"));
        assert!(
            contributions
                .iter()
                .all(|c| !c.speaker_name.contains(", Sir"))
        );
    }

    #[tokio::test]
    async fn parses_speakers_in_a_2009_national_assembly_hansard() {
        // "Hansard Report - Thursday, 26 November, 2009": offices split over
        // two bold runs, and "The Temporary Deputy Chairman (Prof. Kaloki)".
        let bytes = std::fs::read("fixtures/current/hansard_pdf_national_assembly_2009.pdf")
            .expect("fixture PDF must be readable");
        let text = extract_text(bytes).await.unwrap();
        let sitting = parse_sitting(&text, "https://hansardna.parliament.go.ke/x").unwrap();
        assert_eq!(sitting.date.to_string(), "2009-11-26");

        let contributions = contributions(&sitting);
        let named = contributions
            .iter()
            .filter(|c| !c.speaker_name.is_empty())
            .count();
        assert!(named >= 340, "only {named} named contributions");
        let speakers: std::collections::HashSet<&str> = contributions
            .iter()
            .map(|c| c.speaker_name.as_str())
            .collect();
        for speaker in [
            "Mr. Olago",
            "Dr. Khalwale",
            "The Temporary Deputy Chairman (Prof. Kaloki)",
            "The Deputy Prime Minister and Minister for Finance (Mr. Kenyatta)",
            "The Assistant Minister, Ministry of State for Provincial Administration and Internal Security (Mr. Ojode)",
            "Mr. Warugongo",
        ] {
            assert!(speakers.contains(speaker), "missing {speaker}");
        }
    }

    #[tokio::test]
    async fn keeps_numbered_items_in_the_speech() {
        // The 2009 sitting's Committee of the Whole House reads amendments
        // item by item: "(a) by deleting paragraph (a) of subsection (2)".
        let bytes = std::fs::read("fixtures/current/hansard_pdf_national_assembly_2009.pdf")
            .expect("fixture PDF must be readable");
        let text = extract_text(bytes).await.unwrap();
        let sitting = parse_sitting(&text, "https://hansardna.parliament.go.ke/x").unwrap();
        let contributions = contributions(&sitting);

        let filed_as_notes: Vec<&str> = contributions
            .iter()
            .flat_map(|c| c.procedural_notes.iter())
            .map(String::as_str)
            .filter(|note| LIST_ITEM_RE.is_match(note))
            .collect();
        assert!(
            filed_as_notes.is_empty(),
            "items filed as notes: {filed_as_notes:?}"
        );
        assert!(contributions.iter().any(|c| {
            c.content
                .contains("(a) by deleting paragraph (a) of subsection (2)")
        }));
    }

    #[test]
    fn tells_numbered_items_from_procedural_notes() {
        assert!(is_procedural_note("(Applause)"));
        assert!(is_procedural_note("(Question put and agreed to)"));
        assert!(is_procedural_note(
            "[The Speaker (Hon. Kingi) left the Chair]"
        ));
        assert!(!is_procedural_note("(b) by deleting sub-clause (2)"));
        assert!(!is_procedural_note("(iv) the Controller of Budget (CoB)"));
        assert!(!is_procedural_note(
            "(12) Hon. James Namatsi, Speaker. (Applause)"
        ));
    }

    #[test]
    fn a_bill_heading_may_print_its_number_in_mixed_case() {
        assert!(is_heading(
            "THE ELECTIONS (AMENDMENT) (NO. 2) BILL (Senate Bill No. 29 of 2024)"
        ));
        assert!(is_heading(
            "CONSIDERATION OF REPORT ON SENATE AMENDMENTS TO THE ELECTIONS (AMENDMENT) (NO. 2) BILL (Senate Bill No. 29 of 2024)"
        ));
        assert!(is_heading(
            "THE PLANT PROTECTION BILL, (National Assembly Bills No.28 of 2025)"
        ));
        // Speech that names a bill and its number stays speech.
        assert!(!is_heading(
            "I beg to move the Elections (Amendment) (No. 2) Bill (Senate Bill No. 29 of 2024)"
        ));
        assert!(!is_heading("the Bill (Senate Bill No. 29 of 2024)"));
    }

    #[test]
    fn older_speaker_labels_are_told_apart_from_speech() {
        assert_eq!(
            split_speaker("Mr. Ogeka: Thank you, Mr. Speaker."),
            Some(("Mr. Ogeka", "Thank you, Mr. Speaker."))
        );
        assert_eq!(
            split_speaker("Mr. ole Ntimama: On a point of order."),
            Some(("Mr. ole Ntimama", "On a point of order."))
        );
        assert_eq!(
            split_speaker("The Assistant Minister for Energy (Mr. Marita): I beg to reply."),
            Some((
                "The Assistant Minister for Energy (Mr. Marita)",
                "I beg to reply."
            ))
        );
        assert_eq!(
            split_speaker("The Temporary Deputy Speaker (Hon. Cheboi): Order, Members!"),
            Some((
                "The Temporary Deputy Speaker (Hon. Cheboi)",
                "Order, Members!"
            ))
        );
        // Speech that happens to open with a title and hold a colon.
        assert_eq!(
            split_speaker("Mr. Speaker, Sir, as amended, the Motion will read as follows: THAT"),
            None
        );
        assert_eq!(
            split_speaker("Mr. Mbui asked the Minister for Local Government:-"),
            None
        );
    }

    #[test]
    fn splits_turns_whose_label_closes_its_bold_inside_the_bracket() {
        // The Senate's impeachment hearing of 14 March 2024 (#177): each
        // question follows the witness's answer on the same line, and the
        // bold run of counsel's label ends inside the bracket.
        let markdown = "**Mr. David Haggai Oyagi**: Yes, I know. **The Counsel for the Deputy Governor (**Mr. Katwa Kigen): Since when? **Mr. David Haggai Oyagi**: This morning. **The Deputy Speaker (**Sen. Kathuri): Order! **The Speaker** (Hon. Kingi)**:** Counsel, proceed. **The Senate Majority Leader** (Sen. Cheruiyot): Thank you. **The Temporary Chairperson** (Sen. Mumma): Proceed. **The Speaker** (Hon. Kingi**):** Next Order. **The Temporary Chairperson** (Sen. Wakili Sigei): Hon. Members, the results are as follows: AYES 32. **The Speaker** (Hon. Kingi): Hon. Cabinet Secretary, proceed. **The Cabinet Secretary for Interior and National Administration**, (Hon. (Prof.) (Kithure Kindiki): Mr. Speaker, Sir.";
        let text = prepare_markdown(markdown);
        let blocks: Vec<String> = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();
        let sections = parse_sections(&blocks);
        let turns: Vec<(&str, &str)> = sections
            .iter()
            .flat_map(|section| section.contributions.iter())
            .map(|c| (c.speaker_name.as_str(), c.content.as_str()))
            .collect();
        assert_eq!(
            turns,
            vec![
                ("Mr. David Haggai Oyagi", "Yes, I know."),
                (
                    "The Counsel for the Deputy Governor (Mr. Katwa Kigen)",
                    "Since when?"
                ),
                ("Mr. David Haggai Oyagi", "This morning."),
                ("The Deputy Speaker (Sen. Kathuri)", "Order!"),
                ("The Speaker (Hon. Kingi)", "Counsel, proceed."),
                ("The Senate Majority Leader (Sen. Cheruiyot)", "Thank you."),
                ("The Temporary Chairperson (Sen. Mumma)", "Proceed."),
                ("The Speaker (Hon. Kingi)", "Next Order."),
                (
                    "The Temporary Chairperson (Sen. Wakili Sigei)",
                    "Hon. Members, the results are as follows: AYES 32."
                ),
                (
                    "The Speaker (Hon. Kingi)",
                    "Hon. Cabinet Secretary, proceed."
                ),
                (
                    "The Cabinet Secretary for Interior and National Administration, (Hon. (Prof.) (Kithure Kindiki)",
                    "Mr. Speaker, Sir."
                ),
            ]
        );
    }

    #[test]
    fn prepare_markdown_strips_superscript_html_tags() {
        assert_eq!(
            prepare_markdown("12<sup>th</sup> November 2026"),
            "12th November 2026"
        );
        assert_eq!(prepare_markdown("H<sub>2</sub>O"), "H2O");
    }

    #[test]
    fn parse_date_skips_cover_page_typos_and_uses_the_masthead_date() {
        // The official Senate PDF for the morning sitting of 5 August 2026 is
        // cover-dated "Wednesday, 9th August, 2026" — a Sunday — while its
        // masthead carries the correct date.
        let text = "Wednesday, 9th August, 2026 at 9.30 a.m.\n\
                    THE HANSARD\n\
                    Wednesday, 5th August 2026\n\
                    The House met in the Senate Chamber, Parliament Buildings, at 9.32a.m.";
        let (date, day_of_week) = parse_date(text).unwrap();
        assert_eq!(date.to_string(), "2026-08-05");
        assert_eq!(day_of_week, "Wednesday");
    }

    #[test]
    fn the_running_header_date_beats_a_stale_cover() {
        // Parliament's "Thursday, 14th March, 2024 at 2.30 p.m. (1)" Senate
        // PDF: the cover kept the 29 February template's date, the pages say
        // 14 March, and the transcript is 14 March's.
        let text = "THE SENATE\nTHE HANSARD\nThursday, 29th February, 2024\n\
                    The House met at 2.30 p.m.\n\u{c}\
                    March 14, 2024 SENATE DEBATES 2\nbody\n\u{c}\
                    March 14, 2024 SENATE DEBATES 3\nbody\n\u{c}\
                    March 14, 2024 SENATE DEBATES 4\nnext sitting on Thursday, 21st March, 2024";
        let (date, day_of_week) = parse_date(text).unwrap();
        assert_eq!(date.to_string(), "2024-03-14");
        assert_eq!(day_of_week, "Thursday");
        // The National Assembly's header puts the day first.
        let text = "Tuesday, 7th June 2023\n7th June 2023 NATIONAL ASSEMBLY DEBATES 2\n\
                    7th June 2023 NATIONAL ASSEMBLY DEBATES 3";
        assert_eq!(parse_date(text).unwrap().0.to_string(), "2023-06-07");
    }

    #[test]
    fn headers_that_disagree_evenly_fall_back_to_the_cover() {
        let text = "Wednesday, 5th August 2026\n\
                    August 5, 2026 SENATE DEBATES 2\nAugust 6, 2026 SENATE DEBATES 3";
        assert_eq!(parse_date(text).unwrap().0.to_string(), "2026-08-05");
    }

    #[test]
    fn parse_date_reports_the_first_candidate_when_none_validate() {
        let text = "Friday, 9th August 2026"; // 9 August 2026 is a Sunday.
        assert!(matches!(
            parse_date(text),
            Err(PdfError::InvalidMetadata(_))
        ));
        assert!(matches!(
            parse_date("no date in this text"),
            Err(PdfError::MissingField("date"))
        ));
    }
}
