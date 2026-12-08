<!-- The Rust code blocks in this file are compiled as doctests: lib.rs includes it as
     the crate's top-level doc when every source feature is on. Keep them marked
     `rust,no_run`, because they call live sources and CI runs offline. -->

# msingi

The core library of [msingi](https://github.com/mwananchi-tech/msingi) (formerly odnelazm): scrapers and parsers for Kenyan parliamentary records. It reads three sources, and each has its own scraper.

| Source | Scraper | What it reads |
|---|---|---|
| [mzalendo.com](https://mzalendo.com) and its archive at [info.mzalendo.com](https://info.mzalendo.com) | `msingi::mzalendo::MzalendoHansardScraper` | Hansard sittings and transcripts, member lists and profiles, the bill tracker |
| [parliament.go.ke](https://www.parliament.go.ke) | `msingi::parliament::ParliamentScraper` | Each House's Hansard PDFs and the transcripts in them, its Hansard repositories back to 1995, and committees with their members and reports |
| [kenyalaw.org](https://kenyalaw.org) | `msingi::kenya_law::KenyaLawScraper` | Every bill both Houses have published since 2013 |

Where the data is the same, the scrapers return the same types: a transcript is a `HansardSitting` whichever source read it. Most types are re-exported at the crate root. The [source traits](#source-traits) let code work with any scraper that offers a kind of data.

**Before redistributing data** fetched with msingi, read [DATA_LICENSING.md](https://github.com/mwananchi-tech/msingi/blob/main/DATA_LICENSING.md). The data belongs to its sources, and the GPL covers only the code.

## Features

Every source is a Cargo feature, and all three are on by default. Turn off the defaults to build only the sources you use: the HTTP client, HTML parser, PDF extractor and the other source-only dependencies are enabled by these features.

| Feature | Default | What it turns on |
|---|---|---|
| `mzalendo` | yes | `msingi::mzalendo::MzalendoHansardScraper`; it needs both halves below |
| `archive` | with `mzalendo` | the info.mzalendo.com half |
| `current` | with `mzalendo` | the mzalendo.com half |
| `parliament` | yes | `msingi::parliament::ParliamentScraper` |
| `kenya-law` | yes | `msingi::kenya_law::KenyaLawScraper` |

```toml
# Kenya Law's bill listing only: no mzalendo or Parliament code, and none of
# their HTTP, HTML or PDF dependencies.
msingi = { git = "https://github.com/mwananchi-tech/msingi", default-features = false, features = ["kenya-law"] }
```

The mzalendo facade routes between the archive and current sites, so it is built from both halves. Enable `mzalendo` rather than `archive` or `current` alone: a single half has no public scraper of its own.

## mzalendo

Mzalendo publishes current records on mzalendo.com and keeps older ones on info.mzalendo.com. `MzalendoHansardScraper` reads both and routes by date: sittings before 2013-03-28 come from the archive site, later ones from mzalendo.com, and a date range that spans the cutoff is read from both in parallel and merged.

For a current sitting, mzalendo gives the listing and the link to the official Hansard PDF. The transcript is extracted from that PDF in-process with the pure-Rust `pdf-inspector` crate. A PDF with pages that need OCR is rejected rather than guessed at. Archived sittings are parsed from the archive site's HTML.

```rust,no_run
use msingi::mzalendo::MzalendoHansardScraper;
use msingi::{House, SittingListOptions};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let scraper = MzalendoHansardScraper::new()?;

    // List recent sittings (current source, page 1)
    let listings = scraper.list_sittings(SittingListOptions::default()).await?;

    // A date range that spans 2013-03-28 is read from both sites and merged
    let listings = scraper.list_sittings(SittingListOptions {
        start_date: Some("2010-01-01".parse()?),
        end_date: Some("2014-12-31".parse()?),
        house: Some(House::Senate),
        ..Default::default()
    })
    .await?;

    // Fetch a sitting transcript (source detected from URL or slug)
    let sitting = scraper
        .get_sitting("thursday-12th-february-2026-afternoon-sitting-2438")
        .await?;

    // List members
    let members = scraper
        .list_members(House::NationalAssembly, "13th-parliament", 1)
        .await?;

    // Fetch all members from both houses in parallel
    let all = scraper.list_all_members_all_houses("13th-parliament").await?;

    // Fetch a member profile
    let profile = scraper
        .get_member_profile(
            "https://mzalendo.com/mps-performance/national-assembly/13th-parliament/boss-gladys-jepkosgei/",
            false, // all_activity
            false, // all_bills
        )
        .await?;

    // One page of the bill tracker
    let tracker = scraper.list_tracker_bills(1).await?;

    Ok(())
}
```

## Parliament

Parliament publishes each House's Hansard as a paged list of PDFs on parliament.go.ke, and keeps every report in two Hansard repositories, back to 1995 for the National Assembly and 2013 for the Senate. It also publishes each committee's members and reports. The site shows only the sitting Parliament's committees, so `fetch_committees` refuses any other.

```rust,no_run
use msingi::parliament::{ParliamentScraper, current_parliament};
use msingi::House;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let scraper = ParliamentScraper::new()?;
    let parliament = current_parliament();

    // Every Hansard PDF the National Assembly lists for the sitting Parliament
    let hansards = scraper
        .fetch_hansard_listings(House::NationalAssembly, parliament)
        .await?;

    // The transcript in one of those PDFs
    if let Some(listing) = hansards.listings.first() {
        let sitting = scraper.fetch_transcript(&listing.pdf_url).await?;
    }

    // The National Assembly's committees, then the members and reports of one
    let committees = scraper
        .fetch_committees(House::NationalAssembly, parliament)
        .await?;
    let committee = scraper.fetch_committee(&committees[0]).await?;

    // Every report in the Senate's Hansard repository
    let repository = scraper.fetch_repository_hansards(House::Senate).await?;

    Ok(())
}
```

## Kenya Law

Kenya Law lists every bill both Houses have published since 2013. `KenyaLawScraper` reads that listing. Each bill comes back with its title, House and year, and a link that stays the same across the bill's versions.

```rust,no_run
use msingi::kenya_law::KenyaLawScraper;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let scraper = KenyaLawScraper::new()?;

    // Every bill both Houses have published since 2013
    let bills = scraper.fetch_bills().await?;

    for bill in &bills {
        println!("{} ({})", bill.title, bill.year);
    }

    Ok(())
}
```

## Source traits

`msingi::source` holds a trait per capability. A scraper implements the ones it has, so code that needs only "something that reads a transcript" does not have to name a site.

| Trait | Gives | `MzalendoHansardScraper` | `ParliamentScraper` |
|---|---|---|---|
| `TranscriptSource` | A sitting's transcript, from a sitting page or a Hansard PDF | yes | yes |
| `HansardPdfSource` | A House's Hansard PDF list, and the cover page of one PDF | | yes |
| `CommitteeSource` | A House's committees, each with its members and reports | | yes |

The traits a build gets follow its features: `HansardPdfSource` and `CommitteeSource` are Parliament's, so they exist only with the `parliament` feature on.

```rust,no_run
use msingi::mzalendo::MzalendoHansardScraper;
use msingi::parliament::ParliamentScraper;
use msingi::source::{SourceError, TranscriptSource};

// Counts the sections of the transcript at a URL, for any scraper that
// implements TranscriptSource.
async fn section_count(source: &impl TranscriptSource, url: &str) -> Result<usize, SourceError> {
    Ok(source.transcript(url).await?.sections.len())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // mzalendo serves sitting pages and Parliament serves its Hansard PDFs,
    // so the same function reads either.
    // A bare number is a document id on mzalendo's current site.
    let page = section_count(&MzalendoHansardScraper::new()?, "3237").await?;
    let pdf = section_count(
        &ParliamentScraper::new()?,
        "https://www.parliament.go.ke/sites/default/files/2026-11/hansard.pdf",
    )
    .await?;

    println!("{page} sections from the page, {pdf} from the PDF");

    Ok(())
}
```

Write the parameter as `&dyn TranscriptSource` instead to choose the scraper at run time.

Not every capability is behind a trait. Member lists, the bill tracker and Kenya Law's listing are called on their concrete scrapers: each has one caller and nothing to substitute, so a trait would be indirection. Add one when a second source or a test double appears.

Each enabled scraper has its own error type: `msingi::mzalendo::MzalendoScraperError`, `msingi::parliament::ScraperError` and `msingi::kenya_law::ScraperError`. The trait methods return `msingi::source::SourceError`, which wraps the errors of the sources that are on, so code written against a trait handles one error type.
