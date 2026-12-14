//! Which bill a Hansard heading is about.
//!
//! A bill's name is not its identity. "Health (Amendment) Bill" is the title
//! of a Senate bill of 2025 and of a National Assembly bill of 2024, and the
//! Division of Revenue Bill comes back every year. Storing bills by name put
//! every bill of one title on one page, with one sponsor and one journey
//! written over all of them.
//!
//! The printed number ("Senate Bills No. 12 of 2025") is the strongest
//! signal, but not proof on its own: Hansard now and then prints a number on
//! the wrong bill. Two headings are one bill when their numbers agree and
//! their names are similar once the procedural wording ("Approval Of The
//! Mediated Version Of The …") is set aside. A heading without a number
//! belongs to the bill of the same name debated closest to it in time.
//!
//! Everything here is pure, so the rules are tested without a database. The
//! store applies them when a sitting is written ([`resolve_bill`]) and when
//! existing rows are repaired ([`plan_bill_repair`]).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::LazyLock;

use chrono::NaiveDate;
use msingi::dates::parliament_for_date;
use regex::Regex;
use uuid::Uuid;

use crate::bill_name::{alnum_key, content_words, similar_bill_names, strip_procedural_prefixes};
use crate::extract::bills::{BillContributorRef, ExtractedBillMention};

/// A printed bill number: the House the bill started in, its number, and its
/// year. Spelling, spacing and "Bill"/"Bills" do not matter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BillKey {
    pub senate: bool,
    pub number: u32,
    pub year: i32,
}

/// "National Assembly Bills No.56 of 2024", "SENATE BILL NO. 12 OF 2025".
static RE_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(national\s+assembly|senate)\s+bills?\s*(?:no\.?|number)?\s*(\d{1,4})\s*(?:of|/)\s*(\d{4})\b",
    )
    .expect("invalid bill key regex")
});

impl BillKey {
    /// The first printed bill number in `text`.
    pub fn parse(text: &str) -> Option<Self> {
        let captures = RE_KEY.captures(text)?;
        Some(Self {
            senate: captures[1].to_lowercase().starts_with("senate"),
            number: captures[2].parse().ok()?,
            year: captures[3].parse().ok()?,
        })
    }

    /// The number as stored in `bills.bill_number`.
    pub fn printed(&self) -> String {
        format!("{} Bill No. {} of {}", self.house(), self.number, self.year)
    }

    /// The House the bill started in, as stored in `bills.house`.
    pub fn house(&self) -> &'static str {
        if self.senate {
            "Senate"
        } else {
            "National Assembly"
        }
    }
}

/// The form stored in `bills.bill_key`: "na-56-2024", "senate-12-2025".
impl fmt::Display for BillKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let house = if self.senate { "senate" } else { "na" };
        write!(f, "{house}-{}-{}", self.number, self.year)
    }
}

/// A year or number qualifier the store adds to tell same-named bills apart:
/// ", 2025", ", 2025 (Senate Bill No. 12 of 2025)", " (Senate Bill No. …)".
static RE_QUALIFIER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:,\s*\d{4})?\s*(?:\([^()]*\bbills?\s+no\b[^()]*\))?\s*$")
        .expect("invalid bill qualifier regex")
});

/// The name a bill is compared by: without the procedural wording before it
/// and the qualifier after it, letters and digits only.
pub fn name_key(name: &str) -> String {
    let unqualified = match RE_QUALIFIER.find(name) {
        Some(found) if found.start() > 0 => &name[..found.start()],
        _ => name,
    };
    alnum_key(strip_procedural_prefixes(unqualified))
}

/// Whether two names can be one bill, given that their numbers agree. The
/// number already says which bill is meant, so spelling may differ more
/// than [`similar_bill_names`] allows: "Enquiry"/"Inquiry",
/// "Privatisation"/"Privatization", "Agricultural"/"Agriculture", and
/// "IEBC" for "Independent Electoral And Boundaries Commission".
fn similar_names(a: &str, b: &str) -> bool {
    name_key(a) == name_key(b) || similar_bill_names(a, b) || loosely_similar(a, b)
}

/// "(No. 2)" in a bill's name, which tells same-titled bills of a year apart.
static RE_ORDINAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\(\s*no\.?\s*\d+\s*\)").expect("invalid bill ordinal regex"));

/// One word spelt two ways: equal, a stem of six letters or more with
/// short endings ("Meteorology"/"Meteorological"), or, in words of five
/// letters or more, one letter apart ("Privatisation"/"Privatization").
pub(crate) fn same_word(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (x, y): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let stem = x.iter().zip(&y).take_while(|(p, q)| p == q).count();
    if stem >= 6 && x.len() - stem <= 4 && y.len() - stem <= 4 {
        return true;
    }
    if x.len().min(y.len()) < 5 || x.len().abs_diff(y.len()) > 1 {
        return false;
    }
    let tail = x[stem..]
        .iter()
        .rev()
        .zip(y[stem..].iter().rev())
        .take_while(|(p, q)| p == q)
        .count();
    x.len() - stem - tail <= 1 && y.len() - stem - tail <= 1
}

/// Whether the content words of two names mostly agree, word by word, with
/// an acronym standing for the words it abbreviates.
fn loosely_similar(a: &str, b: &str) -> bool {
    // The year and a "(No. 2)" say nothing the shared number does not.
    let plain = |name: &str| RE_ORDINAL.replace_all(unqualified(name), " ").into_owned();
    let (mut a, mut b) = (content_words(&plain(a)), content_words(&plain(b)));
    let mut shared = expand_acronyms(&mut a, &mut b) + expand_acronyms(&mut b, &mut a);
    let smaller = (a.len().min(b.len()) + shared).max(1);
    let mut left: Vec<&String> = b.iter().collect();
    for word in &a {
        if let Some(at) = left.iter().position(|other| same_word(word, other)) {
            left.remove(at);
            shared += 1;
        }
    }
    shared * 10 >= smaller * 6
}

/// Remove each acronym in `short` with the run of words in `long` it
/// abbreviates ("iebc" for "independent electoral boundaries commission",
/// filler words already gone), and count them.
fn expand_acronyms(short: &mut Vec<String>, long: &mut Vec<String>) -> usize {
    let mut found = 0;
    let mut i = 0;
    while i < short.len() {
        let word = short[i].clone();
        let n = word.chars().count();
        let run = (2..=6).contains(&n).then(|| {
            (0..long.len().saturating_sub(n - 1)).find(|&start| {
                long[start..start + n]
                    .iter()
                    .filter_map(|w| w.chars().next())
                    .collect::<String>()
                    == word
            })
        });
        if let Some(Some(start)) = run {
            short.remove(i);
            long.drain(start..start + n);
            found += 1;
        } else {
            i += 1;
        }
    }
    found
}

/// Whether two headings are the same bill. With a number on both sides the
/// numbers must agree and the names be similar; otherwise the names must be
/// the same once qualifiers and procedural wording are set aside.
pub fn same_bill(a: &str, a_key: Option<BillKey>, b: &str, b_key: Option<BillKey>) -> bool {
    match (a_key, b_key) {
        (Some(x), Some(y)) => x == y && similar_names(a, b),
        _ => name_key(a) == name_key(b),
    }
}

/// The chair of a sitting or of the Committee of the Whole House. They put
/// motions to the House ("I beg to move that the Committee doth report …")
/// without being the bill's mover.
static RE_PRESIDING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^\s*(?:the\s+)?(?:(?:hon|sen)\.?\s+)?(?:\(?(?:temporary|deputy|ag\.?|acting)\)?\s+)*(?:speaker|chair(?:person|man|lady|woman)?)\b",
    )
    .expect("invalid presiding officer regex")
});

/// Whether a speaker name cannot be a bill's mover: a presiding officer, or
/// a line of speech the transcript parser mistook for a name ("Hon.
/// Chairlady, I beg to move").
pub fn cannot_move_a_bill(speaker_name: &str) -> bool {
    let lower = speaker_name.to_lowercase();
    RE_PRESIDING.is_match(speaker_name) || lower.contains("beg to move") || lower.len() < 4
}

/// A stored bill a new appearance may belong to.
#[derive(Debug, Clone)]
pub struct HeldBill {
    pub id: Uuid,
    pub name: String,
    pub key: Option<BillKey>,
    /// Dates of the bill's active appearances.
    pub dates: Vec<NaiveDate>,
}

/// Where an appearance of a bill goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    Held(Uuid),
    /// A bill we do not hold yet, under a name no stored bill has.
    New {
        name: String,
    },
}

/// Days between `date` and the nearest of `dates`.
fn distance(date: NaiveDate, dates: &[NaiveDate]) -> Option<i64> {
    dates
        .iter()
        .map(|other| (*other - date).num_days().abs())
        .min()
}

/// A printed bill number standing in for a name.
static RE_PRINTED_NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(national\s+assembly|senate)\s+bills?\s*(?:no\.?|number)?\s*\d{1,4}\s*(?:of|/)\s*\d{4}\b")
        .expect("invalid printed number regex")
});

/// Whether a name says which bill only by its number: a motion on "A
/// Specified Bill" ("Reduction Of Publication Period Of A Specified Bill
/// (National Assembly Bill No. 10 of 2024)"), or a row named after its
/// printed number.
pub fn names_no_bill(name: &str) -> bool {
    const PROCEDURE: &[&str] = &["reduction", "publication", "period"];
    let name = RE_PRINTED_NUMBER.replace_all(name, " ");
    content_words(strip_procedural_prefixes(&name))
        .iter()
        .all(|word| PROCEDURE.contains(&word.as_str()))
}

/// The held bill with `key` debated nearest `date`, leaving out rows that
/// are themselves named only by a number while a named one exists.
fn nearest_with_number(key: BillKey, date: NaiveDate, held: &[HeldBill]) -> Option<Uuid> {
    let numbered: Vec<&HeldBill> = held.iter().filter(|bill| bill.key == Some(key)).collect();
    let named: Vec<&HeldBill> = numbered
        .iter()
        .copied()
        .filter(|bill| !names_no_bill(&bill.name))
        .collect();
    let pool = if named.is_empty() { numbered } else { named };
    pool.into_iter()
        .min_by_key(|bill| {
            (
                distance(date, &bill.dates).unwrap_or(i64::MAX),
                std::cmp::Reverse(bill.dates.len()),
                bill.id,
            )
        })
        .map(|bill| bill.id)
}

/// Whether two dates fall in one Parliament. Bills lapse when a Parliament
/// ends, so a same-named bill from an earlier one is a different bill.
fn same_parliament(a: NaiveDate, b: NaiveDate) -> bool {
    parliament_for_date(a) == parliament_for_date(b)
}

/// A free name for a new bill: its own name, then qualified by year, then by
/// printed number.
pub fn free_name(
    name: &str,
    key: Option<BillKey>,
    year: Option<i32>,
    taken: &dyn Fn(&str) -> bool,
) -> String {
    let year = key.map(|key| key.year).or(year);
    let mut candidates = vec![name.to_string()];
    if let Some(year) = year {
        candidates.push(format!("{name}, {year}"));
    }
    if let Some(key) = key {
        if let Some(year) = year {
            candidates.push(format!("{name}, {year} ({})", key.printed()));
        }
        candidates.push(format!("{name} ({})", key.printed()));
    }
    if let Some(free) = candidates.iter().find(|candidate| !taken(candidate)) {
        return free.clone();
    }
    (2..)
        .map(|n| format!("{} [{n}]", candidates.last().expect("at least the name")))
        .find(|candidate| !taken(candidate))
        .expect("an unbounded range has a free name")
}

/// The stored bill an appearance belongs to, or the name of a new one.
///
/// `held` is every stored bill that shares the appearance's number or name;
/// any other row is ignored. `taken` says whether a name is already used,
/// including by rows not in `held`.
pub fn resolve_bill(
    name: &str,
    key: Option<BillKey>,
    year: Option<i32>,
    date: NaiveDate,
    held: &[HeldBill],
    taken: &dyn Fn(&str) -> bool,
) -> Resolved {
    let busiest = |candidates: Vec<&HeldBill>| {
        candidates
            .into_iter()
            .max_by_key(|bill| (bill.dates.len(), std::cmp::Reverse(bill.id)))
            .map(|bill| bill.id)
    };

    if let Some(key) = key
        && names_no_bill(name)
        && let Some(id) = nearest_with_number(key, date, held)
    {
        // A motion that names the bill only by its number.
        return Resolved::Held(id);
    }
    if let Some(key) = key {
        // The bill with this number and a similar name.
        let numbered: Vec<&HeldBill> = held
            .iter()
            .filter(|bill| bill.key == Some(key) && similar_names(&bill.name, name))
            .collect();
        if let Some(id) = busiest(numbered) {
            return Resolved::Held(id);
        }
        // A bill of this name stored before its number was known, debated
        // in this Parliament.
        let unnumbered: Vec<&HeldBill> = held
            .iter()
            .filter(|bill| {
                bill.key.is_none()
                    && name_key(&bill.name) == name_key(name)
                    && bill.dates.iter().all(|other| same_parliament(*other, date))
            })
            .collect();
        if let Some(id) = busiest(unnumbered) {
            return Resolved::Held(id);
        }
    } else {
        // No number: the bill of this name debated closest in time, in this
        // Parliament.
        let named = held
            .iter()
            .filter(|bill| name_key(&bill.name) == name_key(name))
            .filter_map(|bill| {
                let nearest = bill
                    .dates
                    .iter()
                    .filter(|other| same_parliament(**other, date))
                    .map(|other| (*other - date).num_days().abs())
                    .min()?;
                Some((nearest, std::cmp::Reverse(bill.dates.len()), bill.id))
            })
            .min();
        if let Some((_, _, id)) = named {
            return Resolved::Held(id);
        }
        // A bill of exactly this name with no debates yet (Kenya Law's
        // listing adds those).
        if let Some(bill) = held
            .iter()
            .find(|bill| bill.name == name && bill.dates.is_empty())
        {
            return Resolved::Held(bill.id);
        }
    }

    Resolved::New {
        name: free_name(name, key, year, taken),
    }
}

/// What a sitting's transcript says about one stored debate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    /// The bill name the heading gives.
    pub name: String,
    /// The number the heading prints, or the debate when the heading does not.
    pub key: Option<BillKey>,
    pub mover: Option<BillContributorRef>,
}

/// The transcript's reading of a stored debate: the extracted debate under
/// the same heading, at the same stage when there is one. Several debates of
/// one bill and stage are stored as one row, so the first mover among them
/// is the row's. A row stored under a stage the transcript no longer gives
/// it (one Second Reading and Committee debate once read as two Committee
/// Stages) takes the first mover under its heading.
pub fn reading_for(
    section_title: &str,
    stage: Option<&str>,
    extracted: &[ExtractedBillMention],
) -> Option<Reading> {
    let same_heading: Vec<&ExtractedBillMention> = extracted
        .iter()
        .filter(|mention| mention.section_title == section_title)
        .collect();
    let same_stage: Vec<&ExtractedBillMention> = same_heading
        .iter()
        .copied()
        .filter(|mention| mention.stage.as_deref() == stage)
        .collect();
    let chosen = if same_stage.is_empty() {
        &same_heading
    } else {
        &same_stage
    };
    let first = chosen.first()?;
    Some(Reading {
        name: first.bill.name.clone(),
        key: first.bill.bill_number.as_deref().and_then(BillKey::parse),
        mover: chosen
            .iter()
            .chain(&same_heading)
            .find_map(|mention| mention.mover.clone()),
    })
}

/// A stored bill as the repair sees it.
#[derive(Debug, Clone)]
pub struct RepairBill {
    pub id: Uuid,
    pub name: String,
    /// The number stored on the row.
    pub key: Option<BillKey>,
}

/// One appearance as the repair sees it, with what the transcript says
/// about it.
#[derive(Debug, Clone)]
pub struct RepairMention {
    pub id: Uuid,
    pub bill_id: Uuid,
    pub date: NaiveDate,
    pub house: String,
    /// The bill name the heading gives.
    pub name: String,
    /// The number the heading (or, failing that, the debate) prints.
    pub key: Option<BillKey>,
}

/// Where a moved appearance goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Target {
    Held(Uuid),
    /// Index into [`BillRepairPlan::new_bills`].
    New(usize),
}

/// A bill the repair creates for appearances that were filed under another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewBill {
    pub name: String,
    pub key: BillKey,
}

/// A stored bill whose number changes to the one its appearances print.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Renumber {
    pub bill_id: Uuid,
    pub key: BillKey,
}

/// What the repair changes.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BillRepairPlan {
    pub new_bills: Vec<NewBill>,
    /// (appearance, where it goes).
    pub moves: Vec<(Uuid, Target)>,
    /// Rows left without appearances, folded into the bill that took them:
    /// (duplicate, survivor).
    pub merges: Vec<(Uuid, Uuid)>,
    /// Rows whose stored number was another bill's. Their tracker, Kenya Law
    /// and document links are cleared so they are matched again.
    pub renumbered: Vec<Renumber>,
    /// Undebated copies of a bill (added from the bill tracker or Kenya Law
    /// when the debated row had another number), folded into the bill after
    /// renumbering so their links are kept: (copy, bill).
    pub copies: Vec<(Uuid, Uuid)>,
    /// Rows whose appearances changed: their journeys are rewritten.
    pub touched: Vec<Uuid>,
}

impl BillRepairPlan {
    pub fn is_empty(&self) -> bool {
        self.moves.is_empty()
            && self.merges.is_empty()
            && self.renumbered.is_empty()
            && self.copies.is_empty()
    }
}

/// One bill as the repair finds it: a number, a representative name, and the
/// appearances that print them.
struct Identity {
    key: BillKey,
    name: String,
    mentions: Vec<usize>,
}

/// The name a new bill row takes: the most common valid name among its
/// debates' headings and the rows they were filed under, cleaned of
/// procedural wording and our qualifiers. A heading that is all procedure
/// gives no name; the printed number is the last resort.
fn display_name(
    identity: &Identity,
    mentions: &[RepairMention],
    rows: &HashMap<Uuid, &RepairBill>,
) -> String {
    use crate::bill_name::{clean_derived_name, is_valid_bill_name};
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for &m in &identity.mentions {
        let heading = clean_derived_name(&mentions[m].name);
        let row = rows
            .get(&mentions[m].bill_id)
            .map(|row| clean_derived_name(unqualified(&row.name)));
        for name in std::iter::once(heading).chain(row) {
            if is_valid_bill_name(&name) {
                *counts.entry(name).or_default() += 1;
            }
        }
    }
    counts
        .into_iter()
        .max_by(|(a, x), (b, y)| x.cmp(y).then_with(|| b.cmp(a)))
        .map(|(name, _)| name)
        .unwrap_or_else(|| identity.key.printed())
}

/// A name without the qualifier the store adds.
pub(crate) fn unqualified(name: &str) -> &str {
    match RE_QUALIFIER.find(name) {
        Some(found) if found.start() > 0 => name[..found.start()].trim_end(),
        _ => name,
    }
}

/// Plan the moves that give every bill its own row, and every row one bill.
///
/// Appearances that print a number are grouped into bills by number and
/// similar name. Each bill keeps the row that already holds most of its
/// appearances, or gets a new row when that row went to a bigger bill.
/// Appearances without a number stay where they are, unless their row held
/// several bills: then they follow the bill of that row debated closest in
/// time. Rows that end up empty are merged into the bill that took them.
pub fn plan_bill_repair(bills: &[RepairBill], mentions: &[RepairMention]) -> BillRepairPlan {
    let names: HashSet<&str> = bills.iter().map(|bill| bill.name.as_str()).collect();
    let rows: HashMap<Uuid, &RepairBill> = bills.iter().map(|bill| (bill.id, bill)).collect();
    let debated: HashSet<Uuid> = mentions.iter().map(|mention| mention.bill_id).collect();
    // Numbered rows nobody debated, by id so the plan is the same every run.
    let mut undebated: Vec<&RepairBill> = bills
        .iter()
        .filter(|bill| bill.key.is_some() && !debated.contains(&bill.id))
        .collect();
    undebated.sort_by_key(|bill| bill.id);
    let copy_of = |bill: &RepairBill, identity: &Identity, also: Option<&str>| {
        bill.key == Some(identity.key)
            && (similar_names(&bill.name, &identity.name)
                || also.is_some_and(|name| similar_names(&bill.name, name)))
    };

    // Group numbered appearances into bills. Sorted so the plan is the same
    // on every run.
    let mut order: Vec<usize> = (0..mentions.len()).collect();
    order.sort_by_key(|&i| (mentions[i].key, mentions[i].date, mentions[i].id));
    let mut identities: Vec<Identity> = Vec::new();
    let mut number_only: Vec<usize> = Vec::new();
    for i in order {
        let mention = &mentions[i];
        let Some(key) = mention.key else { continue };
        if names_no_bill(&mention.name) {
            number_only.push(i);
            continue;
        }
        // The row's own name speaks for the bill as well as the heading.
        let row_name = rows
            .get(&mention.bill_id)
            .map(|row| row.name.as_str())
            .unwrap_or_default();
        match identities.iter_mut().find(|identity| {
            identity.key == key
                && (similar_names(&identity.name, &mention.name)
                    || similar_names(&identity.name, row_name))
        }) {
            Some(identity) => identity.mentions.push(i),
            None => identities.push(Identity {
                key,
                name: mention.name.clone(),
                mentions: vec![i],
            }),
        }
    }

    // A motion naming the bill only by its number joins the bill of that
    // number debated nearest in time, or stands alone when there is none.
    for i in number_only {
        let mention = &mentions[i];
        let Some(key) = mention.key else { continue };
        let nearest = identities
            .iter()
            .enumerate()
            .filter(|(_, identity)| identity.key == key && !names_no_bill(&identity.name))
            .filter_map(|(at, identity)| {
                let dates: Vec<NaiveDate> = identity
                    .mentions
                    .iter()
                    .map(|&m| mentions[m].date)
                    .collect();
                distance(mention.date, &dates)
                    .map(|days| (days, std::cmp::Reverse(identity.mentions.len()), at))
            })
            .min()
            .map(|(_, _, at)| at);
        match nearest {
            Some(at) => identities[at].mentions.push(i),
            None => identities.push(Identity {
                key,
                name: mention.name.clone(),
                mentions: vec![i],
            }),
        }
    }

    // Each bill keeps the row holding most of its appearances; bigger bills
    // choose first, then a bill whose number a row already carries, so a
    // tie never takes a row (and its tracker links) from its own bill. A
    // row is kept by one bill only.
    let carries_its_number = |identity: &Identity| {
        identity
            .mentions
            .iter()
            .any(|&m| rows.get(&mentions[m].bill_id).and_then(|row| row.key) == Some(identity.key))
    };
    let mut by_size: Vec<usize> = (0..identities.len()).collect();
    by_size.sort_by_key(|&i| {
        (
            std::cmp::Reverse(identities[i].mentions.len()),
            !carries_its_number(&identities[i]),
            identities[i].key,
            identities[i].name.clone(),
        )
    });
    let mut claimed: HashMap<Uuid, usize> = HashMap::new();
    let mut new_bills: Vec<NewBill> = Vec::new();
    let mut taken_names: HashSet<String> = names.iter().map(|name| name.to_string()).collect();
    let mut targets: Vec<Target> = vec![Target::New(usize::MAX); identities.len()];
    for i in by_size {
        let identity = &identities[i];
        let mut counts: BTreeMap<Uuid, usize> = BTreeMap::new();
        for &m in &identity.mentions {
            *counts.entry(mentions[m].bill_id).or_default() += 1;
        }
        let row = counts
            .iter()
            .filter(|(row, _)| !claimed.contains_key(row))
            .max_by_key(|(row, count)| {
                let own = rows.get(row).and_then(|bill| bill.key) == Some(identity.key);
                (**count, own, std::cmp::Reverse(**row))
            })
            .map(|(row, _)| *row);
        targets[i] = match row {
            Some(row) => {
                claimed.insert(row, i);
                Target::Held(row)
            }
            None => {
                let display = display_name(identity, mentions, &rows);
                // An undebated copy of the bill is its row, links and all.
                if let Some(copy) = undebated.iter().find(|bill| {
                    !claimed.contains_key(&bill.id) && copy_of(bill, identity, Some(&display))
                }) {
                    claimed.insert(copy.id, i);
                    targets[i] = Target::Held(copy.id);
                    continue;
                }
                let name = free_name(&display, Some(identity.key), None, &|candidate| {
                    taken_names.contains(candidate)
                });
                taken_names.insert(name.clone());
                new_bills.push(NewBill {
                    name,
                    key: identity.key,
                });
                Target::New(new_bills.len() - 1)
            }
        };
    }

    // Where each appearance belongs.
    let mut identity_of: HashMap<usize, usize> = HashMap::new();
    for (i, identity) in identities.iter().enumerate() {
        for &m in &identity.mentions {
            identity_of.insert(m, i);
        }
    }
    // The bills printed on each row's appearances.
    let mut row_identities: HashMap<Uuid, Vec<usize>> = HashMap::new();
    for (&m, &i) in &identity_of {
        let list = row_identities.entry(mentions[m].bill_id).or_default();
        if !list.contains(&i) {
            list.push(i);
        }
    }
    for list in row_identities.values_mut() {
        list.sort_unstable();
    }

    let mut moves: Vec<(Uuid, Target)> = Vec::new();
    let mut left: HashMap<Uuid, usize> = HashMap::new();
    let mut taken_by: HashMap<Uuid, BTreeMap<Target, usize>> = HashMap::new();
    for (m, mention) in mentions.iter().enumerate() {
        let here = Target::Held(mention.bill_id);
        let target = match identity_of.get(&m) {
            Some(&i) => targets[i],
            None => match row_identities.get(&mention.bill_id).map(Vec::as_slice) {
                // Nothing numbered on this row: it stays as it is.
                None | Some([]) => here,
                // One bill on this row: the unnumbered appearances go with it.
                Some([only]) => targets[*only],
                // Several: the one debated closest in time, in the same House
                // when there is one.
                Some(several) => {
                    let nearest = |same_house: bool| {
                        several
                            .iter()
                            .filter_map(|&i| {
                                let dates: Vec<NaiveDate> = identities[i]
                                    .mentions
                                    .iter()
                                    .filter(|&&other| {
                                        mentions[other].bill_id == mention.bill_id
                                            && (!same_house
                                                || mentions[other].house == mention.house)
                                    })
                                    .map(|&other| mentions[other].date)
                                    .collect();
                                distance(mention.date, &dates).map(|days| (days, i))
                            })
                            .min()
                            .map(|(_, i)| targets[i])
                    };
                    nearest(true).or_else(|| nearest(false)).unwrap_or(here)
                }
            },
        };
        if target == here {
            *left.entry(mention.bill_id).or_default() += 1;
        } else {
            moves.push((mention.id, target));
            *taken_by
                .entry(mention.bill_id)
                .or_default()
                .entry(target)
                .or_default() += 1;
        }
    }
    moves.sort();

    // Rows emptied of appearances fold into the bill that took most of them.
    let mut merges: Vec<(Uuid, Uuid)> = Vec::new();
    let mut new_merges: Vec<(Uuid, usize)> = Vec::new();
    for (row, destinations) in &taken_by {
        if left.get(row).copied().unwrap_or(0) > 0 {
            continue;
        }
        let Some((&target, _)) = destinations
            .iter()
            .max_by_key(|(target, count)| (**count, std::cmp::Reverse(**target)))
        else {
            continue;
        };
        match target {
            Target::Held(survivor) => merges.push((*row, survivor)),
            Target::New(index) => new_merges.push((*row, index)),
        }
    }
    // An emptied row whose bill got a new row would rather keep the bill:
    // it holds the bill's links and history. Give it back the moves instead
    // of creating a row.
    let mut reused: HashMap<usize, Uuid> = HashMap::new();
    new_merges.sort();
    for &(row, index) in &new_merges {
        if reused.contains_key(&index) || claimed.contains_key(&row) {
            continue;
        }
        reused.insert(index, row);
    }
    // Any other row emptied into that bill folds into the reused one.
    for &(row, index) in &new_merges {
        if let Some(&kept) = reused.get(&index)
            && kept != row
        {
            merges.push((row, kept));
        }
    }
    let mut kept_new: Vec<NewBill> = Vec::new();
    let mut new_index: HashMap<usize, usize> = HashMap::new();
    for (index, bill) in new_bills.into_iter().enumerate() {
        if !reused.contains_key(&index) {
            new_index.insert(index, kept_new.len());
            kept_new.push(bill);
        }
    }
    let mut renumbered: Vec<Renumber> = Vec::new();
    let mut final_moves: Vec<(Uuid, Target)> = Vec::new();
    let by_id: HashMap<Uuid, &RepairMention> = mentions.iter().map(|m| (m.id, m)).collect();
    for (mention, target) in moves {
        let target = match target {
            Target::New(index) => match reused.get(&index) {
                Some(&row) => Target::Held(row),
                None => Target::New(new_index[&index]),
            },
            held => held,
        };
        if target == Target::Held(by_id[&mention].bill_id) {
            continue;
        }
        final_moves.push((mention, target));
    }
    for (index, row) in &reused {
        let key = identities
            .iter()
            .zip(&targets)
            .find(|(_, target)| **target == Target::New(*index))
            .map(|(identity, _)| identity.key);
        if let Some(key) = key
            && rows.get(row).and_then(|bill| bill.key) != Some(key)
        {
            renumbered.push(Renumber { bill_id: *row, key });
        }
    }

    // A kept row whose stored number is not its bill's takes the bill's.
    for (i, identity) in identities.iter().enumerate() {
        if let Target::Held(row) = targets[i]
            && rows.get(&row).and_then(|bill| bill.key) != Some(identity.key)
            && !renumbered.iter().any(|renumber| renumber.bill_id == row)
        {
            renumbered.push(Renumber {
                bill_id: row,
                key: identity.key,
            });
        }
    }
    renumbered.sort_by_key(|renumber| renumber.bill_id);

    // Every other undebated copy folds into its bill's row.
    let mut copies: Vec<(Uuid, Uuid)> = Vec::new();
    for (i, identity) in identities.iter().enumerate() {
        let row = match targets[i] {
            Target::Held(row) => Some(row),
            Target::New(index) => reused.get(&index).copied(),
        };
        let Some(row) = row else { continue };
        let row_name = rows.get(&row).map(|bill| bill.name.as_str());
        for copy in &undebated {
            if copy.id != row
                && !claimed.contains_key(&copy.id)
                && !copies.iter().any(|(taken, _)| *taken == copy.id)
                && copy_of(copy, identity, row_name)
            {
                copies.push((copy.id, row));
            }
        }
    }
    // A debated row that keeps its number has its copies too, whether or
    // not any heading prints the number.
    let gone: HashSet<Uuid> = merges.iter().map(|(duplicate, _)| *duplicate).collect();
    for row in bills {
        let Some(key) = row.key else { continue };
        if !debated.contains(&row.id)
            || gone.contains(&row.id)
            || renumbered.iter().any(|renumber| renumber.bill_id == row.id)
        {
            continue;
        }
        for copy in &undebated {
            if copy.key == Some(key)
                && !claimed.contains_key(&copy.id)
                && !copies.iter().any(|(taken, _)| *taken == copy.id)
                && similar_names(&copy.name, &row.name)
            {
                copies.push((copy.id, row.id));
            }
        }
    }
    copies.sort();

    let mut touched: HashSet<Uuid> = HashSet::new();
    for (mention, target) in &final_moves {
        touched.insert(by_id[mention].bill_id);
        if let Target::Held(row) = target {
            touched.insert(*row);
        }
    }
    for renumber in &renumbered {
        touched.insert(renumber.bill_id);
    }
    let merges: Vec<(Uuid, Uuid)> = {
        let mut merges = merges;
        merges.sort();
        merges
    };
    for (duplicate, _) in &merges {
        touched.remove(duplicate);
    }
    let mut touched: Vec<Uuid> = touched.into_iter().collect();
    touched.sort();

    BillRepairPlan {
        new_bills: kept_new,
        moves: final_moves,
        merges,
        renumbered,
        copies,
        touched,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").expect("test date")
    }

    fn key(text: &str) -> Option<BillKey> {
        BillKey::parse(text)
    }

    fn held(id: u128, name: &str, number: Option<&str>, dates: &[&str]) -> HeldBill {
        HeldBill {
            id: Uuid::from_u128(id),
            name: name.to_string(),
            key: number.and_then(BillKey::parse),
            dates: dates.iter().map(|d| date(d)).collect(),
        }
    }

    fn nothing_taken(_: &str) -> bool {
        false
    }

    #[test]
    fn reads_every_spelling_of_a_bill_number() {
        let na = BillKey {
            senate: false,
            number: 56,
            year: 2024,
        };
        for text in [
            "THE HEALTH (AMENDMENT) BILL (National Assembly Bill No. 56 of 2024)",
            "THE HEALTH (AMENDMENT) BILL (NATIONAL ASSEMBLY BILLS NO.56 OF 2024)",
            "National Assembly Bill No.56 of 2024",
            "national assembly bills no 56 of 2024",
            "NATIONAL  ASSEMBLY BILLS NO.  56 OF 2024",
        ] {
            assert_eq!(BillKey::parse(text), Some(na), "{text}");
        }
        let senate = BillKey::parse("THE HEALTH (AMENDMENT) BILL (SENATE BILLS NO.12 OF 2025)");
        assert_eq!(
            senate,
            Some(BillKey {
                senate: true,
                number: 12,
                year: 2025
            })
        );
        assert_eq!(
            senate.map(|key| key.to_string()),
            Some("senate-12-2025".into())
        );
        assert_eq!(na.to_string(), "na-56-2024");
        assert_eq!(na.printed(), "National Assembly Bill No. 56 of 2024");
        assert_eq!(BillKey::parse(&na.printed()), Some(na));
        assert_eq!(BillKey::parse("THE HEALTH (AMENDMENT) BILL"), None);
        assert_eq!(BillKey::parse("Health (Amendment) Bill, 2025"), None);
    }

    #[test]
    fn the_same_title_with_different_numbers_is_two_bills() {
        // The Health (Amendment) Bill page that held a Senate bill of 2025
        // and Njeri Maina's National Assembly bill of 2024.
        let senate = key("SENATE BILLS NO.12 OF 2025");
        let na = key("National Assembly Bill No. 56 of 2024");
        assert!(!same_bill(
            "Health (Amendment) Bill",
            senate,
            "Health (Amendment) Bill",
            na
        ));
        assert!(same_bill(
            "Health (Amendment) Bill",
            na,
            "Health Amendment Bill",
            na
        ));
    }

    #[test]
    fn procedural_wording_does_not_make_another_bill() {
        let na = key("National Assembly Bill No. 10 of 2025");
        assert!(same_bill(
            "Approval Of The Mediated Version Of The Division Of Revenue Bill",
            na,
            "Division Of Revenue Bill",
            na
        ));
        assert!(same_bill(
            "Division Of Revenue Bill, 2025",
            None,
            "Division Of Revenue Bill",
            None
        ));
        assert_eq!(
            name_key("Division Of Revenue Bill, 2025 (National Assembly Bill No. 10 of 2025)"),
            name_key("Division Of Revenue Bill")
        );
    }

    #[test]
    fn spelling_variants_of_one_numbered_bill_are_one_bill() {
        for (a, b) in [
            (
                "Commission Of Enquiry (Amendment) Bill",
                "Commission Of Inquiry (Amendment) Bill",
            ),
            ("Privatisation Bill", "Privatization Bill"),
            (
                "Report On The Agricultural And Food Authority (Amendment) Bill",
                "Agriculture And Food Authority (Amendment) Bill",
            ),
            (
                "County Boundaries Bill",
                "Report On The County Boundary Bill",
            ),
            (
                "Environmental Laws Amendment Bill",
                "Environment Laws (Amendment) Bill",
            ),
            ("Meteorology Bill", "Meteorological Bill"),
            (
                "Report On The Iebc (Amendment) Bill",
                "Independent Electoral And Boundaries Commission (Amendment) Bill, 2022",
            ),
        ] {
            let key = key("National Assembly Bill No. 23 of 2026");
            assert!(same_bill(a, key, b, key), "{a} / {b}");
        }
        let key56 = key("National Assembly Bill No. 56 of 2024");
        assert!(same_bill(
            "Health (Amendment) (No. 2) Bill",
            key56,
            "Health Amendment Bill",
            key56
        ));
        for (a, b) in [
            ("Health (Amendment)(No.2) Bill", "Health (Amendment) Bill"),
            ("Health (Amendment)(no.2) Bill", "Health Amendment Bill"),
        ] {
            assert!(similar_names(a, b), "{a} / {b}");
        }
        // A long shared start is not a stem when the rest differs.
        assert!(!same_word("billfix4fb85134", "billfixef505377"));
        // Without a shared number, spelling variants are not enough.
        assert!(!same_bill(
            "Privatisation Bill",
            None,
            "Privatization Bill",
            None
        ));
    }

    #[test]
    fn a_number_printed_on_an_unrelated_bill_does_not_join_them() {
        // Hansard printed National Assembly Bill No. 1 of 2025 on both.
        let number = key("National Assembly Bill No. 1 of 2025");
        assert!(!same_bill(
            "National Infrastructure Fund Bill",
            number,
            "Assumption Of The Office Of The President And Transition Of Executive Authority Bill",
            number
        ));
        for (a, b) in [
            ("Sugar Bill", "Kenya Drugs Authority Bill"),
            ("Meteorology Bill", "Metrology Bill"),
            ("Quantity Surveyors Bill", "Finance Bill"),
            (
                "Environmental Management And Coordination (Amendment) Bill",
                "Environment Laws (Amendment) Bill",
            ),
            (
                "County Governments (Amendment) Bill",
                "County Allocation Of Revenue Bill",
            ),
        ] {
            assert!(!same_bill(a, number, b, number), "{a} / {b}");
        }
    }

    #[test]
    fn presiding_officers_and_misread_lines_are_not_movers() {
        for name in [
            "The Temporary Speaker (Hon. Farah Maalim)",
            "The Temporary Speaker (Hon. (Dr) Rachael Nyamai)",
            "The Speaker (Hon. Kingi)",
            "Hon. Speaker",
            "The Deputy Speaker (Sen. Kathuri Murungi)",
            "The Temporary Chairperson (Sen. Wakili Sigei)",
            "The Chairman (Hon. Omar Shurie)",
            "Hon. Chairlady, I beg to move",
            "Hon. Temporary Speaker, I beg to move the following Motion",
        ] {
            assert!(cannot_move_a_bill(name), "{name}");
        }
        for name in [
            "Hon. Njeri Maina (Kirinyaga County, UDA)",
            "The Senate Majority Leader (Sen. Cheruiyot)",
            "Sen. Tabitha Mutinda",
            "Hon. Kimani Ichung'wah (Kikuyu, UDA)",
            "Sen. Mungatana, MGH",
        ] {
            assert!(!cannot_move_a_bill(name), "{name}");
        }
    }

    #[test]
    fn a_numbered_appearance_goes_to_the_bill_with_that_number() {
        let held = [
            held(
                1,
                "Health (Amendment) Bill",
                Some("Senate Bill No. 12 of 2025"),
                &["2025-09-23", "2026-03-18"],
            ),
            held(
                2,
                "Health (Amendment) (No. 2) Bill",
                Some("National Assembly Bill No. 56 of 2024"),
                &["2026-02-11"],
            ),
        ];
        let resolved = resolve_bill(
            "Health (Amendment) Bill",
            key("National Assembly Bill No. 56 of 2024"),
            Some(2024),
            date("2026-11-11"),
            &held,
            &nothing_taken,
        );
        assert_eq!(resolved, Resolved::Held(Uuid::from_u128(2)));
        let resolved = resolve_bill(
            "Health (Amendment) Bill",
            key("SENATE BILLS NO.12 OF 2025"),
            Some(2025),
            date("2026-04-21"),
            &held,
            &nothing_taken,
        );
        assert_eq!(resolved, Resolved::Held(Uuid::from_u128(1)));
    }

    #[test]
    fn a_new_number_on_a_held_title_makes_a_new_bill_with_its_own_name() {
        let held = [held(
            1,
            "Health (Amendment) Bill",
            Some("Senate Bill No. 12 of 2025"),
            &["2025-09-23"],
        )];
        let taken = |name: &str| name == "Health (Amendment) Bill";
        let resolved = resolve_bill(
            "Health (Amendment) Bill",
            key("National Assembly Bill No. 56 of 2024"),
            Some(2024),
            date("2026-02-11"),
            &held,
            &taken,
        );
        assert_eq!(
            resolved,
            Resolved::New {
                name: "Health (Amendment) Bill, 2024".into()
            }
        );
        let taken = |name: &str| {
            name == "Health (Amendment) Bill" || name == "Health (Amendment) Bill, 2024"
        };
        let resolved = resolve_bill(
            "Health (Amendment) Bill",
            key("National Assembly Bill No. 56 of 2024"),
            Some(2024),
            date("2026-02-11"),
            &held,
            &taken,
        );
        assert_eq!(
            resolved,
            Resolved::New {
                name: "Health (Amendment) Bill, 2024 (National Assembly Bill No. 56 of 2024)"
                    .into()
            }
        );
    }

    #[test]
    fn an_unnumbered_appearance_goes_to_the_namesake_debated_nearest() {
        let held = [
            held(
                1,
                "Health (Amendment) Bill",
                Some("Senate Bill No. 12 of 2025"),
                &["2025-09-23", "2026-03-18"],
            ),
            held(
                2,
                "Health (Amendment) Bill, 2024",
                Some("National Assembly Bill No. 56 of 2024"),
                &["2026-02-11", "2026-11-11"],
            ),
        ];
        let resolved = resolve_bill(
            "Health (Amendment) Bill",
            None,
            None,
            date("2026-02-12"),
            &held,
            &nothing_taken,
        );
        assert_eq!(resolved, Resolved::Held(Uuid::from_u128(2)));
        let resolved = resolve_bill(
            "Health (Amendment) Bill",
            None,
            None,
            date("2026-03-19"),
            &held,
            &nothing_taken,
        );
        assert_eq!(resolved, Resolved::Held(Uuid::from_u128(1)));
    }

    #[test]
    fn a_namesake_from_another_parliament_is_another_bill() {
        let held = [held(1, "Health (Amendment) Bill", None, &["2019-06-12"])];
        let taken = |name: &str| name == "Health (Amendment) Bill";
        let resolved = resolve_bill(
            "Health (Amendment) Bill",
            None,
            Some(2024),
            date("2024-03-12"),
            &held,
            &taken,
        );
        assert_eq!(
            resolved,
            Resolved::New {
                name: "Health (Amendment) Bill, 2024".into()
            }
        );
        let resolved = resolve_bill(
            "Health (Amendment) Bill",
            key("National Assembly Bill No. 56 of 2024"),
            Some(2024),
            date("2024-03-12"),
            &held,
            &taken,
        );
        assert!(matches!(resolved, Resolved::New { .. }));
    }

    #[test]
    fn a_numbered_appearance_claims_a_namesake_stored_without_a_number() {
        let held = [held(1, "Coffee Bill", None, &["2023-05-10"])];
        let resolved = resolve_bill(
            "Coffee Bill",
            key("Senate Bill No. 4 of 2023"),
            Some(2023),
            date("2023-06-01"),
            &held,
            &nothing_taken,
        );
        assert_eq!(resolved, Resolved::Held(Uuid::from_u128(1)));
    }

    fn extracted(title: &str, stage: Option<&str>, mover: Option<&str>) -> ExtractedBillMention {
        ExtractedBillMention {
            bill: crate::store::BillRecord {
                name: "Health (Amendment) Bill".into(),
                bill_number: BillKey::parse(title).map(|key| key.printed()),
                year: None,
            },
            stage: stage.map(str::to_owned),
            section_title: title.to_string(),
            speech_count: 1,
            contributors: Vec::new(),
            mover: mover.map(|name| BillContributorRef {
                name: name.to_string(),
                url: None,
            }),
        }
    }

    #[test]
    fn a_stored_debate_is_read_from_the_debate_under_its_heading() {
        let na = "THE HEALTH (AMENDMENT) BILL (National Assembly Bill No. 56 of 2024)";
        let extracted = [
            extracted(
                "THE HEALTH (AMENDMENT) BILL (SENATE BILLS NO.12 OF 2025)",
                None,
                Some("Sen. Mandago"),
            ),
            extracted(na, Some("Second Reading"), None),
            extracted(
                na,
                Some("Second Reading"),
                Some("Hon. Njeri Maina (Kirinyaga County, UDA)"),
            ),
            extracted(na, None, Some("Hon. Robert Pukose")),
        ];
        let reading = reading_for(na, Some("Second Reading"), &extracted).expect("a reading");
        assert_eq!(reading.key, BillKey::parse(na));
        assert_eq!(
            reading.mover.map(|mover| mover.name),
            Some("Hon. Njeri Maina (Kirinyaga County, UDA)".to_string())
        );
        // No debate at that stage: any under the heading.
        let reading = reading_for(na, Some("Committee Stage"), &extracted).expect("a reading");
        assert_eq!(
            reading.mover.map(|mover| mover.name),
            Some("Hon. Njeri Maina (Kirinyaga County, UDA)".to_string())
        );
        assert_eq!(reading_for("THE COFFEE BILL", None, &extracted), None);

        // Kenya Economic Zones Bill, 25 November 2026: the Second Reading and
        // the Committee of the whole House under one heading, stored as one
        // Committee Stage row before "be now read" was understood.
        let zones = "THE KENYA ECONOMIC ZONES BILL (National Assembly Bill No. 46 of 2026)";
        let both = [
            self::extracted(
                zones,
                Some("Second Reading"),
                Some("Hon. Owen Baya (Kilifi North, UDA)"),
            ),
            self::extracted(zones, Some("Committee Stage"), None),
        ];
        let reading = reading_for(zones, Some("Committee Stage"), &both).expect("a reading");
        assert_eq!(
            reading.mover.map(|mover| mover.name),
            Some("Hon. Owen Baya (Kilifi North, UDA)".to_string())
        );
    }

    fn row(id: u128, name: &str, number: Option<&str>) -> RepairBill {
        RepairBill {
            id: Uuid::from_u128(id),
            name: name.to_string(),
            key: number.and_then(BillKey::parse),
        }
    }

    fn mention(id: u128, bill: u128, day: &str, house: &str, title: &str) -> RepairMention {
        RepairMention {
            id: Uuid::from_u128(id),
            bill_id: Uuid::from_u128(bill),
            date: date(day),
            house: house.to_string(),
            name: "Health (Amendment) Bill".into(),
            key: BillKey::parse(title),
        }
    }

    #[test]
    fn a_page_holding_two_bills_is_split_and_its_unnumbered_debates_follow_the_nearest() {
        let bills = [row(
            1,
            "Health (Amendment) Bill",
            Some("Senate Bill No. 12 of 2025"),
        )];
        let senate = "(SENATE BILLS NO.12 OF 2025)";
        let na = "(National Assembly Bill No. 56 of 2024)";
        let mentions = [
            mention(10, 1, "2025-09-23", "Senate", senate),
            mention(11, 1, "2026-03-17", "Senate", senate),
            mention(12, 1, "2026-03-18", "Senate", senate),
            mention(13, 1, "2026-02-11", "National Assembly", na),
            mention(14, 1, "2026-02-12", "National Assembly", ""),
            mention(15, 1, "2026-11-11", "National Assembly", na),
            mention(16, 1, "2026-06-17", "Senate", ""),
        ];
        let plan = plan_bill_repair(&bills, &mentions);
        assert_eq!(
            plan.new_bills,
            vec![NewBill {
                name: "Health (Amendment) Bill, 2024".into(),
                key: BillKey::parse(na).expect("key"),
            }]
        );
        assert_eq!(
            plan.moves,
            vec![
                (Uuid::from_u128(13), Target::New(0)),
                (Uuid::from_u128(14), Target::New(0)),
                (Uuid::from_u128(15), Target::New(0)),
            ]
        );
        assert!(plan.merges.is_empty());
        assert!(plan.renumbered.is_empty());
        assert_eq!(plan.touched, vec![Uuid::from_u128(1)]);
    }

    #[test]
    fn in_a_tie_the_page_stays_with_the_bill_whose_number_it_carries() {
        let senate = "(SENATE BILLS NO.12 OF 2025)";
        let na = "(National Assembly Bill No. 56 of 2024)";
        let bills = [row(1, "Health (Amendment) Bill", Some(senate))];
        let mentions = [
            mention(10, 1, "2025-09-23", "Senate", senate),
            mention(11, 1, "2026-02-11", "National Assembly", na),
        ];
        let plan = plan_bill_repair(&bills, &mentions);
        assert_eq!(plan.moves, vec![(Uuid::from_u128(11), Target::New(0))]);
        assert!(plan.renumbered.is_empty());
    }

    #[test]
    fn a_new_bill_is_never_named_by_procedure_alone() {
        let senate = "(SENATE BILLS NO.12 OF 2025)";
        let na = "(National Assembly Bill No. 56 of 2024)";
        let bills = [row(1, "Health (Amendment) Bill", Some(senate))];
        let mut mentions = vec![
            mention(10, 1, "2025-09-23", "Senate", senate),
            mention(11, 1, "2025-09-24", "Senate", senate),
            mention(12, 1, "2026-02-11", "National Assembly", na),
        ];
        // The heading names nothing but procedure.
        mentions[2].name = "Third Reading".into();
        let plan = plan_bill_repair(&bills, &mentions);
        assert_eq!(plan.new_bills.len(), 1);
        assert_eq!(plan.new_bills[0].name, "Health (Amendment) Bill, 2024");

        // With no usable name anywhere, the printed number names it.
        let bills = [row(1, "Third Reading", Some(senate))];
        let plan = plan_bill_repair(&bills, &mentions);
        assert_eq!(
            plan.new_bills[0].name,
            "National Assembly Bill No. 56 of 2024"
        );
    }

    #[test]
    fn an_undebated_copy_of_a_bill_is_folded_in_or_becomes_its_row() {
        let senate = "(SENATE BILLS NO.12 OF 2025)";
        let na = "(National Assembly Bill No. 56 of 2024)";
        let bills = [
            row(1, "Health (Amendment) Bill", Some(senate)),
            // Added from the bill tracker, which could not match row 1.
            row(2, "Health (Amendment) (No. 2) Bill, 2024", Some(na)),
            // Hansard printed this number on another bill too.
            row(3, "Kenya Drugs Authority Bill", Some(na)),
        ];
        let mentions = [
            mention(10, 1, "2025-09-23", "Senate", senate),
            mention(11, 1, "2025-09-24", "Senate", senate),
            mention(12, 1, "2026-02-11", "National Assembly", na),
        ];
        // The National Assembly bill takes the tracker's row, not a new one.
        let plan = plan_bill_repair(&bills, &mentions);
        assert!(plan.new_bills.is_empty());
        assert_eq!(
            plan.moves,
            vec![(Uuid::from_u128(12), Target::Held(Uuid::from_u128(2)))]
        );
        assert!(plan.copies.is_empty());

        // Where the bill already has its row, the copy folds into it.
        let bills = [
            row(1, "Health Amendment Bill", Some(na)),
            row(2, "Health (Amendment) (No. 2) Bill, 2024", Some(na)),
            row(3, "Kenya Drugs Authority Bill", Some(na)),
        ];
        let mentions = [mention(12, 1, "2026-02-11", "National Assembly", na)];
        let plan = plan_bill_repair(&bills, &mentions);
        assert_eq!(plan.copies, vec![(Uuid::from_u128(2), Uuid::from_u128(1))]);
        assert!(plan.moves.is_empty() && plan.merges.is_empty());
        assert!(!plan.is_empty());

        // The same when no heading prints the number, only the row.
        let bills = [
            row(
                1,
                "Sports (Amendment) Bill, 2024",
                Some("Senate Bill No. 45 of 2024"),
            ),
            row(
                2,
                "Sports (Amendment) (No. 2) Bill",
                Some("Senate Bill No. 45 of 2024"),
            ),
        ];
        let mut unnumbered = mention(12, 1, "2025-03-04", "Senate", "");
        unnumbered.key = None;
        let plan = plan_bill_repair(&bills, &[unnumbered]);
        assert_eq!(plan.copies, vec![(Uuid::from_u128(2), Uuid::from_u128(1))]);
    }

    #[test]
    fn a_motion_naming_a_bill_only_by_number_joins_the_bill_debated_that_day() {
        assert!(names_no_bill(
            "Reduction Of Publication Period Of A Specified Bill"
        ));
        assert!(names_no_bill(
            "Reduction Of The Publication Period Of A Bill"
        ));
        assert!(names_no_bill("National Assembly Bill No. 10 of 2024"));
        assert!(!names_no_bill(
            "Reduction Of Publication Period Of The Supplementary Appropriation Bill"
        ));
        assert!(!names_no_bill("Technopolis Bill"));

        // NA Bill No. 10 of 2024 was printed on three bills; the motion of
        // 5 March 2024 was about the one debated that day.
        let n10 = "(National Assembly Bill No. 10 of 2024)";
        let bills = [
            row(
                1,
                "Independent Electoral And Boundaries Commission (Amendment) Bill",
                Some(n10),
            ),
            row(2, "Technopolis Bill, 2024", Some(n10)),
            row(3, "National Assembly Bill No. 10 of 2024", Some(n10)),
        ];
        let mut motion = mention(10, 3, "2024-03-05", "National Assembly", n10);
        motion.name = "Reduction Of Publication Period Of A Specified Bill".into();
        let mentions = [
            motion,
            mention(11, 1, "2024-03-05", "National Assembly", n10),
            mention(12, 1, "2024-07-03", "National Assembly", n10),
            {
                let mut technopolis = mention(13, 2, "2024-11-19", "National Assembly", n10);
                technopolis.name = "Technopolis Bill".into();
                technopolis
            },
        ];
        let plan = plan_bill_repair(&bills, &mentions);
        assert_eq!(
            plan.moves,
            vec![(Uuid::from_u128(10), Target::Held(Uuid::from_u128(1)))]
        );
        assert_eq!(plan.merges, vec![(Uuid::from_u128(3), Uuid::from_u128(1))]);
        assert!(plan.new_bills.is_empty());

        // Ingest resolves the same motion the same way.
        let date = NaiveDate::from_ymd_opt(2024, 3, 5).unwrap();
        let held = [
            HeldBill {
                id: Uuid::from_u128(1),
                name: "Independent Electoral And Boundaries Commission (Amendment) Bill".into(),
                key: key(n10),
                dates: vec![date],
            },
            HeldBill {
                id: Uuid::from_u128(2),
                name: "Technopolis Bill, 2024".into(),
                key: key(n10),
                dates: vec![NaiveDate::from_ymd_opt(2024, 11, 19).unwrap()],
            },
        ];
        assert_eq!(
            resolve_bill(
                "Reduction Of Publication Period Of A Specified Bill",
                key(n10),
                Some(2024),
                date,
                &held,
                &|_| false
            ),
            Resolved::Held(Uuid::from_u128(1))
        );
    }

    #[test]
    fn a_bill_spread_over_pages_is_gathered_on_its_busiest_page() {
        let na = "National Assembly Bill No. 10 of 2025";
        let bills = [
            row(1, "Division Of Revenue Bill, 2025", Some(na)),
            row(
                2,
                "Approval Of The Mediated Version Of The Division Of Revenue Bill",
                Some(na),
            ),
        ];
        let mut mentions = vec![
            mention(10, 1, "2025-03-01", "National Assembly", na),
            mention(11, 1, "2025-03-02", "National Assembly", na),
            mention(12, 2, "2025-06-01", "National Assembly", na),
        ];
        for m in &mut mentions {
            m.name = "Division Of Revenue Bill".into();
        }
        mentions[2].name =
            "Approval Of The Mediated Version Of The Division Of Revenue Bill".into();
        let plan = plan_bill_repair(&bills, &mentions);
        assert!(plan.new_bills.is_empty());
        assert_eq!(
            plan.moves,
            vec![(Uuid::from_u128(12), Target::Held(Uuid::from_u128(1)))]
        );
        assert_eq!(plan.merges, vec![(Uuid::from_u128(2), Uuid::from_u128(1))]);
    }

    #[test]
    fn a_row_carrying_another_bills_number_takes_its_own() {
        // "Health Amendment Bill" was stored with NA 56 of 2024, but its
        // debates print Senate Bill No. 12 of 2025.
        let senate = "(SENATE BILLS NO.12 OF 2025)";
        let bills = [row(
            1,
            "Health Amendment Bill",
            Some("National Assembly Bill No. 56 of 2024"),
        )];
        let mentions = [mention(10, 1, "2026-03-12", "Senate", senate)];
        let plan = plan_bill_repair(&bills, &mentions);
        assert!(plan.moves.is_empty());
        assert_eq!(
            plan.renumbered,
            vec![Renumber {
                bill_id: Uuid::from_u128(1),
                key: BillKey::parse(senate).expect("key"),
            }]
        );
    }

    #[test]
    fn a_clean_store_needs_no_repair_and_a_repaired_one_stays_repaired() {
        let senate = "(SENATE BILLS NO.12 OF 2025)";
        let na = "(National Assembly Bill No. 56 of 2024)";
        let bills = [
            row(1, "Health (Amendment) Bill", Some(senate)),
            row(2, "Health (Amendment) Bill, 2024", Some(na)),
            row(3, "Coffee Bill", None),
        ];
        let mentions = [
            mention(10, 1, "2025-09-23", "Senate", senate),
            mention(11, 2, "2026-02-11", "National Assembly", na),
            mention(12, 2, "2026-02-12", "National Assembly", ""),
            mention(13, 3, "2023-02-12", "Senate", ""),
        ];
        let plan = plan_bill_repair(&bills, &mentions);
        assert!(plan.is_empty(), "{plan:?}");
        assert!(plan.new_bills.is_empty());
    }
}
