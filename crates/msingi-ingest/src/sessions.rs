//! Repairing held sittings' sessions (#202).
//!
//! A sitting's session used to come from its source's label: mzalendo's
//! title, or Parliament's file name. mzalendo titles the National
//! Assembly's 9.30 a.m. Wednesday and Thursday sittings "Afternoon Sitting",
//! and Parliament's file names often leave the session out. That left
//! morning sittings labelled afternoon, next to the real afternoon sitting,
//! and let one sitting be held twice when two documents carried it: a
//! mzalendo re-upload, or Parliament's partial and full copies of one day.
//!
//! The transcript's own start time ("The House met at 9.30 a.m.") is the
//! label to trust. [`plan_session_repairs`] relabels each held sitting from
//! it. Sittings that then share a House, day and session fold into one, the
//! way `merge-joint-sittings` folds a joint sitting's copies, but only when
//! their transcripts open with the same speeches. A shared start time alone
//! is not enough: a Senate special sitting can start when the main one does,
//! and a PDF Parliament filed under the wrong day can land on a held one.
//! Those are listed for review instead.

use std::collections::BTreeMap;

use chrono::{NaiveDate, NaiveTime};
use uuid::Uuid;

/// No sitting starts before this. An earlier start time is a misread
/// ("7.50" with its "p.m." lost), so the row keeps the label it has.
pub const EARLIEST_SITTING: NaiveTime = match NaiveTime::from_hms_opt(8, 0, 0) {
    Some(time) => time,
    None => panic!("invalid earliest sitting time"),
};

/// A held sitting, as the session repair sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldSession {
    pub id: Uuid,
    pub house: String,
    pub date: NaiveDate,
    pub session_type: String,
    /// The start time its transcript gives.
    pub start_time: Option<NaiveTime>,
    /// Whether Parliament's PDF is attached to it.
    pub from_parliament: bool,
    /// How much transcript it holds (bytes of `raw_json`): of two copies of
    /// one sitting, the fuller one survives.
    pub size: i64,
    /// A fingerprint of its opening speeches. Copies of one sitting share
    /// it; it is only read for sittings that share a session with another
    /// (see [`fold_candidates`]).
    pub opening: Option<String>,
}

/// A sitting whose session changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRelabel {
    pub id: Uuid,
    pub house: String,
    pub date: NaiveDate,
    pub from: String,
    pub to: String,
}

/// Sittings that are one sitting, folded into `survivor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFold {
    pub house: String,
    pub date: NaiveDate,
    pub session_type: String,
    pub survivor: Uuid,
    pub duplicates: Vec<Uuid>,
}

/// What [`plan_session_repairs`] would change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionRepairPlan {
    pub relabels: Vec<SessionRelabel>,
    pub folds: Vec<SessionFold>,
    /// Sittings whose start time is too early to be real, left as they are.
    pub unclear: Vec<Uuid>,
    /// Sittings that share a House, day and session but open differently:
    /// relabelled, not folded, and left for a person to look at.
    pub review: Vec<SessionFold>,
}

/// Plan the repair of held sittings' sessions.
///
/// Each sitting's session is read from its start time where it has a
/// plausible one, else kept. Sittings that then share a House, day and
/// session are one sitting: the one Parliament's PDF is attached to
/// survives, else the fullest, and the others fold into it. Joint sittings
/// are left to `merge-joint-sittings`, and a session no source named
/// ("Sitting") is never folded.
pub fn plan_session_repairs(rows: &[HeldSession]) -> SessionRepairPlan {
    let mut plan = SessionRepairPlan {
        unclear: rows
            .iter()
            .filter(|row| row.house != "Joint Sitting")
            .filter(|row| row.start_time.is_some_and(|time| time < EARLIEST_SITTING))
            .map(|row| row.id)
            .collect(),
        ..Default::default()
    };
    let groups = session_groups(rows);

    for ((date, house, session), mut group) in groups {
        group.sort_by(|a, b| {
            b.from_parliament
                .cmp(&a.from_parliament)
                .then(b.size.cmp(&a.size))
                .then(a.id.cmp(&b.id))
        });
        let survivor = group[0];
        if survivor.session_type != session {
            plan.relabels.push(SessionRelabel {
                id: survivor.id,
                house: house.clone(),
                date,
                from: survivor.session_type.clone(),
                to: session.clone(),
            });
        }
        let named = session.ends_with(" Sitting") && session != "Sitting";
        let same_opening = group
            .iter()
            .all(|row| row.opening.is_some() && row.opening == survivor.opening);
        if group.len() > 1 {
            if named && same_opening {
                plan.folds.push(SessionFold {
                    house,
                    date,
                    session_type: session,
                    survivor: survivor.id,
                    duplicates: group[1..].iter().map(|row| row.id).collect(),
                });
            } else {
                // Sittings that may differ stay apart; only their labels are
                // fixed, and named sessions are listed for review.
                if named {
                    plan.review.push(SessionFold {
                        house: house.clone(),
                        date,
                        session_type: session.clone(),
                        survivor: survivor.id,
                        duplicates: group[1..].iter().map(|row| row.id).collect(),
                    });
                }
                for row in &group[1..] {
                    if row.session_type != session {
                        plan.relabels.push(SessionRelabel {
                            id: row.id,
                            house: house.clone(),
                            date,
                            from: row.session_type.clone(),
                            to: session.clone(),
                        });
                    }
                }
            }
        }
    }
    plan
}

/// The session a held sitting belongs to: from its start time where that
/// is plausible, else the label it has.
fn derived_session(row: &HeldSession) -> String {
    match row.start_time {
        Some(time) if time >= EARLIEST_SITTING => {
            msingi::hansard_pdf::session_from_start_time(time).to_owned()
        }
        _ => row.session_type.clone(),
    }
}

/// Held sittings by House, day and derived session, joint sittings left out.
fn session_groups(
    rows: &[HeldSession],
) -> BTreeMap<(NaiveDate, String, String), Vec<&HeldSession>> {
    let mut groups: BTreeMap<(NaiveDate, String, String), Vec<&HeldSession>> = BTreeMap::new();
    for row in rows.iter().filter(|row| row.house != "Joint Sitting") {
        groups
            .entry((row.date, row.house.clone(), derived_session(row)))
            .or_default()
            .push(row);
    }
    groups
}

/// The sittings that share a House, day and session with another: the only
/// ones whose opening speeches [`plan_session_repairs`] needs to compare.
pub fn fold_candidates(rows: &[HeldSession]) -> Vec<Uuid> {
    session_groups(rows)
        .into_values()
        .filter(|group| group.len() > 1)
        .flatten()
        .map(|row| row.id)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(
        n: u128,
        house: &str,
        date: (i32, u32, u32),
        session: &str,
        start: Option<(u32, u32)>,
        from_parliament: bool,
        size: i64,
    ) -> HeldSession {
        HeldSession {
            id: Uuid::from_u128(n),
            house: house.to_owned(),
            date: NaiveDate::from_ymd_opt(date.0, date.1, date.2).unwrap(),
            session_type: session.to_owned(),
            start_time: start.map(|(h, m)| NaiveTime::from_hms_opt(h, m, 0).unwrap()),
            from_parliament,
            size,
            opening: Some("same".to_owned()),
        }
    }

    fn opening(mut row: HeldSession, opening: &str) -> HeldSession {
        row.opening = Some(opening.to_owned());
        row
    }

    const NA: &str = "National Assembly";
    const AFTERNOON: &str = "Afternoon Sitting";

    #[test]
    fn a_morning_sitting_titled_afternoon_is_relabelled_not_folded() {
        // 27 September 2023: mzalendo documents 1820 (9.30 a.m.) and 1819
        // (2.30 p.m.), both titled "Afternoon Sitting".
        let rows = [
            row(
                1820,
                NA,
                (2023, 9, 27),
                AFTERNOON,
                Some((9, 30)),
                false,
                100,
            ),
            row(
                1819,
                NA,
                (2023, 9, 27),
                AFTERNOON,
                Some((14, 30)),
                false,
                200,
            ),
        ];
        let plan = plan_session_repairs(&rows);
        assert!(plan.folds.is_empty());
        assert_eq!(
            plan.relabels,
            vec![SessionRelabel {
                id: Uuid::from_u128(1820),
                house: NA.to_owned(),
                date: NaiveDate::from_ymd_opt(2023, 9, 27).unwrap(),
                from: AFTERNOON.to_owned(),
                to: "Morning Sitting".to_owned(),
            }]
        );
    }

    #[test]
    fn one_sitting_uploaded_twice_folds_into_the_fuller_copy() {
        // 4 October 2023: mzalendo documents 1824 and 1825, the same 9.30
        // a.m. sitting twice.
        let rows = [
            row(
                1824,
                NA,
                (2023, 10, 4),
                AFTERNOON,
                Some((9, 30)),
                false,
                300,
            ),
            row(
                1825,
                NA,
                (2023, 10, 4),
                AFTERNOON,
                Some((9, 30)),
                false,
                310,
            ),
        ];
        let plan = plan_session_repairs(&rows);
        assert_eq!(
            plan.folds,
            vec![SessionFold {
                house: NA.to_owned(),
                date: NaiveDate::from_ymd_opt(2023, 10, 4).unwrap(),
                session_type: "Morning Sitting".to_owned(),
                survivor: Uuid::from_u128(1825),
                duplicates: vec![Uuid::from_u128(1824)],
            }]
        );
        assert_eq!(plan.relabels.len(), 1);
        assert_eq!(plan.relabels[0].id, Uuid::from_u128(1825));
    }

    #[test]
    fn parliaments_partial_and_full_copies_of_one_sitting_fold_into_the_full_one() {
        // 4 December 2025: Parliament's "(P)" PDF runs 2.30 to 4.00 p.m.,
        // its "(E)" PDF the whole sitting from 2.30 to 9.13 p.m., held as
        // an afternoon and an evening sitting. mzalendo's evening copy
        // reads "7.50", too early to be a start time, and stays as it is.
        let rows = [
            row(
                1,
                NA,
                (2025, 12, 4),
                AFTERNOON,
                Some((14, 30)),
                true,
                50_000,
            ),
            row(
                2,
                NA,
                (2025, 12, 4),
                "Evening Sitting",
                Some((14, 30)),
                true,
                200_000,
            ),
            opening(
                row(
                    3,
                    NA,
                    (2025, 12, 4),
                    "Evening Sitting",
                    Some((7, 50)),
                    false,
                    30_000,
                ),
                "other",
            ),
        ];
        let plan = plan_session_repairs(&rows);
        assert_eq!(plan.unclear, vec![Uuid::from_u128(3)]);
        assert_eq!(plan.folds.len(), 1);
        assert_eq!(plan.folds[0].survivor, Uuid::from_u128(2));
        assert_eq!(plan.folds[0].duplicates, vec![Uuid::from_u128(1)]);
        assert_eq!(plan.folds[0].session_type, AFTERNOON);
        assert_eq!(
            plan.relabels.iter().map(|r| r.id).collect::<Vec<_>>(),
            vec![Uuid::from_u128(2)]
        );
    }

    #[test]
    fn parliaments_pdf_survives_over_a_fuller_mzalendo_copy() {
        let rows = [
            row(
                1,
                "Senate",
                (2026, 3, 19),
                AFTERNOON,
                Some((14, 30)),
                false,
                900,
            ),
            row(
                2,
                "Senate",
                (2026, 3, 19),
                AFTERNOON,
                Some((14, 30)),
                true,
                100,
            ),
        ];
        let plan = plan_session_repairs(&rows);
        assert_eq!(plan.folds[0].survivor, Uuid::from_u128(2));
        assert!(plan.relabels.is_empty());
    }

    #[test]
    fn sittings_sharing_a_session_but_opening_differently_are_left_for_review() {
        // 20 August 2024: the Senate's main sitting at 2.00 p.m. and a
        // special sitting at 2.30 p.m., the special one held as "Morning".
        let rows = [
            opening(
                row(
                    1,
                    "Senate",
                    (2024, 8, 20),
                    AFTERNOON,
                    Some((14, 0)),
                    true,
                    600,
                ),
                "main",
            ),
            opening(
                row(
                    2,
                    "Senate",
                    (2024, 8, 20),
                    "Morning Sitting",
                    Some((14, 30)),
                    false,
                    180,
                ),
                "special",
            ),
        ];
        let plan = plan_session_repairs(&rows);
        assert!(plan.folds.is_empty());
        assert_eq!(plan.review.len(), 1);
        assert_eq!(plan.review[0].survivor, Uuid::from_u128(1));
        assert_eq!(plan.review[0].duplicates, vec![Uuid::from_u128(2)]);
        // Its label still follows its start time.
        assert_eq!(
            plan.relabels
                .iter()
                .map(|r| (r.id, r.to.as_str()))
                .collect::<Vec<_>>(),
            vec![(Uuid::from_u128(2), AFTERNOON)]
        );
        assert_eq!(fold_candidates(&rows).len(), 2);
    }

    #[test]
    fn an_evening_sitting_is_labelled_evening() {
        // 19 November 2026: "(P)" at 2.30 p.m. and "(E)" at 5.20 p.m., both
        // held as afternoon sittings.
        let rows = [
            row(1, NA, (2026, 11, 19), AFTERNOON, Some((14, 30)), true, 100),
            row(2, NA, (2026, 11, 19), AFTERNOON, Some((17, 20)), true, 100),
        ];
        let plan = plan_session_repairs(&rows);
        assert!(plan.folds.is_empty());
        assert_eq!(plan.relabels.len(), 1);
        assert_eq!(plan.relabels[0].id, Uuid::from_u128(2));
        assert_eq!(plan.relabels[0].to, "Evening Sitting");
    }

    #[test]
    fn joint_sittings_and_unlabelled_sessions_are_left_alone() {
        let rows = [
            row(
                1,
                "Joint Sitting",
                (2025, 11, 20),
                AFTERNOON,
                Some((14, 50)),
                true,
                1,
            ),
            row(
                2,
                "Joint Sitting",
                (2025, 11, 20),
                AFTERNOON,
                Some((14, 50)),
                true,
                2,
            ),
            row(3, "Senate", (2014, 1, 1), "Sitting", None, false, 1),
            row(4, "Senate", (2014, 1, 1), "Sitting", None, false, 2),
        ];
        assert_eq!(plan_session_repairs(&rows), SessionRepairPlan::default());
    }
}
