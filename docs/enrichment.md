# Enrichment

How `msingi-pipeline enrich <target>` generates AI summaries for bills, topics, and sittings with an OpenAI-compatible LLM provider. For command-line flags see the [ingest README](../crates/msingi-ingest/README.md#enrich); this document explains what the code actually does.

Entry points:

- `crates/msingi-ingest/src/bin/pipeline.rs` — CLI and the per-target batch loops (`run_bill_mentions`, `run_sittings`, …)
- `crates/msingi-ingest/src/enricher/chat_completions.rs` — `ChatCompletionsSummarizer`, the provider-agnostic LLM client
- `crates/msingi-ingest/src/enricher/prompts.rs` — prompt builders and transcript rendering
- `crates/msingi-ingest/prompts/` — the prompt text itself, one markdown file per prompt (`prompts/README.md` lists them)
- `crates/msingi-ingest/src/postgres.rs` — `pending_*` queries and `store_*_summary` writes

## The summarizer

`Summarizer` (`summarize.rs`) is a one-method async trait — the pipeline is provider-agnostic. The shipped implementation, `ChatCompletionsSummarizer`, speaks the **OpenAI-compatible chat-completions API**, which virtually every provider serves — including local ones:

| Provider | `--llm-url` | `--api-key` |
|---|---|---|
| LM Studio (local) | `http://127.0.0.1:1234` | not needed |
| OpenRouter | `https://openrouter.ai/api/v1` | OpenRouter key |
| OpenAI | `https://api.openai.com/v1` | OpenAI key |
| Groq | `https://api.groq.com/openai/v1` | Groq key |
| OpenCode Go | `https://opencode.ai/inference/go/openai/v1` | OpenCode key |

The base URL is normalised automatically: a URL ending in `/v1` gets `/chat/completions` appended, anything else gets `/v1/chat/completions`, and a complete endpoint is used as-is. Pass the full `/v1` base for gateways with nonstandard prefixes (like OpenCode Go above).

Details worth knowing:

- A 600-second total timeout covers long transcripts on slower providers, and a 300-second read timeout means a stalled generation (e.g. a demand-queued free-tier pool) fails fast into the next model instead of hanging.
- The model spec accepts a **comma-separated fallback chain**: `gemini-3.8-flash,gemini-3-flash-preview` tries the first model, falls through on error or stall, and deprioritises a failing model for ten minutes so repeated calls skip it. The chain self-heals in both directions — a spiking model is skipped automatically, and a recovered one is preferred again once its cooldown passes. No manual flipping needed.
- A **last-resort provider** (`--fallback-llm-url` / `--fallback-model` / `--fallback-api-key`, or `LLM_FALLBACK_*`) is tried only after the primary provider's whole chain fails — the slot for a metered key (e.g. an OpenCode Go subscription) that should stay untouched while the free providers answer. A partial fallback configuration is warned about and ignored.
- The API key is optional (`--api-key` or `LLM_API_KEY`) — local servers need none.
- If `LLM_SESSION_ID` is set, it is sent as `x-opencode-session`; the OpenCode Go gateway requires a stable session id, other providers ignore the header.
- Empty or missing assistant content is an error — reasoning models that answer in a separate reasoning field are rejected rather than summarised from their chain of thought.
- When the provider reports token usage, it is emitted as `llm_input_tokens` / `llm_output_tokens` / `llm_reasoning_tokens` counters and a `llm_tokens_per_second` gauge, labelled by the model that actually handled the call; `llm_model_fallbacks` counts each failure that fell through to the next model.

## Scheduled runs (CI)

`.github/workflows/enrich.yml` runs enrichment on a daily cron (03:00 UTC) plus manual `workflow_dispatch`. The no-LLM targets that re-read mzalendo (`kenya-law-bills`, `bill-stages`, `bill-documents`, `bill-names`, `standings`, `committees`) run separately in `.github/workflows/mzalendo-refresh.yml`, on Mondays and Thursdays at 02:00 UTC: those facts change slowly, and twice a week keeps load on a third-party site low. Nothing is hardcoded: the database and provider come from repository configuration. There are two provider slots:

- **Primary** — secrets `ENRICH_DATABASE_URL` and `ENRICH_LLM_API_KEY`, variables `ENRICH_LLM_BASE_URL` and `ENRICH_LLM_MODEL`. Every target uses it by default.
- **Secondary (optional)** — secret `ENRICH_SECONDARY_LLM_API_KEY`, variables `ENRICH_SECONDARY_LLM_BASE_URL`, `ENRICH_SECONDARY_LLM_MODEL`, and `ENRICH_SECONDARY_TARGETS` (a space-separated list of targets routed to it). Listed targets fall back to the primary when the secondary is unconfigured.
- **Last resort (optional)** — secret `ENRICH_FALLBACK_LLM_API_KEY`, variables `ENRICH_FALLBACK_LLM_BASE_URL` and `ENRICH_FALLBACK_LLM_MODEL`. Every target falls through to this provider only after its own chain fails entirely — the right home for a metered OpenCode Go key that should stay untouched while free providers answer.

The two slots enable a **hybrid split entirely through settings** — for example a large-context free primary (Gemini Flash) handling the full-transcript targets while a free OpenRouter model handles the short-prompt ones:

| Setting | Value |
|---|---|
| `ENRICH_LLM_BASE_URL` / `ENRICH_LLM_MODEL` | Gemini endpoint / `gemini-3.8-flash,gemini-3-flash-preview` → **bill-mentions, sittings** (full transcripts, 1M context; the chain auto-falls-back when a pool is demand-queued) |
| `ENRICH_SECONDARY_LLM_BASE_URL` / `ENRICH_SECONDARY_LLM_MODEL` | `https://openrouter.ai/api/v1` / `particle-ai/particle-1:free,baidu/ernie-5.5-flash-preview:free,google/gemma-4-31b-it:free` |
| `ENRICH_SECONDARY_TARGETS` | `topics topic-speakers bill-speakers bill-journeys` |

`topics` also embeds full transcripts (~30–75K tokens at worst), so every secondary pick must carry a comfortably larger context — 1M for the particle and ernie models, 262K for gemma-4-31b. All three were quality-checked against a real pipeline-shaped prompt. OpenRouter's free-model slugs and their upstream capacity rotate over time — when a pick stops resolving or stays rate-limited, choose another from https://openrouter.ai/models and update the variable. Until the primary is configured, the run exits with a notice instead of failing. Targets run sequentially and idempotently, so a partial failure is retried by the next scheduled run. Each summary target gets 40 minutes by default (repository variable `ENRICH_TIME_BUDGET_MINS` overrides it), so one large backlog, such as the topics backfill, cannot use the whole 360 minute job and starve the targets after it.

## The batch loop

Every target follows the same shape:

1. **Fetch a batch.** `store.pending_*_summaries(batch)` returns rows needing work.
2. **Stop when empty.** An empty batch ends the target.
3. **Summarise concurrently.** The batch is chunked into groups of `--concurrency`; `futures::future::join_all` runs each prompt concurrently.
4. **Persist per result.** Successes write the summary with the model identifier used; the pending query then stops returning that row.
5. **Failures are non-fatal.** A failed call increments the `summary_failures` counter and logs a warning; the row simply stays pending and is retried on the next run. Store errors are likewise logged and skipped (`.ok()`).
6. **Flush metrics** after each chunk, log running totals, repeat.
7. **Stop early when stuck or out of time** (`enricher/guard.rs`). A failed row stays pending, so when the provider keeps failing the next batch is the same rows and the loop would never end; it would hammer the provider and burn the fallback provider's quota until the job timed out. The loop stops after three batches in a row that wrote nothing, and the run then exits non-zero. `--time-budget-mins` (env `ENRICH_TIME_BUDGET_MINS`) also stops a target once it has used that many minutes, leaving the rest pending for the next run.

The `sittings` target internally caps concurrency at 2 (`self.concurrency.min(2)`) because full transcripts are large; everything else honours the flag.

## What counts as pending

Every pending query selects rows that are `active` and either have no summary yet or have a **stale** one:

```sql
WHERE bm.active AND bm.speech_count > 0
  AND (bm.summary IS NULL OR bm.summary_stale_at IS NOT NULL)
```

Staleness is the bridge from ingestion: reconciliation never clears summary text, but when the summary-relevant input changes it sets `*_stale_at` (input hashes tracked by migration 0016). Enrichment replaces the text, records the current input hash and `summary_model`, and clears `*_stale_at`. Inactive rows keep their summaries for audit and recovery but are never re-summarised.

This makes every target **idempotent**: re-running skips fresh summaries and regenerates only missing or stale ones.

## Targets

| Target | Summarises | Context fed to the prompt | Summary lands in |
|---|---|---|---|
| `bill-mentions` | One bill's appearance in a sitting: the debate, arguments, outcome | Full sitting transcript + the bill's section | `bill_mentions.summary` |
| `bill-journeys` | A bill's full legislative journey across all sittings | Each mention's date/house/stage plus its existing summary (or speakers' text) | `bills.summary` |
| `bill-speakers` | One speaker's contributions to a bill debate | `SummaryContext` + that speaker's concatenated contributions | `bill_mention_speakers.summary` |
| `topics` | One topic's appearance: all contributions across speakers | Full sitting transcript + the topic's section | `topics.summary` |
| `topic-speakers` | One speaker's contributions to a topic | `SummaryContext` + that speaker's concatenated contributions | `topic_speakers.summary` |
| `committee-reports` | One committee report about a bill: what the committee considered, whom it heard, its findings and its recommendation. See [Committee reports](#the-committee-reports-target) | The first 80 pages: each page's text layer, or OCR where a page has none | `committee_reports.summary` |
| `sittings` | Full structured summary of a sitting | Full transcript + existing non-AI summary for reference | `sittings.generated_summary` |
| `youtube` | **No LLM.** Links each sitting to its archived Parliament live stream and stores the stream's auto-generated transcript | — | `sittings.youtube_url`, `sittings.youtube_transcript` |
| `standings` | **No LLM.** Re-reads every member profile for the "Not currently serving" banner and records why service ended (deceased, resigned, recalled, term ended) with the date and citation | — | `members.standing_end`, `members.standing_ended_on`, `members.standing_note`, `members.standing_source_url` |
| `bill-stages` | **No LLM.** Reads mzalendo's bill tracker and records where each bill stands (signed into law, passed, withdrawn or lapsed, still in the House) with the stage date and journey | — | `bills.tracker_url`, `bills.stage`, `bills.stage_kind`, `bills.stage_date`, `bills.stage_history` |
| `bill-documents` | **No LLM.** Reads the parliament.go.ke file each bill's tracker page links, and whether it is the bill's own text or the Bills Tracker PDF | — | `bills.document_url`, `bills.document_kind`, `bills.document_checked_at` |
| `kenya-law-bills` | **No LLM.** Reads every bill on Kenya Law's listing (both Houses, 2013 onward), links our bills to them, and adds the bills no Hansard we hold has debated. See [Kenya Law bills](#the-kenya-law-bills-target-no-llm) | — | `bills.kenya_law_url`, `bills.kenya_law_work`, `bills.kenya_law_date`, `bills.house`; fills a missing `year` and `bill_number`; new bills with `name_source = 'kenya-law'` |
| `bill-names` | **No LLM.** Corrects bill names that Hansard derived from section headings ("Message Passage Of The Finance Bill"), taking the tracker's official title where it agrees, and folds the duplicate bills those wrong names created into one row | — | `bills.name`, `bills.name_source`, `bills.name_checked_at`; merged bills' debates move to the survivor |
| `committees` | **No LLM.** Reads both Houses' committee menus on parliament.go.ke and every committee's page, for the sitting Parliament only, and stores each committee with its chair, vice chair, members (linked to our members by name) and reports. See [Committees](#the-committees-target-no-llm) | — | `committees`, `committee_members`, `committee_reports` (and each report's `bill_id`) |
| `speaker-links` | **No LLM.** Checks every speaker's member link against the seat printed with their name ("Hon. Alice Ng'ang'a (Thika Town, UDA)"), drops the links that contradict it, and links speakers again. Member ingest runs the same pass for the parliament it imports; this runs it for every parliament we hold members for, without a scrape. See [Speaker links](#speaker-links-no-llm) | — | `speakers.member_id`; marks the speaker summaries of relinked speakers stale |
| `news-feeds` | **No LLM.** Reads Kenyan outlets' RSS feeds and stores each new story's headline, link, outlet, date, image and a short snippet | — | `news_articles` |
| `news` | Which collected stories are about each recently debated bill and each recent statement or question | Matching stories (headline, outlet, date, snippet) plus the bill's or topic's summary | `bill_news`, `topic_news` |

The sitting summary prompt asks for fixed markdown sections (Bills and Legislation, Questions and Statements, Motions and Notices, Key Debates and Controversies, Overall Tone) under 500 words; the member-contribution prompts ask for 2–3 factual sentences. All prompts instruct the model not to invent details.

`transcript_to_text` renders a sitting's stored `raw_json` (camelCase keys) into `[Speaker]: content` lines under `##` section / `###` subsection headings; appearance-level prompts ship the whole transcript and tell the model to focus on one section.

Bill and topic summaries are also searchable. Migration 0036 gives `bills` and `topics` a generated `summary_search_vector` column with a GIN index on each. It uses the unstemmed `simple` configuration: English stemming turns "housing" into "hous", which matches "House" in nearly every summary. Postgres recomputes it whenever enrichment writes a summary, so no target writes it. Bunge Hub's search reads it, and ranks title matches above matches only a summary makes.

## The committee-reports target

Summarises the committee reports that are about a bill we hold (#223), newest
first, so a bill page can say what the committee found and recommended
without anyone opening a 100-page PDF.

Most reports are scans. In a sample of twenty reports about bills, nineteen
had no text layer (Canon and HP scanner output, 6 to 57 MB each). Others have
one, and some are long: the report on the Basic Education Bill, 2026 runs to
1,232 pages. So only the first 80 pages are read, one page at a time:

1. `pdftotext` reads each page's text layer, a fraction of a second for all
   80.
2. A page with fewer than 200 characters is rendered at 200 dpi with
   `pdftoppm` and read with `tesseract`, about 1.5 seconds a page.

The report's body (foreword, submissions, findings, recommendations) comes
first, and the annexes after it are minutes, adoption lists and memoranda, so
the cap keeps what matters and bounds a report to a few minutes. The first
version handed a text-layer report whole to the Hansard extractor, which spent
most of an hour on the 1,232 pages; reading page by page keeps the cap for
every report.

The text is cut at 300,000 characters. The prompt
(`prompts/committee-report.md`) says when the text came from OCR, so the model
does not repeat misread figures, and when pages were left out.
`summary_input_hash` is the md5 of the text sent.

A report that cannot be read is skipped with a reason in
`summary_skip_reason` (`unreadable`, `too_large` over 120 MB, `not_found`,
`not_parliament`) and `summary_checked_at` keeps it out of the next 30 days of
runs. A network error or a failed model call records nothing, so the next run
tries again. Without `pdftotext`, `pdftoppm`, `pdfinfo` or `tesseract` installed the target
fails at its first scanned report rather than skipping every report;
`enrich.yml` installs `poppler-utils` and `tesseract-ocr`, and runs this
target last, since OCR is slow and should only take the time left.

Skips count as progress for the batch guard, so a run of unreadable reports
does not look like a failing provider.

## The youtube target (no LLM)

`youtube` is enrichment without a model. It runs three stages per pending sitting, reusing whatever already landed:

1. **Stream link.** The link comes from Parliament's Hansard listing. `parliament-sources` (see [ingestion.md](ingestion.md#attaching-parliaments-pdfs-parliament-sources)) stores the listing's video on a sitting when the video's title names the same House and date, and keeps the listing's link in the attached source's metadata either way. For a sitting still without a link, this stage takes that listed video and stores it only if the stream's exact live-start time, from its watch page, agrees with the sitting's date and morning/afternoon session. A sitting whose listing offers no video is not queued. The channel scrape and title matching this stage used to rely on were removed (#170): the channel page only listed recent streams, which the listing already covers, and it was what tripped YouTube's bot checks (#119).
2. **Transcript.** The auto-generated captions, fetched through yt-dlp as `json3` (YouTube's `timedtext` endpoint is pot-gated against scraping contexts). Stored as one timestamped `[start_ms, text]` array per sitting in `sitting_captions`, the canonical form, with the flattened reading text derived into `sittings.youtube_transcript`.
3. **Section alignment.** The official transcript's section boundaries are aligned against the caption timeline: each boundary is probed with its opening 12 words and its title, and a probe matches only after the previous boundary's timestamp, walking past occurrences in the sitting summary that enumerates the day's orders. Results land in `sitting_section_timestamps`, which Bunge Hub renders as tap-to-seek chips on section headers. Unmatched boundaries get no chip, never a wrong jump.

Its pending semantics differ from the LLM targets: a sitting stays pending while it lacks a link, a transcript, or alignment, and each pass is a **single scan of the most recent 500 pending sittings** — a sitting can stay pending for a long time (captions not yet published, a bot check), and the loop-until-empty batch shape would never terminate. yt-dlp must be on `PATH` (CI installs it per run; locally `brew install yt-dlp`); without it transcripts fail and are retried next run.

## The standings target (no LLM)

The member roster only shows who is currently listed, so it cannot explain a
departure. That fact lives on the profile page: a `p.profile-note` banner with
a "Not currently serving" badge, a reason sentence, a date, and usually an
official notice link. `standings` walks **every** stored member profile,
including those the roster no longer lists, and refreshes those columns.

The `Status` fact is the entry route (Elected or Nominated) and does not change
when a member leaves; `standing_end` is the exit. Stores are COALESCEd, so a
member recorded as deceased, resigned, recalled, or term-ended stays that way
even if a later fetch cannot read the banner. `recalled` exists for Article 104
recalls; none has happened in the 13th Parliament.

## The bill-stages target (no LLM)

Bills reach us through Hansard, which only ever records debate stages. A bill
that passes, is withdrawn, or is signed into law simply stops appearing, and the
transcript cannot say which of those happened. mzalendo's bill tracker holds the
answer: one row per bill, with a stage badge, a date, and a stepper of the
stages it has been through.

`bill-stages` walks every page of the tracker listing, matches each row to a
stored bill, then fetches the row's detail page for the date and the journey.
Matching prefers the printed bill number, since it is stated identically on both
sides once punctuation and spacing are ignored; the fallback is the normalized
name plus year, which strips a leading "The" and a trailing year ("The Kenya
Revenue Authority Bill, 2026" matches "Kenya Revenue Authority Bill").

Stages are bucketed into `stage_kind` so the site can filter: `law` (signed into
law), `passed` (through both Houses, awaiting assent), `stopped` (withdrawn,
lapsed, or rejected), `in_progress` (anywhere from First Reading to Presidential
Assent), and `unrecorded` (the tracker has no stage). `stage` keeps the tracker's
own label. `stage_history` keeps the stepper as JSON so a bill page can draw the
timeline.

A tracker bill we never debated cannot be matched, which is expected and
recorded as skipped, not failed. Failed fetches do fail the run.

## The bill-documents target (no LLM)

A bill's tracker page names the parliament.go.ke file mzalendo read the record
from, and that file is the bill's own text for most bills. `bill-documents`
fetches that page again and stores the link with its kind: `bill` for the
bill's text, `tracker` for the Bills Tracker PDF that mzalendo falls back to
when it has no checked copy. The kind is kept so the site never labels a
tracker PDF as the bill.

Only bills with no link yet, or one checked more than 30 days ago, are fetched,
which keeps a nightly run to a handful of pages after the first complete walk.
A page with no link still records the check, so it is not refetched every run.

## Speaker links (no LLM)

Transcripts print most members with their seat: "Hon. Alice Ng'ang'a (Thika
Town, UDA)". A speaker is linked to a member by the profile link mzalendo puts
on the name, or, without one, by name similarity. Both have gone wrong:
mzalendo once linked Alice Ng'ang'a's name to Abdi Ali Abdi's profile, and a
shared first name let "Peter Kaluma" match Salasya Peter Kalerwa.

Migration `0029_speaker_seats.sql` checks a link against the printed seat.
`speaker_link_rejected(name, by_url, member)` refuses a link only when the
seat disagrees with the member's and the name does not vouch for it: the name
scores below 0.45 for a profile link or below 0.75 for a name match, or a
member who holds the stated seat matches the name better. A disagreeing seat
alone never rejects a link, because transcripts misspell seats ("Daadab") and
sometimes print the wrong seat for the right member. Presiding officers'
"(Hon. Name, Party)" tags, nominated members and senators carry no seat and
are never rejected.

Migration `0030_speaker_name_check.sql` adds a check that needs no seat,
since many Senate names carry none ("Sen. Mumma"). A profile link is also
rejected when its member scores below 0.45 on the name while another member
of the same House scores 0.9 or more: mzalendo linked "Sen. Mumma" to Boy
Issa Juma. A link the name matches reasonably well is never overruled by the
name alone. It also reads seats printed without a party ("(Homa Bay Town)"),
and a presiding officer's name never states a seat, since the brackets in
"The Temporary Speaker (David Ochieng')" hold a person.

Every linking pass applies the checks, and a speaker whose profile link is
rejected falls back to the name match. When that speaker's name states no
seat, the name match must score 0.9 or more, because nothing else checks it. `link_speakers_to_members` (member
ingest and the `speaker-links` target) first clears the links the check now
refuses and marks those speakers' `topic_speakers` and
`bill_mention_speakers` summaries stale, since the prompts name the linked
member. The enricher then rewrites them.

## The kenya-law-bills target (no LLM)

Our bills come from Hansard mentions, so the list only ever held the bills
debated in sittings we hold, named the way debates name them. Kenya Law
(`https://kenyalaw.org/bills/`) lists every bill both Houses have printed since
2013, about 950, each with its House, year, date and an Akoma Ntoso link
(`/akn/ke/bill/na/2024/45/eng@2024-11-01`); 86% of links also carry the bill's
number. The listing stops paging at page 10, so the scraper reads one year at a
time, a second between requests. Each bill's own page sits behind a WAF
challenge and is not read.

A Kenya Law bill links to a held bill when, in this order:

1. the held bill is already linked to it (`bills.kenya_law_work`);
2. both carry the same printed number;
3. both have the same name and year (two held rows of one name and year, such
   as "Finance Bill" and "Finance Bill, 2024", both take the link); or
4. both have the same name, the held bill states no year or number, Kenya Law
   has only one bill by that name, and that bill was published before our
   first debate of it, in the same Parliament. Bills lapse when a Parliament
   ends.

A held number naming the other House rules a name match out. A held bill two
Kenya Law bills would claim is left alone and reported as contested. Linking
never renames a bill; it fills `year`, `bill_number` and `house` only where
they are empty.

Kenya Law bills that link to nothing are added. A title Kenya Law uses once and
we hold no bill by keeps its plain name ("Online Safety Bill"), so a later
Hansard mention lands on it. A recurring title gets its year ("Finance Bill,
2019"), and two bills of one title and year get their number or House as well,
so a later debate of the same title never lands on an old bill.

`bill-names` treats rows linked to two different Kenya Law bills as two bills,
copies the Kenya Law link onto the survivor when it merges, and never merges an
undated row into a bill from an earlier Parliament.

On a copy of prod (375 bills): 937 listed, 169 linked (104 by number, 43 by
name and year, 22 by name only), 761 added, 6 contested (two bills of one
title and year, such as the two 2022 Statute Law (Miscellaneous Amendments)
Bills, against a held row with no number), 1 duplicate entry. A second run
links all 930 again and adds nothing. The run is recorded in `ingestion_runs`
under `kenya-law` and is `partial` while any bill is contested.

## The committees target (no LLM)

mzalendo records each member's committees as sentences on their profile
("Chairperson of the Communication, Information and Innovation committee. from
April 2025"), kept in `members.committees`. That says nothing about who else
sits on a committee, and nothing about what it has reported. Parliament's own
site has both.

`committees` reads the National Assembly's committee menu
(`/the-national-assembly/committees`) and the Senate's
(`/the-senate/committees/senate-committees`), then each committee's page, one
request a second. A page gives the chairperson, vice chairperson, members and
the committee's reports, each a file under `/sites/default/files/YYYY-MM/`.

- **Only the sitting Parliament.** The site shows only the current
  committees. The `/12/` in many of their paths is part of the URL, not the
  Parliament. The scraper refuses any Parliament but the sitting one
  (`msingi::parliament::current_parliament()`, from today's date), and each
  committee is stored with the Parliament it was read in.
- **Identity.** A committee is keyed by its page's Drupal node (`node/10155`),
  which stays the same when the page's path changes.
- **Members.** Printed names ("HON. NYIKAL WAMBURA JAMES", "Hon. Owino, Martin
  Peters", "Sen. Justice (Rtd.) Stewart Madzayo, EGH, MP") are reduced to their
  name words, without titles, honours or initials, and matched against that
  Parliament's members of the same House. A name links to the one member with
  the same words. Failing that, it links to the one member whose words contain
  the printed ones or are contained by them, sharing at least two. Last, it
  allows a one-letter difference in words of five letters or more ("Phylis" and
  "Phyllis"). A name that fits two members, or none, is stored unlinked and
  logged.
- **Refresh.** Each committee is written in one transaction. Members and
  reports the page no longer lists are marked inactive, never deleted. A
  committee gone from a menu that was read in full is marked inactive.
- **Reports and bills (#221).** After every refresh, each report is linked to
  the bill its title names (`committee_reports.bill_id`,
  `committee_report_bill.rs`). The bill is the one whose name ends where the
  title says "Bill", with spelling tolerated ("Primates"/"Primate"); the
  longest such name wins ("Supplementary Appropriation" over "Appropriation").
  Namesakes are told apart by the number the title prints ("N.A. Bill No. 52
  of 2017", "Sen. Bill No. 1 of 2025", "Bill, No.3 of 2021"), then the year
  after "Bill", then the debate nearest the upload month. A namesake with
  another number or year is another bill. When no name fits, the one bill
  carrying the printed number is taken if at least half its name is in the
  title, as with "Community Health Workers Bill (NA Bill No.53 of 2022)", now
  titled Community Health Promoters Bill. A bill merge carries the link to the
  surviving bill. `msingi-pipeline link-committee-reports [--dry-run]` relinks
  without reading Parliament's site.

On prod's members: 68 committees (45 National Assembly, 23 Senate), 954
member listings with 945 linked, and 1,429 reports. The 9 unlinked are members
we don't hold (Julius Melly, Shakila Abdalla Mohamed) and Dido Ali Rasso, whom
we hold twice. A second run changes nothing.

Of the 1,435 reports on prod, 393 link to a bill we hold. The other bill
reports are on bills we don't hold (mostly from before 2022) or print a number
our bill of that name doesn't carry, as with the Universities (Amendment) Bill
of 2023 against ours of 2022.

## The bill-names target (no LLM)

Hansard names a bill by the day's agenda item, not by the bill. "Message Passage
Of The County Governments Additional Allocations Bill" and "Committee Of The
Whole House The County Governments Additional Allocations Bill" are one bill, and
they arrive as two rows. Some headings carry no name at all: "Reduction Of The
Publication Period Of A Specified Bill" only makes sense with the tracker page
that gives its title.

`bill-names` reads every stored bill (tracker pages whose title is more than 30
days old are refetched) and decides, deterministically, what each is called:

1. **Clean the transcript name.** Procedural prefixes are stripped until the
   name is the bill's own. A name is only rewritten when a prefix was actually
   removed, so an already-clean name never changes.
2. **Take the tracker title when it is safe.** The official title replaces the
   name only when the stored and official printed numbers agree and the two
   names describe the same bill (`similar_bill_names`). A tracker page that
   names a different bill is ignored, and a title that only reworded ours
   ("Appropriations" for "Appropriation") does not overwrite it. A name that
   already is the tracker title outranks any spelling cleaned from a heading.
3. **Merge duplicates.** Rows whose cleaned names match after punctuation and
   casing (`alnum_key`) are the same bill unless their printed numbers
   contradict it. The year a bill was debated is not evidence: one bill is
   often debated across two years. A row with no number joins the bill of the
   year it was debated, or the most complete one. Rows with the identical
   printed number also merge when their names describe the same bill
   ("Allocation" and "Allocations", "Co-ordination" and "Coordination");
   unrelated bills do share printed numbers in Hansard, but never similar
   names. The survivor is the most complete row: numbered, tracker linked,
   already correctly named, most debated. Its debates, speakers and counts
   move across; colliding mentions and speaker rows are combined rather than
   dropped, and any summary whose input changed is marked stale, never
   cleared.
4. **Tell recurring bills apart.** Appropriation, Finance, Division of Revenue
   and their like come back every year under the same name. The most debated
   bill keeps the plain name; the rest become "Name, 2025", then "Name, 2025
   (Senate Bill No. 8 of 2026)" if that is taken too. Grouping ignores these
   suffixes, so a later run keeps each bill on the name it was given. A name
   that could not be placed is logged and left alone.

Renames run inside one transaction behind unique temporary names, so a swap
cannot trip the unique constraint. Merges delete the duplicate row only after
every debate and speaker has been repointed, and the whole plan is applied
atomically: a failure leaves every name as it was.

The extractor is deliberately left alone. It has no way to know that today's
"Finance Bill" is a different bill from last year's, so fixing names belongs in a
target that can see every bill at once, and this target also absorbs the
procedural names future ingests add.

## The news-feeds and news targets

Together these find press coverage for bills and for statements and questions
raised in the House, so Bunge Hub can show what was reported alongside what
was said.

### news-feeds (no LLM)

Kenyan outlets publish RSS feeds of their latest stories. The outlets are
listed in `news::OUTLETS` (`crates/msingi-ingest/src/news.rs`): Nation, The
Standard, Citizen Digital, Capital FM, KBC, People Daily, Kenyans.co.ke and
Tuko. For each one the target reads the homepage and takes the feeds it
advertises (`<link rel="alternate" type="application/rss+xml">`), plus any
feeds listed for outlets whose homepage does not advertise them or refuses us.
Comment feeds are skipped.

Feeds only hold the last day or so. Paged feeds (WordPress, `?paged=N`) are
read back until 36 hours ago or ten pages; a feed that ignores the parameter
returns page one again, which adds nothing new and ends the walk. A feed whose
first page fails is retried once after five seconds: Nation's CDN has answered
its working feed with a one-off 404, and that feed holds only 25 stories. Each story
is stored once by URL in `news_articles`: headline, outlet, publication date,
image, and the first 400 characters of the feed's description as plain text.
The snippet is used only for matching and is never shown. Article text is
never fetched.

Because feeds roll over quickly, `news-feeds.yml` runs this every three hours.
It needs only the database secret. A run where no feed can be read exits
non-zero.

### news

`news` collects the latest stories first, then:

1. **Picks subjects.** Bills debated in the last 90 days, then statements and
   questions (`section_type` containing "statement") from the last 30 days
   that have a summary. Either kind is due only when stories have arrived
   since its last match (`news_checked_at`). A run checks at most
   `--news-limit` subjects (default 300).
2. **Finds candidates** in Postgres full-text search over each story's
   headline and snippet (`news_articles.search`, English stemming). A bill
   matches as an exact phrase with the year and number dropped ("The Finance
   Bill, 2025" becomes "Finance Bill"), published between 30 days before its
   first debate and 60 days after its last. A topic matches when a story
   contains at least two of up to six content words from its title, published
   between 3 days before its sitting and 21 days after. Only stories collected
   since the subject's last match and not yet linked to it are candidates, so
   nothing is judged twice. At most 20, newest first.
3. **Judges.** Subjects with candidates go to the model with the bill's or
   topic's summary and each candidate's headline, outlet, date and snippet. It
   replies with the numbers of the stories about that bill or matter. Words
   alone pull in other bills with similar names and stories that only share
   terms; the prompt tells the model to drop those and anything it is unsure
   of. At most 8 links per subject per run.
4. **Stores** the kept links in `bill_news` or `topic_news` with the model
   that judged them, and sets `news_checked_at` to the time the run started.
   A subject with no candidates costs no model call and is simply marked.

A model failure, or a reply with no number list, leaves the subject pending
for the next run. `--dry-run` reads feeds and judges candidates but writes
nothing, logging each kept headline.

When `bill-names` renames a bill or merges duplicates, the bill's
`news_checked_at` is cleared so it is matched again under the corrected name,
and the duplicates' links move to the surviving bill.

The prompts are short, so `news` suits the secondary provider
(`ENRICH_SECONDARY_TARGETS`). The nightly cron runs it right after
`youtube`, ahead of the long summary targets, so a run that hits the job
timeout still links coverage. Coverage starts from when collection began;
there is no backfill of older stories.

## Metrics

When `--metrics-url` points at a Prometheus pushgateway, the pipeline pushes after each batch:

| Metric | Type | Description |
|---|---|---|
| `summaries_written` | counter | Summaries persisted, labelled by `target` and `model` |
| `summary_failures` | counter | LLM call failures, labelled by `target` |
| `news_articles_collected` | counter | New stories stored from news feeds |
| `news_articles_linked` | counter | Stories the `news` target linked, labelled by `kind` (`bill` or `topic`) |
| `news_failures` | counter | Feeds that could not be read or model calls that failed, labelled by `stage` (`feed` or `relevance`) |
| `llm_input_tokens` | counter | Input tokens fed to the model (from provider usage stats) |
| `llm_output_tokens` | counter | Output tokens generated |
| `llm_reasoning_tokens` | counter | Reasoning/chain-of-thought tokens |
| `llm_model_fallbacks` | counter | Failures that fell through to the next model in the chain, labelled by the failed model |
| `llm_tokens_per_second` | gauge | Throughput of the most recent call |

Omitting `--metrics-url` disables pushing entirely (a no-op sink is wired in) with no effect on summaries.

## Running

```bash
# Local LM Studio (default provider)
make enrich-all MODEL=google/gemma-4-e4b

# Any OpenAI-compatible provider, via the Makefile passthrough
make enrich-all LLM_URL=https://openrouter.ai/api/v1 \
     LLM_API_KEY=sk-or-... MODEL=qwen/qwen3.5-9b METRICS_URL=http://localhost:9091
```

`make enrich-*` targets build the release binary first; `LLM_URL` and `LLM_API_KEY` route them to any provider (see the table above). For long-running enrichment keep the monitoring stack up (`make metrics-up`) and watch Grafana at `http://localhost:3001`. Scheduled CI runs are described above under "Scheduled runs (CI)".
