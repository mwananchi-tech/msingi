//! Linking our bills to Kenya Law's, and adding the bills no Hansard we hold
//! has debated.
//!
//! Our bills come from Hansard mentions, so they are named the way debates
//! name them ("Division Of Revenue Bill") and often have no year. Kenya Law
//! lists every bill printed since 2013 with its House, year and, for most,
//! its number. A Kenya Law bill links to a held bill when:
//!
//! 1. the held bill is already linked to it;
//! 2. both carry the same printed number;
//! 3. both have the same name and year; or
//! 4. both have the same name, the held bill states no year or number, Kenya
//!    Law has only one bill by that name, and that bill was published before
//!    our first debate of it, in the same Parliament.
//!
//! A held bill that two Kenya Law bills would claim is left alone and the
//! claim reported. Kenya Law bills that link to nothing are added as new
//! bills, named the way we name bills. When that name is taken, the year is
//! added ("Finance Bill, 2019").

use std::collections::{HashMap, HashSet};

use chrono::NaiveDate;
use msingi::dates::parliament_for_date;
use msingi::kenya_law::KenyaLawScraper;
use msingi::{House, KenyaLawBill};
use serde::Serialize;
use uuid::Uuid;

use crate::Result;
use crate::bill_name::{alnum_key, official_bill_name};
use crate::postgres::PostgresStore;
use crate::store::{DataStore, IngestionRunCompletion, IngestionRunStatus};

/// The `data_sources` key Kenya Law runs are recorded under.
pub const KENYA_LAW_SOURCE_KEY: &str = "kenya-law";

/// A held bill as the matcher sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldBill {
    pub id: Uuid,
    pub name: String,
    pub bill_number: Option<String>,
    pub year: Option<i32>,
    /// The Kenya Law work it is already linked to.
    pub kenya_law_work: Option<String>,
    /// The date of its first debate in a Hansard we hold.
    pub first_debated: Option<NaiveDate>,
}

/// Why a Kenya Law bill was linked to a held bill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkBasis {
    AlreadyLinked,
    Number,
    NameAndYear,
    OnlyBillByName,
}

/// What to do with the Kenya Law listing.
#[derive(Debug, Default)]
pub struct KenyaLawPlan {
    /// Held bill, Kenya Law bill, why.
    pub links: Vec<(Uuid, KenyaLawBill, LinkBasis)>,
    /// Name to give the new bill, Kenya Law bill.
    pub new_bills: Vec<(String, KenyaLawBill)>,
    /// Kenya Law bills that claim a held bill another one also claims.
    pub contested: Vec<KenyaLawBill>,
    /// Kenya Law bills that repeat another's House, name and year.
    pub duplicates: Vec<KenyaLawBill>,
    /// Kenya Law bills whose name we could not make unique.
    pub unnamed: Vec<KenyaLawBill>,
}

/// "The Finance Bill, 2019" and "Finance Bill" -> "financebill".
fn name_key(name: &str) -> String {
    alnum_key(&official_bill_name(name).unwrap_or_else(|| name.to_string()))
}

/// "National Assembly Bill No. 45 of 2024" -> "nationalassemblybillno45of2024".
fn number_key(number: &str) -> String {
    alnum_key(number)
}

/// The House a printed number names, when it names one.
fn numbered_house(number: &str) -> Option<House> {
    let lower = number.to_lowercase();
    if lower.contains("national assembly") {
        Some(House::NationalAssembly)
    } else if lower.contains("senate") {
        Some(House::Senate)
    } else {
        None
    }
}

/// The name a new bill is stored under: our form of Kenya Law's title, with
/// the year added when the plain name is taken, and then the number or House.
///
/// The plain name is kept only for a title Kenya Law uses once and we hold
/// no bill by. Hansard mentions are stored by name, so a recurring title
/// ("Constitution of Kenya (Amendment) Bill") stored plain would collect
/// every later year's debates.
fn new_bill_name(bill: &KenyaLawBill, taken: &HashSet<String>, unique: bool) -> Option<String> {
    let plain = official_bill_name(&bill.title)?;
    if unique && !taken.contains(&plain.to_lowercase()) {
        return Some(plain);
    }
    let dated = format!("{plain}, {}", bill.year);
    if !taken.contains(&dated.to_lowercase()) {
        return Some(dated);
    }
    // Two bills of one title and year: the number, or the House, tells
    // them apart.
    let qualifier = bill.bill_number().unwrap_or_else(|| bill.house.to_string());
    let qualified = format!("{dated} ({qualifier})");
    (!taken.contains(&qualified.to_lowercase())).then_some(qualified)
}

/// Match Kenya Law's listing against the held bills. Pure, so it is tested
/// without a database.
pub fn plan(held: &[HeldBill], listed: Vec<KenyaLawBill>) -> KenyaLawPlan {
    let mut out = KenyaLawPlan::default();

    // Kenya Law sometimes lists one bill twice, once under its number and
    // once under its date. Keep the numbered entry. Two numbered entries are
    // two bills, even with one title: a House can print two "Constitution
    // of Kenya (Amendment) Bill, 2019".
    let mut listed = listed;
    listed.sort_by_key(|bill| bill.number.is_none());
    let mut seen = HashSet::new();
    let mut bills = Vec::new();
    for bill in listed {
        let key = (bill.house, name_key(&bill.title), bill.year);
        if bill.number.is_some() || seen.insert(key.clone()) {
            seen.insert(key);
            bills.push(bill);
        } else {
            out.duplicates.push(bill);
        }
    }

    let by_work: HashMap<&str, Uuid> = held
        .iter()
        .filter_map(|bill| Some((bill.kenya_law_work.as_deref()?, bill.id)))
        .collect();
    let linked: HashSet<Uuid> = by_work.values().copied().collect();
    // The bill's own title is the shortest of the held rows that carry its
    // number; the others are debate headings that quote it.
    let mut by_number: HashMap<String, &HeldBill> = HashMap::new();
    for bill in held {
        let Some(key) = bill.bill_number.as_deref().map(number_key) else {
            continue;
        };
        if key.is_empty() {
            continue;
        }
        let shorter = by_number
            .get(&key)
            .is_none_or(|other| name_key(&bill.name).len() < name_key(&other.name).len());
        if shorter {
            by_number.insert(key, bill);
        }
    }
    let mut by_name: HashMap<String, Vec<&HeldBill>> = HashMap::new();
    for bill in held {
        by_name.entry(name_key(&bill.name)).or_default().push(bill);
    }
    let mut listed_per_name: HashMap<String, usize> = HashMap::new();
    for bill in &bills {
        *listed_per_name.entry(name_key(&bill.title)).or_default() += 1;
    }

    let mut claims: Vec<(Uuid, KenyaLawBill, LinkBasis)> = Vec::new();
    let mut unmatched = Vec::new();
    for bill in bills {
        if let Some(id) = by_work.get(bill.work.as_str()) {
            claims.push((*id, bill, LinkBasis::AlreadyLinked));
            continue;
        }
        if let Some(held) = bill
            .bill_number()
            .and_then(|number| by_number.get(&number_key(&number)))
            && !linked.contains(&held.id)
        {
            claims.push((held.id, bill, LinkBasis::Number));
            continue;
        }
        let key = name_key(&bill.title);
        let named: Vec<&HeldBill> = by_name
            .get(&key)
            .map(|named| {
                named
                    .iter()
                    .copied()
                    .filter(|held| !linked.contains(&held.id))
                    // A held number naming the other House is another bill.
                    .filter(|held| {
                        held.bill_number
                            .as_deref()
                            .and_then(numbered_house)
                            .is_none_or(|house| house == bill.house)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let same_year: Vec<&HeldBill> = named
            .iter()
            .copied()
            .filter(|held| held.year == Some(bill.year))
            .collect();
        if !same_year.is_empty() {
            // Same-named rows of one year are the same bill, stored twice
            // ("Finance Bill" and "Finance Bill, 2024"). Each gets the link.
            for held in &same_year {
                claims.push((held.id, bill.clone(), LinkBasis::NameAndYear));
            }
            continue;
        }
        // Bills lapse when a Parliament ends, so a bill first debated in one
        // Parliament was published in the same one, before the debate.
        let undated: Vec<&HeldBill> = named
            .iter()
            .copied()
            .filter(|held| held.year.is_none() && held.bill_number.is_none())
            .filter(|held| {
                held.first_debated.is_some_and(|debated| {
                    bill.date <= debated
                        && parliament_for_date(bill.date) == parliament_for_date(debated)
                })
            })
            .collect();
        if let [held] = undated.as_slice()
            && listed_per_name.get(&key) == Some(&1)
        {
            claims.push((held.id, bill, LinkBasis::OnlyBillByName));
            continue;
        }
        unmatched.push(bill);
    }

    // A held bill claimed by two Kenya Law bills cannot tell which is its
    // own. Both claims are dropped and reported.
    let mut claim_counts: HashMap<Uuid, HashSet<String>> = HashMap::new();
    for (id, bill, _) in &claims {
        claim_counts
            .entry(*id)
            .or_default()
            .insert(bill.work.clone());
    }
    let mut contested_works = HashSet::new();
    for (id, bill, basis) in claims {
        if claim_counts.get(&id).is_some_and(|works| works.len() > 1) {
            if contested_works.insert(bill.work.clone()) {
                out.contested.push(bill);
            }
        } else {
            out.links.push((id, bill, basis));
        }
    }
    // A contested bill may still have an uncontested link elsewhere.
    let linked_works: HashSet<&str> = out
        .links
        .iter()
        .map(|(_, bill, _)| bill.work.as_str())
        .collect();
    out.contested
        .retain(|bill| !linked_works.contains(bill.work.as_str()));

    let mut taken: HashSet<String> = held.iter().map(|bill| bill.name.to_lowercase()).collect();
    for bill in unmatched {
        let key = name_key(&bill.title);
        let unique = listed_per_name.get(&key) == Some(&1) && !by_name.contains_key(&key);
        match new_bill_name(&bill, &taken, unique) {
            Some(name) => {
                taken.insert(name.to_lowercase());
                out.new_bills.push((name, bill));
            }
            None => out.unnamed.push(bill),
        }
    }
    out
}

/// What one run did.
#[derive(Debug, Default, Serialize)]
pub struct KenyaLawReport {
    pub listed: u64,
    pub linked: HashMap<LinkBasis, u64>,
    pub added: u64,
    pub contested: Vec<String>,
    pub duplicates: Vec<String>,
    pub unnamed: Vec<String>,
    pub failed: Vec<String>,
}

impl KenyaLawReport {
    /// The run's accounting. Every listed bill is processed: linked or added
    /// is a success, a duplicate entry is skipped, and a contested or
    /// unnamed bill is skipped and makes the run partial.
    pub fn completion(&self) -> IngestionRunCompletion {
        let succeeded = self.linked.values().sum::<u64>() + self.added;
        let failed = self.failed.len() as u64;
        let skipped = self.listed.saturating_sub(succeeded + failed);
        let left_out = self.contested.len() + self.unnamed.len() + self.failed.len();
        IngestionRunCompletion {
            status: if left_out == 0 {
                IngestionRunStatus::Succeeded
            } else {
                IngestionRunStatus::Partial
            },
            discovered: self.listed,
            processed: self.listed,
            succeeded,
            skipped,
            failed,
            error_message: (left_out > 0)
                .then(|| format!("{left_out} Kenya Law bill(s) were not linked or added")),
            error_metadata: if left_out > 0 {
                serde_json::json!({
                    "contested": self.contested,
                    "unnamed": self.unnamed,
                    "failed": self.failed,
                })
            } else {
                serde_json::json!({})
            },
        }
    }
}

fn describe(bill: &KenyaLawBill) -> String {
    format!("{} ({}, {})", bill.title, bill.house, bill.url)
}

/// Read Kenya Law's listing, link our bills to it and add the rest. A dry
/// run plans the same and writes nothing but the run record.
pub async fn sync_kenya_law_bills(
    scraper: &KenyaLawScraper,
    store: &PostgresStore,
    dry_run: bool,
) -> Result<KenyaLawReport> {
    let run_id = store
        .start_ingestion_run(
            KENYA_LAW_SOURCE_KEY,
            serde_json::json!({ "operation": "kenya_law_bills", "dry_run": dry_run }),
        )
        .await?;
    let result = sync(scraper, store, dry_run).await;
    let completion = match &result {
        Ok(report) => report.completion(),
        Err(error) => IngestionRunCompletion {
            status: IngestionRunStatus::Failed,
            discovered: 0,
            processed: 0,
            succeeded: 0,
            skipped: 0,
            failed: 0,
            error_message: Some(error.to_string()),
            error_metadata: serde_json::json!({}),
        },
    };
    store.finish_ingestion_run(run_id, &completion).await?;
    result
}

async fn sync(
    scraper: &KenyaLawScraper,
    store: &PostgresStore,
    dry_run: bool,
) -> Result<KenyaLawReport> {
    let listed = scraper.fetch_bills().await?;
    let held = store.held_bills().await?;
    let mut report = KenyaLawReport {
        listed: listed.len() as u64,
        ..Default::default()
    };
    let plan = plan(&held, listed);
    report.contested = plan.contested.iter().map(describe).collect();
    report.duplicates = plan.duplicates.iter().map(describe).collect();
    report.unnamed = plan.unnamed.iter().map(describe).collect();

    // A held bill can take the link of only one Kenya Law bill, but one
    // Kenya Law bill can link several held rows. Count each Kenya Law bill
    // once.
    let mut counted = HashSet::new();
    for (id, bill, basis) in &plan.links {
        let stored = if dry_run {
            Ok(())
        } else {
            store.link_kenya_law_bill(*id, bill).await
        };
        match stored {
            Ok(()) => {
                if counted.insert(bill.work.clone()) {
                    *report.linked.entry(*basis).or_default() += 1;
                }
            }
            Err(error) => report.failed.push(format!("{}: {error}", describe(bill))),
        }
    }
    for (name, bill) in &plan.new_bills {
        let stored = if dry_run {
            Ok(true)
        } else {
            store.insert_kenya_law_bill(name, bill).await
        };
        match stored {
            Ok(true) => report.added += 1,
            Ok(false) => report.unnamed.push(describe(bill)),
            Err(error) => report.failed.push(format!("{}: {error}", describe(bill))),
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(house: House, title: &str, year: i32, number: Option<u32>) -> KenyaLawBill {
        let side = match house {
            House::NationalAssembly => "na",
            House::Senate => "senate",
            House::Joint => unreachable!("Kenya Law lists no joint-sitting bills"),
        };
        let work = match number {
            Some(number) => format!("/akn/ke/bill/{side}/{year}/{number}"),
            None => format!("/akn/ke/bill/{side}/{year}-01-01/{}", alnum_key(title)),
        };
        KenyaLawBill {
            house,
            title: title.to_string(),
            year,
            number,
            date: NaiveDate::from_ymd_opt(year, 1, 1).unwrap(),
            url: format!("https://kenyalaw.org{work}/eng@{year}-01-01"),
            work,
        }
    }

    fn held(id: u128, name: &str, number: Option<&str>, year: Option<i32>) -> HeldBill {
        HeldBill {
            id: Uuid::from_u128(id),
            name: name.to_string(),
            bill_number: number.map(str::to_string),
            year,
            kenya_law_work: None,
            first_debated: None,
        }
    }

    fn linked(plan: &KenyaLawPlan) -> Vec<(u128, &str, LinkBasis)> {
        let mut links: Vec<_> = plan
            .links
            .iter()
            .map(|(id, bill, basis)| (id.as_u128(), bill.title.as_str(), *basis))
            .collect();
        links.sort();
        links
    }

    #[test]
    fn links_by_number_before_name() {
        let held = [
            held(
                1,
                "Finance Bill",
                Some("National Assembly Bill No. 30 of 2024"),
                Some(2024),
            ),
            held(
                2,
                "Report On President's Reservations On The Finance Bill",
                Some("National Assembly Bill No. 30 of 2024"),
                Some(2024),
            ),
        ];
        let plan = plan(
            &held,
            vec![listed(
                House::NationalAssembly,
                "The Finance Bill, 2024",
                2024,
                Some(30),
            )],
        );
        assert_eq!(
            linked(&plan),
            [(1, "The Finance Bill, 2024", LinkBasis::Number)]
        );
        assert!(plan.new_bills.is_empty());
    }

    #[test]
    fn same_name_rows_of_one_year_all_take_the_link() {
        let held = [
            held(1, "Division Of Revenue Bill, 2023", None, Some(2023)),
            held(2, "Division Of Revenue Bill", None, Some(2023)),
        ];
        let plan = plan(
            &held,
            vec![listed(
                House::NationalAssembly,
                "The Division of Revenue Bill, 2023",
                2023,
                None,
            )],
        );
        assert_eq!(
            linked(&plan),
            [
                (
                    1,
                    "The Division of Revenue Bill, 2023",
                    LinkBasis::NameAndYear
                ),
                (
                    2,
                    "The Division of Revenue Bill, 2023",
                    LinkBasis::NameAndYear
                ),
            ]
        );
    }

    #[test]
    fn an_undated_bill_links_only_when_kenya_law_has_one_by_that_name() {
        let mut nuts = held(1, "Nuts And Oil Crops Development Bill", None, None);
        nuts.first_debated = NaiveDate::from_ymd_opt(2024, 2, 1);
        let mut finance = held(2, "Finance Bill", None, None);
        finance.first_debated = NaiveDate::from_ymd_opt(2020, 6, 1);
        let held = [nuts, finance];
        let plan = plan(
            &held,
            vec![
                listed(
                    House::Senate,
                    "The Nuts and Oil Crops Development Bill, 2023",
                    2023,
                    Some(5),
                ),
                listed(
                    House::NationalAssembly,
                    "The Finance Bill, 2019",
                    2019,
                    Some(1),
                ),
                listed(
                    House::NationalAssembly,
                    "The Finance Bill, 2020",
                    2020,
                    Some(2),
                ),
            ],
        );
        assert_eq!(
            linked(&plan),
            [(
                1,
                "The Nuts and Oil Crops Development Bill, 2023",
                LinkBasis::OnlyBillByName
            )]
        );
        let names: Vec<&str> = plan
            .new_bills
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(names, ["Finance Bill, 2019", "Finance Bill, 2020"]);
    }

    #[test]
    fn a_name_only_link_must_come_from_the_same_parliament() {
        // We first debated it in 2023, in the 13th Parliament; Kenya Law's
        // only bill by that name is from 2019, the 12th.
        let mut contract = held(1, "Law Of Contract (Amendment) Bill", None, None);
        contract.first_debated = NaiveDate::from_ymd_opt(2023, 5, 1);
        let plan = plan(
            &[contract],
            vec![listed(
                House::NationalAssembly,
                "The Law of Contract (Amendment) Bill, 2019",
                2019,
                Some(1),
            )],
        );
        assert!(plan.links.is_empty());
        assert_eq!(
            plan.new_bills[0].0,
            "Law Of Contract (Amendment) Bill, 2019"
        );
    }

    #[test]
    fn new_bills_take_the_plain_name_when_free() {
        let plan = plan(
            &[],
            vec![listed(
                House::NationalAssembly,
                "The Online Safety Bill, 2026",
                2026,
                None,
            )],
        );
        assert_eq!(plan.new_bills[0].0, "Online Safety Bill");
    }

    #[test]
    fn a_number_naming_the_other_house_blocks_a_name_match() {
        let held = [held(
            1,
            "County Licensing (Uniform Procedures) Bill",
            Some("Senate Bill No. 4 of 2024"),
            Some(2024),
        )];
        let plan = plan(
            &held,
            vec![listed(
                House::NationalAssembly,
                "The County Licensing (Uniform Procedures) Bill, 2024",
                2024,
                None,
            )],
        );
        assert!(plan.links.is_empty());
        assert_eq!(
            plan.new_bills[0].0,
            "County Licensing (Uniform Procedures) Bill, 2024"
        );
    }

    #[test]
    fn keeps_existing_links_and_drops_listing_duplicates() {
        let mut already = held(1, "Online Safety Bill", None, Some(2026));
        already.kenya_law_work = Some("/akn/ke/bill/na/2026/7".to_string());
        let plan = plan(
            &[already],
            vec![
                listed(
                    House::NationalAssembly,
                    "The Online Safety Bill, 2026",
                    2026,
                    None,
                ),
                listed(
                    House::NationalAssembly,
                    "The Online Safety Bill, 2026",
                    2026,
                    Some(7),
                ),
            ],
        );
        assert_eq!(
            linked(&plan),
            [(1, "The Online Safety Bill, 2026", LinkBasis::AlreadyLinked)]
        );
        assert_eq!(plan.duplicates.len(), 1);
        assert!(plan.new_bills.is_empty());
    }

    #[test]
    fn two_claims_on_one_bill_are_both_dropped() {
        // Two numbered Kenya Law bills of one year with the same name:
        // the held row has neither number to tell them apart.
        let held = [held(1, "Tax Laws (Amendment) Bill", None, Some(2024))];
        let plan = plan(
            &held,
            vec![
                listed(
                    House::NationalAssembly,
                    "The Tax Laws (Amendment) Bill, 2024",
                    2024,
                    Some(12),
                ),
                listed(
                    House::Senate,
                    "The Tax Laws (Amendment) Bill, 2024",
                    2024,
                    Some(40),
                ),
            ],
        );
        assert!(plan.links.is_empty());
        assert_eq!(plan.contested.len(), 2);
    }

    #[test]
    fn same_title_bills_of_one_year_are_all_kept_and_named_apart() {
        let plan = plan(
            &[],
            vec![
                listed(
                    House::NationalAssembly,
                    "The Constitution of Kenya (Amendment) Bill, 2019",
                    2019,
                    Some(11),
                ),
                listed(
                    House::NationalAssembly,
                    "The Constitution of Kenya (Amendment) Bill, 2019",
                    2019,
                    Some(12),
                ),
                listed(
                    House::Senate,
                    "The Constitution of Kenya (Amendment) Bill, 2019",
                    2019,
                    Some(2),
                ),
            ],
        );
        assert!(plan.duplicates.is_empty());
        let mut names: Vec<&str> = plan
            .new_bills
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "Constitution Of Kenya (Amendment) Bill, 2019",
                "Constitution Of Kenya (Amendment) Bill, 2019 (National Assembly Bill No. 12 of 2019)",
                "Constitution Of Kenya (Amendment) Bill, 2019 (Senate Bill No. 2 of 2019)",
            ]
        );
    }

    #[test]
    fn completion_balances() {
        let report = KenyaLawReport {
            listed: 10,
            linked: HashMap::from([(LinkBasis::Number, 4)]),
            added: 3,
            duplicates: vec!["d".into()],
            contested: vec!["c".into()],
            failed: vec!["f".into()],
            ..Default::default()
        };
        let completion = report.completion();
        assert_eq!(completion.succeeded, 7);
        assert_eq!(completion.failed, 1);
        assert_eq!(completion.skipped, 2);
        assert_eq!(completion.status, IngestionRunStatus::Partial);
        assert!(completion.validate().is_ok());
    }
}
