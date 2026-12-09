# Ingestion

How `msingi-pipeline ingest` scrapes parliamentary sittings and members from mzalendo.com and stores them in PostgreSQL. For command-line flags see the [ingest README](../crates/msingi-ingest/README.md); this document explains what the code actually does.

Entry points:

- `crates/msingi-ingest/src/bin/pipeline.rs` — CLI parsing, wiring, startup
- `crates/msingi-ingest/src/pipeline.rs` — `IngestPipeline` orchestration and run accounting
- `crates/msingi-ingest/src/postgres.rs` — `PostgresStore` implementation of `DataStore`
- `crates/msingi-ingest/src/extract/` — deterministic extraction from a parsed sitting

## Startup

Every pipeline invocation, including `--dry-run`:

1. Connects to PostgreSQL (`--database-url` or `DATABASE_URL`).
2. Applies **all** migrations via `store.migrate()`. Migrations are a single concatenated script (`MIGRATIONS` in `postgres.rs`) executed with `sqlx::raw_sql` on every startup, so each file must be idempotent (`IF NOT EXISTS`, `ON CONFLICT`).
3. Builds a `MzalendoHansardScraper` (one client for the archive site, one for the current site).

## Source routing and identity

Mzalendo's two site generations, and Parliament's own site:

| Source key | Base URL | Used for |
|---|---|---|
| `mzalendo-archive` | `info.mzalendo.com` | Sittings before **2013-03-28** (HTML parsing) |
| `mzalendo-current` | `mzalendo.com` | Sittings on/after the cutoff (HTML listing + official PDF transcript) |
| `parliament-go-ke` | `www.parliament.go.ke` | Hansard PDFs and video links from Parliament's listings, attached to the sittings they record by `parliament-sources` (#131). Committees, their members and reports, by the `committees` enrichment target (#152). Transcripts still come from mzalendo until #132. |
| `kenya-law` | `kenyalaw.org` | Every bill both Houses have printed since 2013, linked to our bills and added where we hold none, by the `kenya-law-bills` enrichment target (#151). See [docs/enrichment.md](enrichment.md#the-kenya-law-bills-target-no-llm). |

Parliament's listings are paged Drupal tables, one per House, filtered by `field_parliament_value` (`2013` for the 11th Parliament, `2017` to `2021` for the 12th, `2022` for the 13th). The scraper reads only the main table, since every page repeats a sidebar of the latest documents, and sends at most one request a second. Each PDF's sitting date and session come from its hand-typed file name, so they are a hint until the PDF's cover page confirms them. Rows that are not Hansards, have no readable date, or re-upload a file already listed come back in `skipped`.

Parliament also keeps every Hansard in two DSpace 7 repositories, `hansardna.parliament.go.ke` (National Assembly, 1995 onward, 7th to 13th Parliament) and `hansardsn.parliament.go.ke` (Senate, 2013 onward). `ParliamentScraper::fetch_repository_hansards` pages through a House's repository oldest first, forty reports a request (halved down to five when the server is slow) with each report's PDF and collection embedded, a second apart (#135). The sitting date is the record's `dc.date.issued` unless it contradicts the weekday in the title, in which case the title's date is used. The session comes from the title, and the parliament from the record's collection ("7th Parliament"), or from the sitting date for the special collections such as state openings. Reports come back as the same `ParliamentHansardListing` the listing scraper returns, so they can be matched the same way. Nothing reads them into sittings yet.

### mzalendo's Hansard is incomplete and sometimes wrong

mzalendo re-hosts Parliament's Hansard PDFs, but its copy has gaps and errors. Don't treat it as a complete or reliable record. That is why Parliament's own listing is the main source, and mzalendo is only the fallback. A check of the 13th Parliament's sittings against Parliament's listing in December 2026 (#202) found:

- **Sittings missing entirely.** 23 sittings Parliament lists were not on mzalendo:
  - 13 days that had no copy at all, such as Senate 2022-10-06 and 2024-07-04, and NA 2026-05-26, 2026-05-28, 2026-06-02 and 2026-06-16;
  - 10 days where only one of the day's two sittings was there.
- **The same sitting uploaded twice under two titles.** On days with a morning and an afternoon sitting, both documents sometimes hold the same transcript. The real second sitting is then missing. This happened on 10 days, such as NA 2025-01-16, where both "morning" and "afternoon" are the 9.30 a.m. sitting, and NA 2023-10-11, where both are the afternoon.
- **Wrong session in the title.** mzalendo titles the National Assembly's 9.30 a.m. Wednesday and Thursday sittings "Afternoon Sitting". 23 held sittings carried the wrong label.
- **A sitting split across several documents, or re-uploaded under a new file name** (a random suffix such as `_TsKrmYg`), so one sitting appears as two or more.
- **A sitting filed under the wrong day.** Document 2194, titled 1 August 2024, is the Senate's 31 July afternoon sitting.

How the pipeline copes:
- A sitting's session comes from the start time in its own transcript, not from mzalendo's title (`fix-sessions` repairs held rows).
- Copies are folded only when they open with the same speeches, or when Parliament lists one PDF for them, every copy's start time agrees, and each records the listing's date (`parliament-sources --fold-copies`).
- Sittings Parliament lists and we lack are added from its PDFs (`parliament-transcripts --add-missing`), including a session we don't hold on a day we do.

Parliament's listing has errors of its own too. Some PDFs record a different day from the one they are listed under. Those are refused on validation and reported, never guessed.

### Attaching Parliament's PDFs (`parliament-sources`)

`msingi-pipeline parliament-sources --parliament 13th-parliament [--house na|senate] [--dry-run] [--report out.json]` crawls both Houses' listings and records each PDF as a `sitting_sources` row under `parliament-go-ke` on the sitting it records. The row's external key is the file's path, so `http://`, `www.` and re-crawls resolve to the same row, and a PDF once attached never moves to another sitting. It never creates a sitting: a PDF for a day we hold no sitting is reported, and taking transcripts from these PDFs is #132.

A PDF matches on house, date and session, in this order:

1. A held sitting already transcribed from the same PDF.
2. The only sitting that day, when either side gives no session.
3. The one sitting that day with the session the file name gives.
4. When the file name gives none and the day has several sittings, or its session matches none of them, the session read from the PDF's first page ("The Senate met at 2.30 p.m."; before noon is morning, from 17:00 evening). When the first page dates the sitting differently, its date is used and the difference reported.

Held sessions come from the latest source snapshot (`raw_json->>'session_type'`, canonicalised from labels like "Afternoon Sitting · Mzalendo"), since the `session_type` column keeps whatever the first ingest recorded.

Each attached sitting that has no video also gets the one its listing row links, stored as `https://www.youtube.com/watch?v=ID`. The video's title, read from YouTube's oEmbed endpoint, must name the same House and date first: the listing links the wrong day's video now and then (its row for 24 July 2025 links an April 2026 stream). A sitting that already has a different video keeps it, since its transcript and timestamps belong to that video, and the difference is reported. This replaces the channel scrape for most sittings (#134).

Anything else is reported, not guessed: unmatched PDFs (with held sittings within three days that Parliament does not date, in case the two sources date a sitting differently), ambiguous days (two held sittings with the same session, such as mzalendo's duplicate documents), session conflicts, unreadable covers, and held days Parliament does not list. The run is audited in `ingestion_runs` under `parliament-go-ke` and is `partial` while any PDF is left unattached, with the details in `error_metadata`.

### Transcripts from Parliament's PDFs (`parliament-transcripts`)

`msingi-pipeline parliament-transcripts --parliament 13th-parliament [--dry-run]` makes Parliament's own PDF the transcript of every held sitting `parliament-sources` attached it to (#132). mzalendo's transcripts come from the same PDFs re-hosted, so most read the same; Parliament's copy is the authority when they differ (mzalendo sometimes serves a different sitting's PDF, and Parliament re-uploads corrected editions).

For each attached sitting:

1. The PDF is read and must record the sitting's House and date, or the sitting is left alone and the run fails closed.
2. What only mzalendo's page has is carried over: the session label, the page summary, and the speakers' profile links (by printed name).
3. If the transcript then reads the same as the one held, only the source is recorded (`raw_json.source`, `url`, `pdf_url`, `sittings.source`). A sitting summary that matched the old transcript is kept fresh, since the words did not change.
4. If it differs, the sitting is reconciled like any ingest: derived rows are replaced, and changed summaries go stale. The run logs each such sitting with its speech and word counts.

A sitting already read from Parliament is skipped without loading its transcript, and `ingest --refresh-existing` from mzalendo skips it too, so a refresh never takes a transcript back. After a fix to the PDF parser, `--reparse` reads those sittings' PDFs again as well. A reparse of every sitting takes about 13 hours. If one stops part-way, `--skip FILE` leaves out the PDF URLs listed in the file, one per line, so a restart carries on instead of starting over. The `Fetching Hansard PDF:` lines of the stopped run's log give that list; drop the last one, which may not have been written.

Each held transcript is loaded only when its sitting is reached. All of them together are hundreds of megabytes, more than Supabase's connection pooler passes in one result. The run is recorded under `parliament-go-ke` with `operation = "parliament_transcripts"`.

On the September to October 2026 test database: 35 attached sittings, 34 read the same, and NA 22 October differed. Parliament's corrected edition fixes spellings ("Funyula"), joins split headings, and, with the heading fix below, yields 5 bill mentions where mzalendo's copy gave 1.

### Database size (`DB_SIZE_LIMIT_MB`)

Every pipeline command checks the database before it migrates (#179):

- **Read-only database.** If it refuses writes (`default_transaction_read_only = on`, which Supabase turns on when a project outgrows its plan's disk), the command stops with an error that says so. It does not fail later on its first write.
- **Near the limit.** With `--db-size-limit-mb` / `DB_SIZE_LIMIT_MB` set to the plan's disk limit in megabytes, it warns from 80% of that limit.

In GitHub Actions both messages are also annotations on the run. The scheduled workflows read the limit from the `ENRICH_DB_SIZE_LIMIT_MB` repository variable; if it is unset, only the read-only check runs.

### Joint sittings (`merge-joint-sittings`)

A joint sitting of the National Assembly and the Senate, such as the President's State of the Nation address, is one sitting and is held as one, with `house = 'Joint Sitting'` (`House::Joint`, serialized `joint`) (#174).

- **Reading.** Its PDF's cover says "JOINT SITTING OF THE NATIONAL ASSEMBLY AND THE SENATE" and "(Parliament met at 2.52 p.m. …)". `hansard_pdf` reads that as `House::Joint`, even when the running header names one House.
- **Identity.** mzalendo files a joint sitting under each House, sometimes twice, and each House's listing on parliament.go.ke carries its PDF. A joint sitting is identified by its date: a new source of a joint sitting attaches to the one already held that day instead of becoming a second row.
  - `parliament-sources` treats a held joint sitting as a candidate under either House.
  - `parliament-transcripts` relabels a held National Assembly or Senate row "Joint Sitting" when Parliament's PDF says it is one.
  - `parliament-transcripts --add-missing` adds a joint sitting nobody holds from whichever House's listing comes first, once, as a joint sitting. The other House's copy of the PDF then counts as a held day, and `parliament-sources` attaches it.
  - `parliament-sources` confirms a joint sitting's video by its date alone. Its YouTube title names the occasion ("STATE OF THE NATION ADDRESS") or either House.
- **Speakers.** A joint sitting's speakers are matched against members of both Houses.
- **Merging existing copies.** `msingi-pipeline merge-joint-sittings [--dry-run]` folds the copies held before this into one sitting per day. A row counts as a joint sitting when it's labelled one, or when its transcript opens with the joint heading. The row Parliament's PDF is attached to survives, else the National Assembly's. It takes the others' sources, and any video or captions it lacks, and the others are deleted with their derived rows, which only repeat its own. The command is idempotent; a second run folds nothing.

### Sessions (`fix-sessions`)

A sitting's session (morning, afternoon or evening) comes from its transcript's start time: "The House met at 9.30 a.m." is a morning sitting. Before noon is morning, before 5 p.m. afternoon, and later evening (`msingi::hansard_pdf::session_from_start_time`). A source's label is used only when the PDF gives no start time. That matters because mzalendo titles the National Assembly's 9.30 a.m. Wednesday and Thursday sittings "Afternoon Sitting", and Parliament's file names often leave the session out (#202).

`msingi-pipeline fix-sessions [--dry-run]` repairs held sittings labelled before this:

- **Relabel.** Each sitting's session is set from its start time, in the column and in `raw_json`. A start time before 8 a.m. is taken as a misread, and that sitting keeps its label.
- **Fold copies.** Sittings that then share a House, day and session are folded into one, but only when their first five speeches are the same. That covers a sitting mzalendo uploaded twice. As with `merge-joint-sittings`:
  - The survivor is the one Parliament's PDF is attached to, else the fullest.
  - It takes the copies' sources, and any video, captions and section timestamps it lacks.
  - The copies are deleted with their derived rows.
- **Review.** Sittings that share a session but open differently are left apart and listed. Examples are a Senate special sitting held the same afternoon as the main one, a PDF Parliament filed under the wrong day, and Parliament's and mzalendo's copies of one sitting, whose text is extracted differently.

The command is idempotent. Run it with `--dry-run` first: folding deletes rows.

`parliament-sources --fold-copies` deals with copies that don't open alike. mzalendo sometimes splits one sitting across several PDFs, or re-uploads it, and those copies leave Parliament's PDF for that sitting `ambiguous` ("2 sittings fit"). With the flag, the copies are folded into one sitting and the PDF is attached to it (match `folded_copies`), when both of these hold:

- Parliament lists only that PDF for the House, day and session. A PDF whose file name gives no session counts as possibly that session.
- Every copy's transcript says it met in that session. A label alone is not enough: before `fix-sessions` relabels them, mzalendo's 9.30 a.m. sittings are still labelled "Afternoon".

The scheduled runs don't pass the flag. Run `fix-sessions` first, then `parliament-sources --fold-copies --dry-run`, then `parliament-transcripts` for the sittings that now have Parliament's PDF.

Some of those session conflicts are a sitting nobody holds. mzalendo sometimes has only the morning of a day Parliament also has an afternoon for, and the morning is often uploaded twice and labelled "Afternoon". `parliament-transcripts --add-missing` therefore adds a PDF for a held day when both of these hold:
- its own start time gives a session we don't hold that day;
- the start time is plausible (after 8 a.m.).

A PDF with no start time on a held day is still left to `parliament-sources`.

The fold guard also checks the day each copy's transcript records. mzalendo once filed 31 July 2024's afternoon under 1 August, and a fold on start times alone merged it into 1 August's sitting.

Some of those session conflicts are a sitting nobody holds. mzalendo sometimes has only the morning of a day Parliament also has an afternoon for, and the morning is often uploaded twice and labelled "Afternoon". `parliament-transcripts --add-missing` therefore adds a PDF for a held day when both of these hold:
- its own start time gives a session we don't hold that day;
- the start time is plausible (after 8 a.m.).

A PDF with no start time on a held day is still left to `parliament-sources`.

The fold guard also checks the day each copy's transcript records. mzalendo once filed 31 July 2024's afternoon under 1 August, and a fold on start times alone merged it into 1 August's sitting.

### Bill identity (`fix-bills`)

A bill's name is not its identity. "Health (Amendment) Bill" was a Senate bill of 2025 and a National Assembly bill of 2024, and the Division of Revenue Bill comes back every year. Bills used to be stored by name alone, so every bill of one title shared one page, one sponsor and one journey (#213: 87 pages held more than one bill, and 97 of 273 sponsor links named someone other than the sponsor shown).

**Which bill a debate is about** (`bill_identity.rs`):

- The printed number is read in any spelling ("National Assembly Bills No.56 of 2024", "Senate Bill No. 12 of 2025") as a key such as `na-56-2024`. `bills.bill_key` is generated from `bill_number` by the SQL function `bill_key_of`, which mirrors `BillKey::parse`; a database test checks they agree.
- A numbered debate belongs to the bill with that number **and** a similar name, with the procedural wording ("Approval Of The Mediated Version Of The …") set aside. The number alone is not enough: Hansard has printed one number on two unrelated bills. Once the numbers agree, the names may differ in spelling ("Enquiry"/"Inquiry", "Privatisation"/"Privatization", "Meteorology"/"Meteorological") or use an acronym ("IEBC").
- A heading that runs two bills together ("THE COUNTY WARDS … BILL (SENATE BILLS NO. 20 OF 2024) THE REFERENDUM BILL (SENATE BILLS NO. 3 OF 2026)") is the last bill it names, with that bill's number.
- A numbered bill's House is the House its number names, whichever House debated it first.
- A numbered debate can claim a namesake stored without a number, if that namesake was debated in the same Parliament.
- A debate without a number belongs to the namesake debated nearest in time in the same Parliament, or to an undebated row of exactly that name.
- A motion that names the bill only by its number ("Reduction Of Publication Period Of A Specified Bill (National Assembly Bill No. 10 of 2024)") belongs to the bill with that number debated nearest in time.
- A new bill whose name is taken is told apart by year, then by printed number: "Health (Amendment) Bill, 2024".

**Sponsors.** Each debate records its mover (`bill_mentions.mover_id`, a speaker). A bill's sponsor is the mover of its earliest Second Reading, or failing that of its earliest debate, and `sponsor_id` is that speaker's member. The name shown and the member linked therefore cannot disagree. A bill whose debates name no mover has no sponsor. The sponsor is refreshed for every bill a sitting write touches, and for all bills after members are synced.

**Repairing stored rows.** `msingi-pipeline fix-bills [--dry-run]` reads every sitting's stored transcript once, groups the debates into bills by the rules above, and in one transaction:

- splits a page holding several bills: the largest keeps the page, and in a tie the bill whose number the page already carries;
- gathers a bill spread over several pages onto the page holding most of its debates, and merges the emptied pages into it;
- renumbers a page that carried another bill's number, clearing its tracker, document and Kenya Law links so the no-LLM targets match them again;
- folds in undebated copies of a bill: rows the bill tracker or Kenya Law added with the bill's number and a similar name because they could not match the debated row. A bill that would otherwise need a new page takes such a copy as its page instead, keeping its links;
- marks the journeys of changed pages stale;
- sets each numbered bill's House from its number;
- records the mover of every debate stored without one (ingest's choice stands where it made one) and takes every sponsor from the movers.

Debates move with their summaries and speakers; where a moved debate lands on a bill and stage that already has a row for that sitting, the two fold into one and keep the first mover either had. Running it again on a repaired store plans nothing. Afterwards, run `bill-names`, `bill-stages`, `bill-documents` and `kenya-law-bills` to rematch the cleared links; the nightly enrich rewrites the stale journeys.

### Re-extracting stored sittings (`reextract`)

`msingi-pipeline reextract [--start-date …] [--end-date …] [--dry-run]` rebuilds each stored sitting's speakers, bill mentions and topics from the transcript already in `sittings.raw_json`, without fetching anything. Run it after changing extraction (as for #157). Each sitting goes through the same reconciliation as an ingest: rows that come out the same are untouched, changed rows are replaced and their summaries marked stale, and rows no longer extracted are deactivated. The run is recorded in `ingestion_runs` with `operation = "reextract"`.

`sitting_source_keys()` in `pipeline.rs` decides which source keys a sitting ingest claims: archive only if the range ends before the cutoff, current only if it starts on/after the cutoff or no dates are given, both if the range spans it. The scraper itself (`mzalendo/unified/scraper.rs`) routes listings the same way and merges both sources in parallel for spanning ranges.

Identity is decoupled from URLs because the current site has been redesigned:

- Canonical rows live in `sittings` / `members`; source-specific identity lives in `sitting_sources` / `member_sources` (`data_sources` registry, migrations 0015+).
- An **external key** is preferred: the numeric document id for current sittings (`/democracy-tools/hansard/document/2438/` and the older `...-sitting-2438` slug form share the key `2438`), the person slug for members. Archive sitting URLs have no external key and match on normalized URL only.
- A listing counts as already ingested when its source key matches **and** (external keys match, or normalized URLs match). Namespaces are kept separate: an archive row never suppresses a current listing.
- URLs are normalized (host/scheme canonicalised, query and fragment stripped, trailing slash trimmed) in `store.rs`.

## Ingest flow (sittings)

All sitting ingestion funnels through `IngestPipeline::ingest_sittings`, whether it came from `ingest`, a date range, or `--refresh-existing`:

```
start_ingestion_run (per routed source)
        │
list_sittings ──► classify each listing:
        │            ├─ ExternalPdf ──────────► skipped + unsupported  (run goes partial)
        │            ├─ already ingested ─────► skipped                (unless --refresh-existing)
        │            └─ actionable ───────────┐
        │                                     ▼
        │                    batches of `concurrency`: get_sitting → extract → reconcile
        │
finish_ingestion_run (validated accounting, status succeeded|partial|failed)
```

1. **Audit rows first.** One `ingestion_runs` row per routed source key is created *before* any network call, so a crash always leaves a `running` row with no `finished_at` for an operator to investigate.
2. **Discovery.** `scraper.list_sittings(options)` returns listings tagged with `source` and `kind`. A discovery failure finishes every run as `failed` and exits 1.
3. **Classification.** Each listing becomes exactly one outcome:
   - `kind == ExternalPdf`: the pipeline has no parser that can prove an externally hosted PDF yields the same complete extraction as a transcript, so it **fails closed** — recorded as skipped with reason `unsupported_external_pdf`, forcing a `partial` run and a non-zero exit even if everything else succeeds.
   - Already ingested (matched via `list_ingested_sitting_sources`): skipped, counted in `error_metadata.already_ingested_count`. Suppressed by `--refresh-existing`.
   - Otherwise: actionable.
4. **Fetch + extract.** Actionable listings are processed in chunks of `--concurrency`. `get_sitting` detects the source from the URL and either parses the archive HTML or extracts the current PDF deterministically in-process (`current/pdf.rs`, pure-Rust `pdf-inspector`; OCR-requiring PDFs are rejected with an explicit error). The PDF carries no profile links, so the current scraper also reads the profile link mzalendo's sitting page puts on each printed name (`div.contributor-name > a`) and gives it to PDF contributions with the same printed name, matched ignoring curly quotes, full stops, spacing and a trailing colon. A name the page links to two different profiles is left unlinked. Speaker linking then checks each link against the printed seat (see [Speaker links](enrichment.md#speaker-links-no-llm)). Each parsed sitting then goes through deterministic extraction (below). A fetch or parse failure records stage `fetch_or_parse`; a store failure records stage `store`.
5. **Transactional reconciliation.** `store.reconcile_sitting` writes the whole sitting snapshot in one transaction (below).
6. **Completion.** Each run's counts are accumulated in a `RunAccumulator` and written once by `finish_ingestion_run`. If anything failed or was unsupported, the command returns `IngestError::Incomplete` and exits 1 — `succeeded` runs are the only ones with a zero exit.

### Deterministic extraction

Everything derivable without an LLM is extracted deterministically in `extract/` from the parsed `HansardSitting`:

- **Speakers** (`extract/speakers.rs`): tallies speech counts per unique `(name, url)` pair across all contributions. `is_noise_speaker` drops collective address terms ("Hon. Members"), role fragments ("Hon", "Sen"), presiding-role-plus-motion artifacts ("Hon. Speaker, I beg to move"), digits-first garbage, and implausibly long names.
- **Bills** (`extract/bills.rs`): finds debate segments whose subsection title (or flat section type, for archive-style sections) names a bill — must end in `BILL`/` ACT`, pass exclusion patterns (e.g. NG-CDF, constituency matters), and survive stage-prefix stripping (`CONSIDERATION OF THE REPORT ON THE …` → bill name). For each mention: legislative stage from the title or from a motion that the Bill "be (now) read a … Time" (a clause or schedule read a Second Time in the Committee of the whole House is not a reading of the Bill), the printed bill number (the heading's, or the debate's when the heading prints none, in one canonical form; see [Bill identity](#bill-identity-fix-bills)), the **mover** (the first speaker to move a reading of the Bill, leaving out presiding officers and lines the parser misread as names; other motions, such as a new clause or that the House resume, do not count), and per-speaker concatenated contributions.
- **Topics** (`extract/topics.rs`): subsections under section types like `QUESTIONS AND STATEMENTS`, `STATEMENTS`, `NOTICES OF MOTION(S)`, `COMMUNICATION FROM THE CHAIR`, `ADJOURNMENT`. Skips bill/act titles and bill-citation announcements (the bill extractor owns those), and subsections with no non-noise contributions. Produces per-speaker concatenated contributions per topic.

### Reconciliation model

`reconcile_sitting` (`postgres.rs`) is one transaction:

1. **Upsert the canonical sitting.** Updates preserve derived data: AI summaries are never overwritten (COALESCE), but if the summary-relevant input changed, `*_stale_at` is set (input hashes are tracked by migration 0016) so enrichment regenerates them.
2. **Deactivate, then reactivate.** All sitting-scoped derived rows (`sitting_speakers`, `bill_mentions`, `bill_mention_speakers`, `topics`, `topic_speakers`) are flipped to `active = false` first, then the current extraction snapshot is upserted and marked active. Rows missing from the new snapshot stay inactive — **derived rows are never deleted**, and their summaries survive for audit and recovery. Application queries must filter on `active`.
3. **Link speakers** to canonical members (speech counts), and give every bill debated in the sitting its sponsor from its movers (see [Bill identity](#bill-identity-fix-bills)).

The result: a sitting's active projections always exactly match its latest successful extraction, and the transaction makes partial states invisible.

## Members

- `ingest_members(parliament)`: fetches all members of both houses for a parliament from the **current** source only, upserts each as a canonical member plus a `member_sources` alias (external key = person slug, so legacy `/person/x` and current `/mps-performance/.../x` URLs resolve to one row), then runs two bulk operations: `link_speakers_to_members` (profile links first, then name similarity, both checked against the seat printed with the speaker's name; see [Speaker links](enrichment.md#speaker-links-no-llm)) and `link_bill_sponsors_to_members`, which takes every bill's sponsor from its movers again so newly linked speakers reach the bills they moved.
- `ingest_member_profiles(concurrency)` (`--import-profiles`): fetches each stored member's profile page (photo, biography, party, positions, committees, speech statistics) and updates via COALESCE — existing values are never overwritten, so the pass is safely re-runnable.
  `members.party_abbreviation` is generated from the party name by the `party_abbreviation()` SQL function (migration 0035): "ODM" for "Orange Democratic Movement", using the initials the Hansard prints after members' seats. A new party gets its initials by adding it to that function.

Both are audited in `ingestion_runs` under `mzalendo-current` with the same accounting rules as sittings.

## Dry runs

`--dry-run` fetches, parses, extracts, and resolves every sitting — the network and parser work is real — but writes no canonical or derived data. It still applies migrations and still writes its `ingestion_runs` audit rows, so a rehearsal leaves a truthful record without touching data.

## Scheduled runs (CI)

`.github/workflows/ingest.yml` runs this pipeline on a cron — the 1st and 15th of each month at 04:00 UTC (roughly every two weeks), plus manual `workflow_dispatch` with optional `start_date`/`end_date` inputs. It reuses the enrichment workflow's `ENRICH_DATABASE_URL` secret for the database, so there is nothing extra to configure. Each run is a full idempotent pass: sittings first (already-ingested ones skipped), then the members import, each phase reported independently — a transient failure in one does not stop the other, but the job still fails closed rather than claiming completeness, and the next scheduled run retries the stragglers.

## Run accounting invariants

`IngestionRunCompletion::validate()` (in `store.rs`) rejects, and unit tests pin:

- `processed = succeeded + skipped + failed` and `processed <= discovered` — exactly one terminal outcome per discovered item.
- A `succeeded` run must have no failures and no error message.
- A `failed` run means discovery failed or every discovered item failed; anything in between is `partial`.

Inspect recent runs with the SQL in the [ingest README runbook](../crates/msingi-ingest/README.md#run-interpretation). An external PDF listing shows up as skipped with reason `unsupported_external_pdf` and still makes the run `partial`.
