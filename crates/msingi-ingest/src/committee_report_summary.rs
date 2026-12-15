//! Reading a committee report's text and building the prompt that
//! summarises it (#223).
//!
//! Committee reports are mostly scans: in a sample of twenty reports about
//! bills, nineteen had no text layer. Others have one, and some are long: the
//! report on the Basic Education Bill, 2026 runs to 1,232 pages. So only the
//! first [`PAGE_LIMIT`] pages are read. `pdftotext` reads each page's text
//! layer, and a page with little or no text is rendered with `pdftoppm` and
//! read with `tesseract`. All three come from poppler-utils and tesseract-ocr,
//! which the enrich job installs.
//!
//! The page cap keeps one report to a few minutes. A report's body (the
//! foreword, the submissions, the findings and the recommendations) comes
//! first; the annexes after it are minutes, adoption lists and memoranda.

use std::path::Path;

use chrono::NaiveDate;
use tokio::process::Command;
use uuid::Uuid;

use crate::prompt::render;

/// The most pages read from one report.
pub const PAGE_LIMIT: u32 = 80;
/// The most characters of a report sent to the model; the prompt says when
/// the text was cut.
pub const TEXT_CHAR_LIMIT: usize = 300_000;
/// A page whose text layer has fewer characters than this is read by OCR.
const MIN_PAGE_CHARS: usize = 200;
/// Fewer characters than this in the whole report means there is nothing to
/// summarise.
const MIN_REPORT_CHARS: usize = 1_000;

/// A committee report linked to a bill, waiting for a summary.
#[derive(Debug, Clone)]
pub struct PendingReportSummary {
    pub report_id: Uuid,
    pub title: String,
    pub url: String,
    pub uploaded_month: Option<NaiveDate>,
    pub committee: String,
    pub house: Option<String>,
    pub bill: String,
}

/// The text read from a report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportText {
    pub text: String,
    /// Whether any page was read by OCR rather than from the text layer.
    pub ocr: bool,
    /// Whether pages or characters were left out.
    pub truncated: bool,
}

/// Why a report's text could not be read.
#[derive(Debug, thiserror::Error)]
pub enum ReportTextError {
    /// `pdftotext`, `pdftoppm`, `pdfinfo` or `tesseract` is not installed. The run fails:
    /// every report would be skipped otherwise.
    #[error("{0} is not installed; install poppler-utils and tesseract-ocr")]
    ToolMissing(&'static str),
    /// The PDF has no text and OCR found too little either. Recorded as a
    /// skip.
    #[error("no readable text: {0}")]
    Unreadable(String),
    #[error("could not run {tool}: {source}")]
    Io {
        tool: &'static str,
        #[source]
        source: std::io::Error,
    },
}

/// The text of a report PDF's first [`PAGE_LIMIT`] pages: each page's text
/// layer, or OCR where a page has none.
pub async fn read_report(pdf: Vec<u8>) -> Result<ReportText, ReportTextError> {
    let dir = std::env::temp_dir().join(format!("msingi-report-{}", Uuid::new_v4()));
    let result = read_in(&dir, pdf).await;
    let _ = tokio::fs::remove_dir_all(&dir).await;
    result
}

async fn read_in(dir: &Path, pdf: Vec<u8>) -> Result<ReportText, ReportTextError> {
    let io = |tool| move |source| ReportTextError::Io { tool, source };
    tokio::fs::create_dir_all(dir).await.map_err(io("mkdir"))?;
    let file = dir.join("report.pdf");
    tokio::fs::write(&file, pdf).await.map_err(io("write"))?;

    let pages = page_count(&file).await?;
    let last = pages.min(PAGE_LIMIT);
    if last == 0 {
        return Err(ReportTextError::Unreadable("the PDF has no pages".into()));
    }
    let layer = run(
        "pdftotext",
        Command::new("pdftotext")
            .args(["-f", "1", "-l"])
            .arg(last.to_string())
            .arg(&file)
            .arg("-"),
    )
    .await?;
    let layer = String::from_utf8_lossy(&layer.stdout).into_owned();
    let mut texts = split_pages(&layer, last as usize);

    let mut ocr = false;
    for (index, text) in texts.iter_mut().enumerate() {
        if text.trim().chars().count() >= MIN_PAGE_CHARS {
            continue;
        }
        let page = (index + 1).to_string();
        let image = dir.join(format!("page-{page}"));
        let rendered = run(
            "pdftoppm",
            Command::new("pdftoppm")
                .args(["-r", "200", "-gray", "-png", "-singlefile", "-f"])
                .arg(&page)
                .arg("-l")
                .arg(&page)
                .arg(&file)
                .arg(&image),
        )
        .await?;
        let png = image.with_extension("png");
        if !rendered.status.success() {
            continue;
        }
        let read = run(
            "tesseract",
            Command::new("tesseract").arg(&png).arg("stdout"),
        )
        .await?;
        let _ = tokio::fs::remove_file(&png).await;
        let found = String::from_utf8_lossy(&read.stdout).trim().to_owned();
        if read.status.success() && found.chars().count() > text.trim().chars().count() {
            *text = found;
            ocr = true;
        }
    }

    let text = texts
        .iter()
        .map(|page| page.trim())
        .filter(|page| !page.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    if text.chars().count() < MIN_REPORT_CHARS {
        return Err(ReportTextError::Unreadable(format!(
            "{} characters on {last} page(s)",
            text.chars().count()
        )));
    }
    let (text, cut) = cap_text(text);
    Ok(ReportText {
        text,
        ocr,
        truncated: cut || pages > last,
    })
}

/// `pdftotext` output split into `pages` pages at its form feeds, padded
/// with empty pages if it printed fewer.
fn split_pages(layer: &str, pages: usize) -> Vec<String> {
    let mut texts: Vec<String> = layer
        .split('\u{c}')
        .take(pages)
        .map(str::to_owned)
        .collect();
    texts.resize(pages, String::new());
    texts
}

/// The page count `pdfinfo` reports.
async fn page_count(file: &Path) -> Result<u32, ReportTextError> {
    let output = run("pdfinfo", Command::new("pdfinfo").arg(file)).await?;
    let info = String::from_utf8_lossy(&output.stdout);
    parse_page_count(&info).ok_or_else(|| {
        ReportTextError::Unreadable(format!(
            "pdfinfo could not read the PDF: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    })
}

fn parse_page_count(info: &str) -> Option<u32> {
    info.lines()
        .find_map(|line| line.strip_prefix("Pages:"))
        .and_then(|n| n.trim().parse().ok())
}

async fn run(
    tool: &'static str,
    command: &mut Command,
) -> Result<std::process::Output, ReportTextError> {
    command.kill_on_drop(true).output().await.map_err(|source| {
        if source.kind() == std::io::ErrorKind::NotFound {
            ReportTextError::ToolMissing(tool)
        } else {
            ReportTextError::Io { tool, source }
        }
    })
}

/// `text` cut to [`TEXT_CHAR_LIMIT`] characters, and whether it was cut.
fn cap_text(text: String) -> (String, bool) {
    match text.char_indices().nth(TEXT_CHAR_LIMIT) {
        Some((end, _)) => (text[..end].to_owned(), true),
        None => (text, false),
    }
}

/// The prompt that summarises one report.
pub fn report_prompt(report: &PendingReportSummary, text: &ReportText) -> String {
    let house = report
        .house
        .as_deref()
        .map(|h| format!("House: {h}"))
        .unwrap_or_default();
    let month = report
        .uploaded_month
        .map(|d| format!("Published: {}", d.format("%B %Y")))
        .unwrap_or_default();
    let source = if text.ocr {
        "The text was read from a scanned PDF by OCR, so expect misread words and numbers. Do not repeat a figure that looks misread."
    } else {
        ""
    };
    let truncated = if text.truncated {
        "Only the start of the report is included; the annexes and any later pages are left out."
    } else {
        ""
    };
    render(
        "committee-report",
        &[
            ("title", &report.title),
            ("committee", &report.committee),
            ("house", &house),
            ("month", &month),
            ("bill", &report.bill),
            ("source", source),
            ("truncated", truncated),
            ("text", text.text.trim()),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> PendingReportSummary {
        PendingReportSummary {
            report_id: Uuid::nil(),
            title: "Report on the Public Finance Management (Amendment) Bill, 2019".into(),
            url: "https://www.parliament.go.ke/sites/default/files/report.pdf".into(),
            uploaded_month: NaiveDate::from_ymd_opt(2019, 10, 1),
            committee: "Finance and National Planning".into(),
            house: Some("National Assembly".into()),
            bill: "Public Finance Management (Amendment) Bill, 2019".into(),
        }
    }

    #[test]
    fn a_scanned_report_warns_the_model_about_ocr() {
        let prompt = report_prompt(
            &report(),
            &ReportText {
                text: "CHAIRPERSON'S FOREWORD\nThis report contains...".into(),
                ocr: true,
                truncated: true,
            },
        );
        assert!(prompt.contains("Committee: Finance and National Planning"));
        assert!(prompt.contains("Published: October 2019"));
        assert!(prompt.contains("scanned PDF by OCR"));
        assert!(prompt.contains("Only the start of the report"));
        assert!(prompt.contains("CHAIRPERSON'S FOREWORD"));
    }

    #[test]
    fn a_text_report_leaves_the_notes_out() {
        let mut pending = report();
        pending.house = None;
        pending.uploaded_month = None;
        let prompt = report_prompt(
            &pending,
            &ReportText {
                text: "The Committee recommends that the House approves the Bill.".into(),
                ocr: false,
                truncated: false,
            },
        );
        assert!(!prompt.contains("OCR"));
        assert!(!prompt.contains("Only the start"));
        assert!(!prompt.contains("House:"));
        assert!(!prompt.contains("Published:"));
    }

    #[test]
    fn long_text_is_cut_at_the_limit() {
        let (short, cut) = cap_text("abc".into());
        assert_eq!((short.as_str(), cut), ("abc", false));
        let (long, cut) = cap_text("é".repeat(TEXT_CHAR_LIMIT + 5));
        assert!(cut);
        assert_eq!(long.chars().count(), TEXT_CHAR_LIMIT);
    }

    #[test]
    fn pdftotext_output_is_split_into_pages() {
        // pdftotext ends every page with a form feed, so the last split is
        // empty; a scanned page has no text at all.
        let pages = split_pages("Foreword\u{c}\u{c}Findings\u{c}", 3);
        assert_eq!(pages, vec!["Foreword", "", "Findings"]);
        assert_eq!(split_pages("Only page\u{c}", 2), vec!["Only page", ""]);
    }

    #[test]
    fn page_count_is_read_from_pdfinfo() {
        let info = "Creator:         Canon\nProducer:        \nPages:           118\nEncrypted:       no\n";
        assert_eq!(parse_page_count(info), Some(118));
        assert_eq!(parse_page_count("Syntax Error: no pages"), None);
    }

    /// Runs only where poppler-utils and tesseract are installed, and a
    /// sample scan is at `MSINGI_SAMPLE_REPORT`.
    #[tokio::test]
    #[ignore]
    async fn a_scanned_report_is_read_by_ocr() {
        let Ok(path) = std::env::var("MSINGI_SAMPLE_REPORT") else {
            return;
        };
        let text = read_report(std::fs::read(path).unwrap()).await.unwrap();
        assert!(text.ocr);
        assert!(text.text.len() > 1000, "{}", text.text.len());
    }
}
