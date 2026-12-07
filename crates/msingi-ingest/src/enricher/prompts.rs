use crate::{
    prompt::render,
    store::{
        PendingBillAppearanceSummary, PendingBillJourneySummary, PendingSittingSummary,
        PendingTopicAppearanceSummary,
    },
    summarize::SummaryContext,
};

/// Convert a sitting's raw_json to a human-readable transcript string.
/// The stored JSON uses the serde field names (snake_case); there is no
/// postgres.js camelCase transform on this side.
pub fn transcript_to_text(raw_json: &serde_json::Value) -> String {
    let mut out = String::new();
    let empty = vec![];
    let sections = raw_json["sections"].as_array().unwrap_or(&empty);

    for section in sections {
        let section_type = section["section_type"].as_str().unwrap_or("").trim();
        if !section_type.is_empty() {
            out.push_str(&format!("\n## {section_type}\n"));
        }

        // Top-level contributions
        for c in section["contributions"].as_array().unwrap_or(&empty) {
            push_contribution(&mut out, c);
        }

        // Subsections
        for sub in section["subsections"].as_array().unwrap_or(&empty) {
            let title = sub["title"].as_str().unwrap_or("").trim();
            if !title.is_empty() {
                out.push_str(&format!("\n### {title}\n"));
            }
            for c in sub["contributions"].as_array().unwrap_or(&empty) {
                push_contribution(&mut out, c);
            }
        }
    }

    out
}

fn push_contribution(out: &mut String, c: &serde_json::Value) {
    let speaker = c["speaker_name"].as_str().unwrap_or("Unknown").trim();
    let content = c["content"].as_str().unwrap_or("").trim();
    if !content.is_empty() {
        out.push_str(&format!("[{speaker}]: {content}\n"));
    }
}

/// One member's contributions to a bill debate or a topic.
pub fn member_contribution_prompt(ctx: &SummaryContext, contributions_text: &str) -> String {
    let item_type = if ctx.item_type == "bill" {
        "Bill"
    } else {
        "Topic"
    };
    let stage = ctx
        .stage
        .as_deref()
        .map(|s| format!("Stage: {s}"))
        .unwrap_or_default();
    let date = ctx.date.to_string();

    render(
        "member-contribution",
        &[
            ("member", &ctx.member_name),
            ("item_type", item_type),
            ("title", &ctx.title),
            ("stage", &stage),
            ("house", &ctx.house),
            ("date", &date),
            ("contributions", contributions_text),
        ],
    )
}

/// One topic's appearance in a sitting, with the transcript as context.
pub fn topic_appearance_prompt(p: &PendingTopicAppearanceSummary) -> String {
    let transcript = transcript_to_text(&p.sitting_raw_json);
    let date = p.date.to_string();

    render(
        "topic-appearance",
        &[
            ("house", &p.house),
            ("date", &date),
            ("session", &p.session_type),
            ("transcript", &transcript),
            ("title", &p.title),
            ("section_type", &p.section_type),
        ],
    )
}

/// One bill's appearance in a sitting, with the transcript as context.
pub fn bill_appearance_prompt(p: &PendingBillAppearanceSummary) -> String {
    let transcript = transcript_to_text(&p.sitting_raw_json);
    let date = p.date.to_string();
    let bill_number = p
        .bill_number
        .as_deref()
        .map(|n| format!(" ({n})"))
        .unwrap_or_default();
    let stage = p
        .stage
        .as_deref()
        .map(|s| format!("Stage: {s}"))
        .unwrap_or_default();

    render(
        "bill-appearance",
        &[
            ("house", &p.house),
            ("date", &date),
            ("session", &p.session_type),
            ("transcript", &transcript),
            ("section_title", &p.section_title),
            ("bill_name", &p.bill_name),
            ("bill_number", &bill_number),
            ("stage", &stage),
        ],
    )
}

/// A bill's whole legislative journey, one line per sitting it appeared in.
pub fn bill_journey_prompt(p: &PendingBillJourneySummary) -> String {
    let mentions: String = p
        .mentions
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let stage = m.stage.as_deref().unwrap_or("Unknown stage");
            let summary = m
                .summary
                .as_deref()
                .unwrap_or_else(|| m.speakers_text.as_deref().unwrap_or("(no record)"));
            format!(
                "{}. {} | {} | {}\n   {}\n",
                i + 1,
                m.date,
                m.house,
                stage,
                summary
            )
        })
        .collect();

    let mention_count = p.mentions.len().to_string();
    let bill_number = p
        .bill_number
        .as_deref()
        .map(|n| format!("Bill number: {n}"))
        .unwrap_or_default();
    let year = p.year.map(|y| format!("Year: {y}")).unwrap_or_default();
    let sponsor = p
        .sponsor
        .as_deref()
        .map(|s| format!("Moved by: {s}"))
        .unwrap_or_default();

    render(
        "bill-journey",
        &[
            ("name", &p.bill_name),
            ("bill_number", &bill_number),
            ("year", &year),
            ("sponsor", &sponsor),
            ("mention_count", &mention_count),
            ("mentions", &mentions),
        ],
    )
}

/// A whole sitting, with its existing non-AI summary for reference.
pub fn sitting_prompt(p: &PendingSittingSummary) -> String {
    let transcript = transcript_to_text(&p.raw_json);
    let date = p.date.to_string();
    let existing = p
        .existing_summary
        .as_deref()
        .map(|s| format!("\nExisting summary (for reference only):\n{s}\n"))
        .unwrap_or_default();

    render(
        "sitting",
        &[
            ("house", &p.house),
            ("date", &date),
            ("session", &p.session_type),
            ("existing", &existing),
            ("transcript", &transcript),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;
    use uuid::Uuid;

    use crate::store::BillMentionContext;

    fn date() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, 25).expect("valid date")
    }

    fn sitting_json() -> serde_json::Value {
        serde_json::json!({ "sections": [{
            "section_type": "Motions",
            "contributions": [{ "speaker_name": "A Member", "content": "I rise." }],
            "subsections": []
        }]})
    }

    /// Rendering panics on a placeholder the caller does not supply, so every
    /// builder is exercised: a renamed placeholder in `prompts.md` fails here,
    /// not halfway through a nightly enrich run.
    #[test]
    fn every_builder_fills_its_template() {
        let ctx = SummaryContext {
            member_name: "A Member".into(),
            title: "Finance Bill".into(),
            item_type: "bill".into(),
            stage: Some("Second Reading".into()),
            date: date(),
            house: "Senate".into(),
        };
        let member = member_contribution_prompt(&ctx, "I rise.");
        assert!(member.contains("Stage: Second Reading"));
        assert!(member.contains("I rise."));

        let topic = topic_appearance_prompt(&PendingTopicAppearanceSummary {
            topic_id: Uuid::nil(),
            title: "Roads".into(),
            section_type: "Motions".into(),
            date: date(),
            house: "Senate".into(),
            session_type: "Afternoon".into(),
            sitting_raw_json: sitting_json(),
        });
        assert!(topic.contains(r#"Focus only on the section titled: "Roads""#));

        let bill = bill_appearance_prompt(&PendingBillAppearanceSummary {
            bill_mention_id: Uuid::nil(),
            bill_name: "Finance Bill".into(),
            bill_number: Some("No. 4 of 2026".into()),
            stage: Some("Second Reading".into()),
            section_title: "Finance Bill".into(),
            date: date(),
            house: "Senate".into(),
            session_type: "Afternoon".into(),
            sitting_raw_json: sitting_json(),
        });
        assert!(bill.contains("This concerns: Finance Bill (No. 4 of 2026)"));

        let journey = bill_journey_prompt(&PendingBillJourneySummary {
            bill_id: Uuid::nil(),
            bill_name: "Finance Bill".into(),
            bill_number: Some("No. 4 of 2026".into()),
            year: Some(2026),
            sponsor: Some("A Member".into()),
            mentions: vec![BillMentionContext {
                date: date(),
                house: "Senate".into(),
                stage: Some("Second Reading".into()),
                section_title: "Finance Bill".into(),
                summary: None,
                speakers_text: Some("Debated.".into()),
            }],
        });
        assert!(journey.contains("Moved by: A Member"));
        assert!(journey.contains("1. 2026-11-25 | Senate | Second Reading"));

        let sitting = sitting_prompt(&PendingSittingSummary {
            sitting_id: Uuid::nil(),
            date: date(),
            house: "Senate".into(),
            session_type: "Afternoon".into(),
            existing_summary: None,
            raw_json: sitting_json(),
        });
        assert!(sitting.contains("## Bills and Legislation"));

        for prompt in [member, topic, bill, journey, sitting] {
            assert!(!prompt.contains("{{"), "a placeholder was left unfilled");
            assert!(!prompt.contains("}}"), "a placeholder was left unfilled");
        }
    }
}
