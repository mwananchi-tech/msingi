use msingi::mzalendo::MzalendoScraperError;

#[derive(Debug, thiserror::Error)]
pub enum IngestError {
    #[error("Store error: {0}")]
    Store(String),
    #[error("Scraper error: {0}")]
    Scraper(#[from] MzalendoScraperError),
    #[error("Kenya Law scraper error: {0}")]
    KenyaLaw(#[from] msingi::kenya_law::ScraperError),
    #[error("Source error: {0}")]
    Source(#[from] msingi::source::SourceError),
    #[error("Parliament scraper error: {0}")]
    Parliament(#[from] msingi::parliament::ScraperError),
    #[error("Embed error: {0}")]
    Embed(String),
    #[error("Serialization error: {0}")]
    Serialize(#[from] serde_json::Error),
    #[error("Incomplete {operation} ingestion: {details}")]
    Incomplete { operation: String, details: String },
}

impl From<sqlx::Error> for IngestError {
    fn from(e: sqlx::Error) -> Self {
        IngestError::Store(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, IngestError>;
