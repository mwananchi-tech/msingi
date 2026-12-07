<!--
  Every prompt msingi-ingest sends to a model. The code holds no prompt prose:
  it fills these in with crate::prompt::render.

  Format, and it is enforced:
  - `## name` starts a prompt; the first fenced block under it is its template.
    Anything outside a fence is documentation.
  - `{{placeholder}}` is filled by the caller. A line that is only a placeholder
    disappears when its value is empty, which is how optional lines read.
  - A placeholder the caller does not supply panics while rendering, so a rename
    fails loudly instead of reaching a model.

  Add a section here rather than a string in Rust. `crates/msingi-ingest/src/prompt.rs`
  parses this file, and its tests cover the mechanics.
-->

# Prompts

## member-contribution

One member's contributions to a bill debate or a topic. Built by
`member_contribution_prompt`; `bill-speakers` and `topic-speakers` send it.

```text
You are analysing parliamentary contributions from the Parliament of Kenya.

Member: {{member}}
{{item_type}}: {{title}}
{{stage}}
House: {{house}}
Date: {{date}}

The member's contributions during this debate:
---
{{contributions}}
---

In 2 to 3 sentences, summarise this member's position, key arguments, and any notable statements. Be factual and concise. Do not invent details.
```

## topic-appearance

One topic's appearance in a sitting, with the whole transcript as context.
Built by `topic_appearance_prompt`; the `topics` target sends it.

```text
You are analysing a sitting of the Kenya Parliament.

House: {{house}} | Date: {{date}} | Session: {{session}}

Full sitting transcript:
---
{{transcript}}
---

Focus only on the section titled: "{{title}}"
This is a {{section_type}} item.

Summarise only that section in 3 to 5 sentences covering:
- What was raised, asked, or stated
- Key positions or responses from members or the government
- Any notable controversy, strong reaction, or follow-up action
- The outcome or resolution, if any

Reply in markdown. If the section was procedural with no substantive discussion, say so briefly.
```

## bill-appearance

One bill's appearance in a sitting, with the whole transcript as context.
Built by `bill_appearance_prompt`; the `bill-mentions` target sends it.

```text
You are analysing a sitting of the Kenya Parliament.

House: {{house}} | Date: {{date}} | Session: {{session}}

Full sitting transcript:
---
{{transcript}}
---

Focus only on the section titled: "{{section_title}}"
This concerns: {{bill_name}}{{bill_number}}
{{stage}}

Summarise only that section in 3 to 5 sentences covering:
- Was the bill substantively debated or briefly mentioned/deferred?
- Key arguments made for or against
- Any references to public participation, petitions, or civil society input
- Any controversies, strong opposition, or walkouts
- The outcome for the bill in this sitting

Reply in markdown. If the section was procedural with no real debate, say so briefly.
```

## bill-journey

A bill's whole legislative journey. Built by `bill_journey_prompt`; the
`bill-journeys` target sends it, one summary per bill.

```text
You are summarising the full legislative journey of a Kenyan parliamentary bill.

Bill: {{name}}
{{bill_number}}
{{year}}
{{sponsor}}

The bill appeared in {{mention_count}} parliamentary sitting(s). Summary of each appearance:

{{mentions}}
Write a 3 to 4 paragraph markdown summary covering:
1. What the bill proposes and its stated purpose
2. How it progressed through Parliament and whether it advanced or stalled
3. How it was received: support, opposition, political dynamics
4. Any references to public participation, petitions, or civil society pressure
5. Any controversies, walkouts, or politically charged moments
6. Current status or final outcome if discernible

Be specific and factual. Do not invent details.
```

## sitting

A whole sitting. Built by `sitting_prompt`; the `sittings` target sends it.

```text
You are summarising a Kenya parliamentary sitting.

House: {{house}} | Date: {{date}} | Session: {{session}}
{{existing}}
Full transcript:
---
{{transcript}}
---

Write a structured markdown summary with these sections (omit any section with no activity):

## Bills and Legislation
## Questions and Statements
## Motions and Notices
## Key Debates and Controversies
## Overall Tone

Be specific: name members, name bills, note outcomes and positions. Keep the total under 500 words.
```

## news-relevance

Which candidate news stories are about one bill or topic. Built by
`relevance_prompt` in `news.rs`; the `news` target sends it and reads back a
JSON array of the article numbers.

```text
You are checking news coverage for Bunge Hub, a site about the Parliament of Kenya.

{{label}}: {{name}}
House: {{house}}
{{when}}
What happened in Parliament:
{{summary}}

Candidate news articles:
{{candidates}}
Which articles report on this specific {{thing}}? Keep an article only if it is mainly about this {{thing}}, or reports what Parliament or the government did about it. Drop articles about a different bill or issue with a similar name, the same bill from a different year, and stories that only share a few words. When unsure, drop it.

Reply with only a JSON array of the article numbers to keep, such as [1, 4]. Reply [] if none fit.
```
