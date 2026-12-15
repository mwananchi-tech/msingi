# Prompts

Every prompt msingi-ingest sends to a model, one file each. The code holds no
prompt prose: `src/prompt.rs` embeds these files and fills them in.

| File | Built by | Sent by |
|---|---|---|
| `member-contribution.md` | `member_contribution_prompt` | `bill-speakers`, `topic-speakers`: one member's contributions to a bill debate or a topic |
| `topic-appearance.md` | `topic_appearance_prompt` | `topics`: one topic's appearance in a sitting, with the whole transcript as context |
| `bill-appearance.md` | `bill_appearance_prompt` | `bill-mentions`: one bill's appearance in a sitting, with the whole transcript as context |
| `bill-journey.md` | `bill_journey_prompt` | `bill-journeys`: a bill's whole legislative journey, one summary per bill |
| `sitting.md` | `sitting_prompt` | `sittings`: a whole sitting |
| `committee-report.md` | `report_prompt` in `committee_report_summary.rs` | `committee-reports`: one committee report about a bill, from its text layer or OCR |
| `news-relevance.md` | `relevance_prompt` in `news.rs` | `news`: which candidate stories are about one bill or topic; the model replies with a JSON array of their numbers |

## Format

- A file is the template itself, sent as written: no front matter, no fences.
  Markdown inside it (the sitting prompt's `## Bills and Legislation` headings)
  is part of the prompt.
- `{{placeholder}}` is filled by the caller. A line that is only a placeholder
  disappears when its value is empty, which is how optional lines are written.
- A placeholder the caller does not supply panics while rendering, so a rename
  fails in the tests instead of reaching a model.

## Adding a prompt

Add `name.md` here, add it to the `TEMPLATES` table in `src/prompt.rs`, and
add its row above. A file here that is not in the table fails
`every_prompt_file_is_embedded`.
