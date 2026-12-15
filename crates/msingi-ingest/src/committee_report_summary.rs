//! Reading a committee report's text and building the prompt that
//! summarises it (#223).
//!
//! Committee reports are mostly scans: in a sample of twenty reports about
//! bills, nineteen had no text layer. A report's text layer is read when it
//! has one; otherwise its first [`OCR_PAGE_LIMIT`] pages are rendered with
//! `pdftoppm` and read with `tesseract`. Both come from poppler-utils and
//! tesseract-ocr, which the enrich job installs.
//!
//! The page cap keeps one report to a few minutes. A report's body (the
//! foreword, the submissions, the findings and the recommendations) comes
//! first; the annexes after it are minutes, adoption lists and memoranda.

use std::path::{Path, PathBuf};

use chrono::NaiveDate;
use tokio::process::Command;
use uuid::Uuid;

use crate::prompt::render;

/// The most pages read by OCR from one report.
pub const OCR_PAGE_LIMIT: u32 = 80;
/// The most characters of a report sent to the model. About 80 scanned
/// pages; a text layer longer than this is cut, and the prompt says so.
pub const TEXT_CHAR_LIMIT: usize = 300_000;
/// Fewer characters than this per page read means the OCR found no text.
const MIN_CHARS_PER_PAGE: usize = 200;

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
    /// Whether the text came from OCR rather than the PDF's own text layer.
    pub ocr: bool,
    /// Whether pages or characters were left out.
    pub truncated: bool,
}

/// Why a report's text could not be read.
#[derive(Debug, thiserror::Error)]
pub enum ReportTextError {
    /// `pdftoppm`, `pdfinfo` or `tesseract` is not installed. The run fails:
    /// every report would be skipped otherwise.
    #[error("{0} is not installed; install poppler-utils and tesseract-ocr")]
    ToolMissing(&'static str),
    /// The PDF has no text and OCR found none either. Recorded as a skip.
    #[error("no readable text: {0}")]
    Unreadable(String),
    #[error("could not run {tool}: {source}")]
    Io {
        tool: &'static str,
        #[source]
        source: std::io::Error,
    },
}

/// The text of a report PDF: its text layer, or OCR of its first pages.
pub async fn read_report(pdf: Vec<u8>) -> Result<ReportText, ReportTextError> {
    match msingi::hansard_pdf::extract_text(pdf.clone()).await {
        Ok(text) => {
            let (text, cut) = cap_text(text);
            Ok(ReportText {
                text,
                ocr: false,
                truncated: cut,
            })
        }
        Err(_) => ocr(pdf).await,
    }
}

/// Render the first pages of `pdf` and read them with tesseract.
async fn ocr(pdf: Vec<u8>) -> Result<ReportText, ReportTextError> {
    let dir = std::env::temp_dir().join(format!("msingi-report-{}", Uuid::new_v4()));
    let result = ocr_in(&dir, pdf).await;
    let _ = tokio::fs::remove_dir_all(&dir).await;
    result
}

async fn ocr_in(dir: &Path, pdf: Vec<u8>) -> Result<ReportText, ReportTextError> {
    let io = |tool| move |source| ReportTextError::Io { tool, source };
    tokio::fs::create_dir_all(dir).await.map_err(io("mkdir"))?;
    let file = dir.join("report.pdf");
    tokio::fs::write(&file, pdf).await.map_err(io("write"))?;

    let pages = page_count(&file).await?;
    let last = pages.min(OCR_PAGE_LIMIT);
    if last == 0 {
        return Err(ReportTextError::Unreadable("the PDF has no pages".into()));
    }
    let status = run(
        "pdftoppm",
        Command::new("pdftoppm")
            .args(["-r", "200", "-gray", "-png", "-f", "1", "-l"])
            .arg(last.to_string())
            .arg(&file)
            .arg(dir.join("page")),
    )
    .await?;
    if !status.status.success() {
        return Err(ReportTextError::Unreadable(format!(
            "pdftoppm failed: {}",
            String::from_utf8_lossy(&status.stderr).trim()
        )));
    }

    let mut images: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(io("read_dir"))?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "png"))
        .collect();
    // pdftoppm pads page numbers to one width, so names sort in page order.
    images.sort();

    let mut text = String::new();
    for image in &images {
        let output = run(
            "tesseract",
            Command::new("tesseract").arg(image).arg("stdout"),
        )
        .await?;
        if output.status.success() {
            text.push_str(String::from_utf8_lossy(&output.stdout).trim());
            text.push_str("\n\n");
        }
        let _ = tokio::fs::remove_file(image).await;
    }
    if text.trim().len() < MIN_CHARS_PER_PAGE * images.len().max(1) / 4 {
        return Err(ReportTextError::Unreadable(format!(
            "OCR found {} characters on {} page(s)",
            text.trim().len(),
            images.len()
        )));
    }
    let (text, cut) = cap_text(text);
    Ok(ReportText {
        text,
        ocr: true,
        truncated: cut || pages > last,
    })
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
