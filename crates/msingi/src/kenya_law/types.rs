use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::types::House;

/// One bill on Kenya Law's bill listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct KenyaLawBill {
    /// The House the bill was published in, from the link.
    pub house: House,
    /// The title as listed, with its spacing tidied: "The Online Safety
    /// Bill, 2026".
    pub title: String,
    /// The bill's year: the one its title ends with, else the link's, else
    /// the listing date's.
    pub year: i32,
    /// The bill's number in its House and year, when the link carries it
    /// (`/akn/ke/bill/na/2024/45/…` is National Assembly Bill No. 45 of
    /// 2024). About 86% of links do.
    pub number: Option<u32>,
    /// The date Kenya Law gives the bill, usually its publication.
    pub date: NaiveDate,
    /// The bill's page on kenyalaw.org.
    pub url: String,
    /// The Akoma Ntoso work, the link without its language and date:
    /// `/akn/ke/bill/na/2024/45`. It stays the same when Kenya Law adds a
    /// new version of the bill, so it identifies the bill.
    pub work: String,
}

impl KenyaLawBill {
    /// The bill number in the form Parliament prints it, such as "National
    /// Assembly Bill No. 45 of 2024", when the link carries one.
    pub fn bill_number(&self) -> Option<String> {
        let house = match self.house {
            House::NationalAssembly => "National Assembly",
            House::Senate => "Senate",
            // Bills are published by one House; Kenya Law's links never
            // name a joint sitting.
            House::Joint => return None,
        };
        self.number
            .map(|number| format!("{house} Bill No. {number} of {}", self.year))
    }
}
