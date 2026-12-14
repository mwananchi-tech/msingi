//! Committees, their members and their reports, from parliament.go.ke.
//!
//! Parliament prints members' names its own way: "HON. NYIKAL WAMBURA
//! JAMES", "Hon. Owino, Martin Peters", "Sen. Justice (Rtd.) Stewart
//! Madzayo, EGH, MP". Our members come from mzalendo as "Nyikal Wambura
//! James", "Martin Peters Owino", "Justice Stewart Madzayo". Both reduce to
//! the same set of name words once titles and honours are dropped, so a
//! printed name links to the one member of the House with the same words,
//! or, failing that, the one member whose words contain the printed ones or
//! are contained by them, sharing at least two. Anything else stays
//! unlinked and is reported.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

use msingi::source::CommitteeSource;
use msingi::{CommitteeDetail, House, ParliamentCommittee};
use serde::Serialize;
use uuid::Uuid;

use crate::Result;
use crate::parliament_sources::PARLIAMENT_SOURCE_KEY;
use crate::postgres::PostgresStore;
use crate::store::{DataStore, IngestionRunCompletion, IngestionRunStatus};

/// Pause between committee pages, so a refresh sends at most one request a
/// second.
const PAGE_INTERVAL: Duration = Duration::from_secs(1);

/// Titles, honours and post-nominals that say nothing about who a member is.
const NOT_NAMES: &[&str] = &[
    "hon",
    "honourable",
    "honorable",
    "sen",
    "senator",
    "mp",
    "dr",
    "prof",
    "eng",
    "amb",
    "rtd",
    "retired",
    "justice",
    "gen",
    "col",
    "capt",
    "cpa",
    "arch",
    "mr",
    "mrs",
    "ms",
    "miss",
    "egh",
    "ebs",
    "cbs",
    "mbs",
    "hsc",
    "ogw",
    "fcpa",
    "phd",
    "pastor",
    "bishop",
    "rev",
    "dr.",
    "the",
    "h.e",
    "he",
];

/// The words of a name that identify the person, lowercased, without titles
/// or initials. Apostrophes are dropped so "Ng'ang'a" and "Nganga" agree.
pub fn name_words(name: &str) -> BTreeSet<String> {
    let cleaned: String = name
        .to_lowercase()
        .chars()
        .filter(|c| *c != '\'' && *c != '’')
        .map(fold_accent)
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    cleaned
        .split_whitespace()
        .filter(|word| word.chars().count() > 1 && !NOT_NAMES.contains(word))
        .map(str::to_string)
        .collect()
}

/// "MÁNAIBA" and "Manaiba" are one name.
fn fold_accent(c: char) -> char {
    match c {
        'á' | 'à' | 'â' | 'ä' | 'ã' => 'a',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'í' | 'ì' | 'î' | 'ï' => 'i',
        'ó' | 'ò' | 'ô' | 'ö' | 'õ' => 'o',
        'ú' | 'ù' | 'û' | 'ü' => 'u',
        _ => c,
    }
}

/// Whether two name words are one spelt two ways: equal, or, for words of
/// five letters or more, one letter added, dropped or changed ("Phylis" and
/// "Phyllis", "Aladwa" and "Aldwa"), or two neighbouring letters swapped
/// ("Sunkuyia" and "Sunkuiya").
fn same_word(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.len().min(b.len()) < 5 || a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    if a.len() == b.len() {
        let differ: Vec<usize> = (0..a.len()).filter(|&i| a[i] != b[i]).collect();
        if let [i, j] = differ.as_slice()
            && *j == i + 1
            && a[*i] == b[*j]
            && a[*j] == b[*i]
        {
            return true;
        }
    }
    // One edit at most: skip the common prefix and suffix and see what is
    // left.
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..]
        .iter()
        .rev()
        .zip(b[prefix..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    a.len() - prefix - suffix <= 1 && b.len() - prefix - suffix <= 1
}

/// Whether every word of `fewer` has a spelling in `more`, each used once.
fn words_covered(fewer: &BTreeSet<String>, more: &BTreeSet<String>) -> bool {
    let mut left: Vec<&String> = more.iter().collect();
    fewer.iter().all(
        |word| match left.iter().position(|other| same_word(word, other)) {
            Some(at) => {
                left.remove(at);
                true
            }
            None => false,
        },
    )
}

/// A member of a House, as the matcher sees them. A member may appear more
/// than once, under each spelling we know: the member list's, and the ones
/// Hansard's speakers linked to them use.
#[derive(Debug, Clone)]
pub struct HouseMember {
    pub id: Uuid,
    pub house: House,
    pub name: String,
}

/// Members of each House indexed by their name words.
pub struct MemberMatcher {
    members: Vec<(House, BTreeSet<String>, Uuid)>,
}

impl MemberMatcher {
    pub fn new(members: &[HouseMember]) -> Self {
        Self {
            members: members
                .iter()
                .map(|member| (member.house, name_words(&member.name), member.id))
                .collect(),
        }
    }

    /// The one member of `house` the printed name can only be.
    pub fn find(&self, house: House, printed: &str) -> Option<Uuid> {
        let words = name_words(printed);
        if words.len() < 2 {
            return None;
        }
        let same_house = || self.members.iter().filter(move |(h, _, _)| *h == house);
        let exact = distinct(
            same_house()
                .filter(|(_, member, _)| *member == words)
                .map(|(_, _, id)| *id),
        );
        if let [id] = exact.as_slice() {
            return Some(*id);
        }
        if exact.len() > 1 {
            return None;
        }
        let close = distinct(
            same_house()
                .filter(|(_, member, _)| {
                    member.intersection(&words).count() >= 2
                        && (member.is_subset(&words) || words.is_subset(member))
                })
                .map(|(_, _, id)| *id),
        );
        match close.as_slice() {
            [id] => return Some(*id),
            [_, _, ..] => return None,
            [] => {}
        }
        // Last, allow a letter's difference in long words, still requiring
        // two words and a single candidate.
        let spelt = distinct(
            same_house()
                .filter(|(_, member, _)| {
                    let (fewer, more) = if member.len() <= words.len() {
                        (member, &words)
                    } else {
                        (&words, member)
                    };
                    fewer.len() >= 2 && words_covered(fewer, more)
                })
                .map(|(_, _, id)| *id),
        );
        match spelt.as_slice() {
            [id] => Some(*id),
            _ => None,
        }
    }
}

/// The members a match found, each once: one member's two spellings are
/// one candidate, not two.
fn distinct(ids: impl Iterator<Item = Uuid>) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = ids.collect();
    ids.sort();
    ids.dedup();
    ids
}

/// What one refresh did.
#[derive(Debug, Default, Serialize)]
pub struct CommitteesReport {
    pub committees: u64,
    pub members: u64,
    pub members_linked: u64,
    pub reports: u64,
    pub deactivated_committees: u64,
    /// Reports linked to the bill their title names, after the refresh.
    pub reports_about_bills: u64,
    /// "Committee: printed name" for members no member of the House matched.
    pub unlinked: Vec<String>,
    /// Menus and pages that could not be read.
    pub failed: Vec<String>,
}

impl CommitteesReport {
    /// The run's accounting, per committee page. Unlinked members leave the
    /// run successful: the committee is stored, and the name is reported.
    pub fn completion(&self, discovered: u64) -> IngestionRunCompletion {
        let failed = self.failed.len() as u64;
        let processed = self.committees + failed;
        IngestionRunCompletion {
            status: if failed == 0 {
                IngestionRunStatus::Succeeded
            } else {
                IngestionRunStatus::Partial
            },
            discovered: discovered.max(processed),
            processed,
            succeeded: self.committees,
            skipped: 0,
            failed,
            error_message: (failed > 0)
                .then(|| format!("{failed} committee menu(s) or page(s) could not be read")),
            error_metadata: if failed > 0 {
                serde_json::json!({ "failed": self.failed })
            } else {
                serde_json::json!({})
            },
        }
    }
}

/// Read both Houses' committee menus and every committee's page, and store
/// the committees, their members (linked to that Parliament's members where
/// the name allows) and their reports. Only the sitting Parliament has
/// committees on parliament.go.ke, so that is the only one read. A dry run
/// reads and matches but writes only the run record.
pub async fn sync_committees<S: CommitteeSource + ?Sized>(
    scraper: &S,
    store: &PostgresStore,
    dry_run: bool,
) -> Result<CommitteesReport> {
    let parliament = msingi::parliament::current_parliament();
    let run_id = store
        .start_ingestion_run(
            PARLIAMENT_SOURCE_KEY,
            serde_json::json!({
                "operation": "committees",
                "parliament": parliament,
                "dry_run": dry_run,
            }),
        )
        .await?;
    let mut discovered = 0u64;
    let result = sync(scraper, store, parliament, dry_run, &mut discovered).await;
    let completion = match &result {
        Ok(report) => report.completion(discovered),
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

async fn sync<S: CommitteeSource + ?Sized>(
    scraper: &S,
    store: &PostgresStore,
    parliament: &str,
    dry_run: bool,
    discovered: &mut u64,
) -> Result<CommitteesReport> {
    let matcher = MemberMatcher::new(&store.house_members(parliament).await?);
    let mut report = CommitteesReport::default();
    for house in [House::NationalAssembly, House::Senate] {
        let committees = match scraper.committees(house, parliament).await {
            Ok(committees) => committees,
            Err(error) => {
                report
                    .failed
                    .push(format!("{house} committee menu: {error}"));
                continue;
            }
        };
        *discovered += committees.len() as u64;
        let mut seen = HashSet::new();
        let mut complete = true;
        for committee in &committees {
            tokio::time::sleep(PAGE_INTERVAL).await;
            let detail = match scraper.committee(committee).await {
                Ok(detail) => detail,
                Err(error) => {
                    report.failed.push(format!("{}: {error}", committee.url));
                    complete = false;
                    continue;
                }
            };
            seen.insert(external_key(&detail.committee));
            let links = link_members(&matcher, &detail, &mut report);
            report.committees += 1;
            report.members += detail.members.len() as u64;
            report.reports += detail.reports.len() as u64;
            if !dry_run && let Err(error) = store.store_committee(&detail, &links).await {
                report.committees -= 1;
                report.failed.push(format!("{}: {error}", committee.url));
                complete = false;
            }
        }
        // A committee gone from a menu that was read in full is no longer
        // sitting. A partial read keeps what it did not see.
        if complete && !dry_run {
            let keep: Vec<String> = seen.into_iter().collect();
            report.deactivated_committees += store
                .deactivate_committees(house, parliament, &keep)
                .await?;
        }
    }
    // New reports, and bills added since the last refresh, get their links.
    if !dry_run {
        report.reports_about_bills = store.link_committee_reports(false).await?.linked;
    }
    Ok(report)
}

/// The key a committee is stored under: its node, or its URL.
pub fn external_key(committee: &ParliamentCommittee) -> String {
    committee
        .node
        .clone()
        .unwrap_or_else(|| committee.url.clone())
}

/// Each printed name's member, in the page's order.
fn link_members(
    matcher: &MemberMatcher,
    detail: &CommitteeDetail,
    report: &mut CommitteesReport,
) -> HashMap<String, Uuid> {
    let mut links = HashMap::new();
    for member in &detail.members {
        match matcher.find(detail.committee.house, &member.name) {
            Some(id) => {
                report.members_linked += 1;
                links.insert(member.name.clone(), id);
            }
            None => report
                .unlinked
                .push(format!("{}: {}", detail.committee.name, member.name)),
        }
    }
    links
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(id: u128, house: House, name: &str) -> HouseMember {
        HouseMember {
            id: Uuid::from_u128(id),
            house,
            name: name.to_string(),
        }
    }

    fn matcher() -> MemberMatcher {
        MemberMatcher::new(&[
            member(1, House::NationalAssembly, "Nyikal Wambura James"),
            member(2, House::NationalAssembly, "Martin Peters Owino"),
            member(3, House::NationalAssembly, "Owino John Walter"),
            member(4, House::NationalAssembly, "Babu Owino"),
            member(5, House::NationalAssembly, "Pukose Robert"),
            member(6, House::NationalAssembly, "Reuben Kiborek"),
            member(7, House::Senate, "Justice Stewart Madzayo"),
            member(8, House::Senate, "Olekina Ledama"),
            member(9, House::Senate, "Cheburet Kiprono Chemitei"),
            member(10, House::NationalAssembly, "Alice Ng'ang'a"),
            member(11, House::NationalAssembly, "Bartoo Phyllis Jepkemoi"),
            member(12, House::NationalAssembly, "Ichung’wah Antony Kimani"),
            member(13, House::NationalAssembly, "Omwera George Aldwa"),
            member(14, House::NationalAssembly, "Taitumu Julius Manaiba"),
        ])
    }

    #[test]
    fn matches_parliaments_spellings() {
        let m = matcher();
        let na = House::NationalAssembly;
        assert_eq!(
            m.find(na, "HON. NYIKAL WAMBURA JAMES"),
            Some(Uuid::from_u128(1))
        );
        assert_eq!(
            m.find(na, "Hon. Owino, Martin Peters"),
            Some(Uuid::from_u128(2))
        );
        assert_eq!(
            m.find(na, "HON. (DR.) PUKOSE ROBERT"),
            Some(Uuid::from_u128(5))
        );
        assert_eq!(m.find(na, "HON. REUBEN  KIBOREK"), Some(Uuid::from_u128(6)));
        assert_eq!(m.find(na, "Hon. Alice Nganga"), Some(Uuid::from_u128(10)));
        let senate = House::Senate;
        assert_eq!(
            m.find(senate, "Sen. Justice (Rtd.) Stewart Madzayo, EGH, MP"),
            Some(Uuid::from_u128(7))
        );
        // A trailing initial is not a name word.
        assert_eq!(
            m.find(senate, "Sen. Cheburet Kiprono Chemitei V."),
            Some(Uuid::from_u128(9))
        );
    }

    #[test]
    fn allows_a_letter_of_difference_in_long_words() {
        let m = matcher();
        let na = House::NationalAssembly;
        assert_eq!(
            m.find(na, "HON. (PROF.) BARTOO PHYLIS JEPKEMOI"),
            Some(Uuid::from_u128(11))
        );
        assert_eq!(
            m.find(na, "Hon. Ichung'wah, Anthony Kimani"),
            Some(Uuid::from_u128(12))
        );
        assert_eq!(
            m.find(na, "HON. OMWERA GEORGE ALADWA"),
            Some(Uuid::from_u128(13))
        );
        assert_eq!(
            m.find(na, "HON. TAITUMU JULIUS MÁNAIBA"),
            Some(Uuid::from_u128(14))
        );
        assert!(same_word("ferdinard", "ferdinand"));
        assert!(same_word("sunkuyia", "sunkuiya"));
        assert!(!same_word("sunkuyia", "sunkiuya"));
        assert!(!same_word("kibet", "kiprop"));
        assert!(!same_word("ali", "alu"));
    }

    #[test]
    fn never_guesses_between_namesakes_or_across_houses() {
        let m = matcher();
        // Three Owinos; one surname alone is no one.
        assert_eq!(m.find(House::NationalAssembly, "HON. OWINO"), None);
        assert_eq!(m.find(House::Senate, "HON. NYIKAL WAMBURA JAMES"), None);
    }

    #[test]
    fn a_longer_printed_name_matches_the_shorter_one_we_hold() {
        let m = matcher();
        assert_eq!(
            m.find(House::Senate, "Sen. Olekina Ledama Nkoitiko"),
            Some(Uuid::from_u128(8))
        );
    }

    #[test]
    fn a_member_matches_by_the_name_hansard_uses_for_them() {
        // Our member list spells him "Julius Kipbirwot Meli"; Parliament's
        // committee pages print "MELLY, JULIUS KIPBIWOTT", and Hansard
        // names him "Hon. Julius Melly".
        let m = MemberMatcher::new(&[
            member(1, House::NationalAssembly, "Julius Kipbirwot Meli"),
            member(1, House::NationalAssembly, "Hon. Julius Melly"),
            member(2, House::NationalAssembly, "Julius Kimani"),
        ]);
        let na = House::NationalAssembly;
        assert_eq!(
            m.find(na, "HON. MELLY, JULIUS KIPBIWOTT"),
            Some(Uuid::from_u128(1))
        );
        assert_eq!(
            m.find(na, "Hon. Kibiwot, Julius Melly"),
            Some(Uuid::from_u128(1))
        );
        // Both spellings match an exact name; still one member.
        assert_eq!(m.find(na, "Julius Melly"), Some(Uuid::from_u128(1)));
    }

    #[test]
    fn completion_counts_pages() {
        let report = CommitteesReport {
            committees: 40,
            failed: vec!["x".into()],
            ..Default::default()
        };
        let completion = report.completion(41);
        assert_eq!(completion.processed, 41);
        assert_eq!(completion.status, IngestionRunStatus::Partial);
        assert!(completion.validate().is_ok());
    }
}
