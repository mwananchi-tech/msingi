//! Parsing for parliament.go.ke's committee menus and committee pages.
//!
//! Each House lists its committees in a menu: the National Assembly in the
//! "The National Assembly Committees" block on every page of its section,
//! the Senate in the "Senate Committees" accordion. Both group committees
//! under a category ("Departmental Committees", "Standing Committees").
//! A committee's page is a Drupal node with fields for its chair, vice
//! chair, members, secretariat and reports.

use std::collections::HashSet;
use std::sync::LazyLock;

use chrono::NaiveDate;
use regex::Regex;
use scraper::{ElementRef, Html, Selector};

use super::listing::percent_decode;
use crate::parliament::BASE_URL;
use crate::parliament::types::{
    CommitteeDetail, CommitteeMember, CommitteeReport, CommitteeRole, ParliamentCommittee,
};
use crate::types::House;

static NA_MENU: LazyLock<Selector> = LazyLock::new(|| {
    Selector::parse("nav.menu--committees ul.gva_menu").expect("invalid assembly menu selector")
});
static SENATE_MENU: LazyLock<Selector> = LazyLock::new(|| {
    Selector::parse("#quicktabs-senate_committees ul.gva_menu")
        .expect("invalid senate menu selector")
});
static TOP_ITEM: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse(":scope > li").expect("invalid menu item selector"));
static ITEM_LINK: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse(":scope > a[href]").expect("invalid item link selector"));
static SUB_LINK: LazyLock<Selector> = LazyLock::new(|| {
    Selector::parse(":scope > ul.sub-menu > li > a[href]").expect("invalid sub link selector")
});

static CHAIR: LazyLock<Selector> = LazyLock::new(|| {
    Selector::parse(".field--name-field-chairperson .field__item")
        .expect("invalid chairperson selector")
});
static VICE_CHAIR: LazyLock<Selector> = LazyLock::new(|| {
    Selector::parse(".field--name-field-vice-chairperson .field__item")
        .expect("invalid vice chairperson selector")
});
static MEMBERS: LazyLock<Selector> = LazyLock::new(|| {
    Selector::parse(".field--name-field-committee-m .field__item")
        .expect("invalid members selector")
});
static REPORTS: LazyLock<Selector> = LazyLock::new(|| {
    Selector::parse(".field--name-field-committee-report .field__item a[href]")
        .expect("invalid reports selector")
});
static LINK: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("a[href]").expect("invalid link selector"));
static SHORTLINK: LazyLock<Selector> = LazyLock::new(|| {
    Selector::parse("link[rel=shortlink][href]").expect("invalid shortlink selector")
});

static UPLOAD_MONTH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/files/(\d{4})-(\d{2})/").expect("invalid upload month regex"));
static NODE_PATH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^/?(node/\d+)$").expect("invalid node path regex"));

/// The path of a House's committee menu page. A joint sitting has no
/// committees of its own, so it has no menu.
pub(in crate::parliament) fn menu_path(house: House) -> Option<&'static str> {
    match house {
        House::NationalAssembly => Some("/the-national-assembly/committees"),
        House::Senate => Some("/the-senate/committees/senate-committees"),
        House::Joint => None,
    }
}

fn absolute(href: &str) -> String {
    if href.starts_with("http") {
        href.replacen("http://", "https://", 1)
    } else {
        format!("{BASE_URL}{href}")
    }
}

fn text(element: ElementRef<'_>) -> String {
    element
        .text()
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Every committee a House's menu lists, in menu order, each once.
pub(in crate::parliament) fn parse_committee_menu(
    html: &str,
    house: House,
    parliament: &str,
) -> Vec<ParliamentCommittee> {
    let document = Html::parse_document(html);
    let menu_selector = match house {
        House::NationalAssembly => &*NA_MENU,
        House::Senate => &*SENATE_MENU,
        House::Joint => return Vec::new(),
    };
    let Some(menu) = document.select(menu_selector).next() else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut committees = Vec::new();
    for item in menu.select(&TOP_ITEM) {
        let top = item.select(&ITEM_LINK).next();
        let subs: Vec<ElementRef<'_>> = item.select(&SUB_LINK).collect();
        // A top item with a sub-menu is a category; one without is a
        // committee of its own.
        let (category, links) = if subs.is_empty() {
            (None, top.into_iter().collect::<Vec<_>>())
        } else {
            (top.map(text), subs)
        };
        for link in links {
            let Some(href) = link.value().attr("href") else {
                continue;
            };
            let name = text(link).trim_start_matches('>').trim().to_string();
            if name.is_empty() {
                continue;
            }
            let node = link
                .value()
                .attr("data-drupal-link-system-path")
                .and_then(|path| NODE_PATH.captures(path))
                .map(|captures| captures[1].to_string());
            let url = absolute(href);
            if !seen.insert(node.clone().unwrap_or_else(|| url.clone())) {
                continue;
            }
            committees.push(ParliamentCommittee {
                house,
                parliament: parliament.to_string(),
                name,
                category: category.clone(),
                url,
                node,
            });
        }
    }
    committees
}

/// The members and reports on a committee's page. A page without the
/// committee fields gives none of either.
pub(in crate::parliament) fn parse_committee_page(
    html: &str,
    committee: ParliamentCommittee,
) -> CommitteeDetail {
    let document = Html::parse_document(html);
    let mut committee = committee;
    if committee.node.is_none() {
        committee.node = document
            .select(&SHORTLINK)
            .next()
            .and_then(|link| link.value().attr("href"))
            .and_then(|href| NODE_PATH.captures(href))
            .map(|captures| captures[1].to_string());
    }

    let mut members = Vec::new();
    let mut seen = HashSet::new();
    for (selector, role) in [
        (&*CHAIR, CommitteeRole::Chairperson),
        (&*VICE_CHAIR, CommitteeRole::ViceChairperson),
        (&*MEMBERS, CommitteeRole::Member),
    ] {
        for item in document.select(selector) {
            let name = text(item);
            if name.is_empty() || !seen.insert(name.to_lowercase()) {
                continue;
            }
            let profile_url = item
                .select(&LINK)
                .next()
                .and_then(|link| link.value().attr("href"))
                .map(absolute);
            members.push(CommitteeMember {
                name,
                role,
                profile_url,
            });
        }
    }

    let mut reports = Vec::new();
    let mut seen = HashSet::new();
    for link in document.select(&REPORTS) {
        let Some(href) = link.value().attr("href") else {
            continue;
        };
        let url = absolute(href);
        if !seen.insert(url.clone()) {
            continue;
        }
        let file_name = url
            .rsplit('/')
            .next()
            .map(percent_decode)
            .map(|name| match name.rfind('.') {
                Some(dot) if name.len() - dot <= 5 => name[..dot].to_string(),
                _ => name,
            })
            .filter(|name| !name.is_empty());
        let uploaded = UPLOAD_MONTH.captures(&url).and_then(|captures| {
            NaiveDate::from_ymd_opt(captures[1].parse().ok()?, captures[2].parse().ok()?, 1)
        });
        let title = text(link);
        reports.push(CommitteeReport {
            title: if title.is_empty() {
                file_name.clone().unwrap_or_default()
            } else {
                title
            },
            url,
            file_name,
            uploaded,
        });
    }

    CommitteeDetail {
        committee,
        members,
        reports,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!("fixtures/parliament/{name}"))
            .expect("fixture must be readable")
    }

    #[test]
    fn reads_the_national_assembly_menu() {
        let committees = parse_committee_menu(
            &fixture("committees_national_assembly"),
            House::NationalAssembly,
            "13th-parliament",
        );
        assert!(committees.len() >= 40, "only {}", committees.len());
        let health = committees.iter().find(|c| c.name == "Health").unwrap();
        assert_eq!(health.category.as_deref(), Some("Departmental Committees"));
        assert_eq!(health.node.as_deref(), Some("node/10155"));
        assert_eq!(
            health.url,
            "https://www.parliament.go.ke/the-national-assembly/committees/12/health"
        );
        assert!(
            committees
                .iter()
                .any(|c| c.name == "Public Accounts Committee")
        );
        assert!(
            committees
                .iter()
                .all(|c| c.name != "Departmental Committees")
        );
    }

    #[test]
    fn reads_the_senate_menu_not_the_assemblys() {
        let committees = parse_committee_menu(
            &fixture("committees_senate"),
            House::Senate,
            "13th-parliament",
        );
        assert!(committees.len() >= 20, "only {}", committees.len());
        assert!(committees.iter().all(|c| c.house == House::Senate));
        let business = committees
            .iter()
            .find(|c| c.node.as_deref() == Some("node/9519"))
            .unwrap();
        assert_eq!(business.name, "The Senate Business Committee");
        assert_eq!(
            business.category.as_deref(),
            Some("House Keeping Committees")
        );
        assert!(
            committees
                .iter()
                .any(|c| c.name == "County Public Accounts")
        );
        assert!(
            committees
                .iter()
                .all(|c| c.name != "Departmental Committees")
        );
    }

    fn health(house: House) -> ParliamentCommittee {
        ParliamentCommittee {
            house,
            parliament: "13th-parliament".to_string(),
            name: "Health".to_string(),
            category: None,
            url: String::new(),
            node: None,
        }
    }

    #[test]
    fn reads_a_national_assembly_committee_page() {
        let detail = parse_committee_page(
            &fixture("committee_national_assembly_health"),
            health(House::NationalAssembly),
        );
        assert_eq!(detail.committee.node.as_deref(), Some("node/10155"));
        assert_eq!(detail.members[0].name, "HON. NYIKAL WAMBURA JAMES");
        assert_eq!(detail.members[0].role, CommitteeRole::Chairperson);
        assert_eq!(
            detail.members[0].profile_url.as_deref(),
            Some("https://www.parliament.go.ke/the-national-assembly/hon-nyikal-wambura-james")
        );
        assert_eq!(detail.members[1].role, CommitteeRole::ViceChairperson);
        assert!(
            detail
                .members
                .iter()
                .any(|m| m.name == "Hon. Owino, Martin Peters")
        );
        assert!(detail.members.len() >= 15, "only {}", detail.members.len());
        assert_eq!(detail.reports.len(), 43);
        let tobacco = &detail.reports[0];
        assert!(
            tobacco
                .title
                .starts_with("Report on consideration of the Tobacco Control")
        );
        assert_eq!(tobacco.uploaded, NaiveDate::from_ymd_opt(2026, 11, 1));
        assert!(
            tobacco
                .file_name
                .as_deref()
                .is_some_and(|name| name.ends_with("(Senate Bill No. 35 of 2024)"))
        );
    }

    #[test]
    fn reads_a_senate_committee_page() {
        let detail =
            parse_committee_page(&fixture("committee_senate_health"), health(House::Senate));
        assert_eq!(detail.members[0].name, "Sen. Kiplagat Jackson Mandago");
        assert_eq!(detail.members[0].role, CommitteeRole::Chairperson);
        assert!(
            detail
                .members
                .iter()
                .any(|m| m.name == "Sen. Justice (Rtd.) Stewart Madzayo, EGH, MP")
        );
        assert_eq!(detail.reports.len(), 34);
    }

    #[test]
    fn a_page_without_committee_fields_has_no_members() {
        let detail =
            parse_committee_page("<html><body><p>Hi</p></body></html>", health(House::Senate));
        assert!(detail.members.is_empty());
        assert!(detail.reports.is_empty());
    }
}
