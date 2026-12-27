use thiserror::Error;

pub type CoreResult<T> = Result<T, CoreError>;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("invalid URL: {0}")]
    InvalidUrl(String),

    #[error("HTTP error: {}", format_reqwest_error(.0))]
    Http(#[from] reqwest::Error),

    #[error("HTTP status {status} from {url}")]
    HttpStatus { status: u16, url: String },

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("storage error: {0}")]
    Storage(String),

    #[error("task not found: {0}")]
    TaskNotFound(String),

    #[error("invalid task state: {0}")]
    InvalidState(String),

    #[error("remote file changed since download started")]
    RemoteFileChanged,

    #[error("insufficient disk space on {path}: required {required} B, available {available} B")]
    InsufficientDiskSpace {
        required: u64,
        available: u64,
        path: String,
    },

    #[error("{algo} checksum mismatch: expected {expected}, got {actual}")]
    ChecksumMismatch {
        algo: String,
        expected: String,
        actual: String,
    },

    #[error("task cancelled")]
    Cancelled,

    #[error("{0}")]
    Other(String),
}

fn format_reqwest_error(err: &reqwest::Error) -> String {
    use std::error::Error;
    let mut msg = err.to_string();
    let mut src = err.source();
    while let Some(cause) = src {
        msg.push_str(": ");
        msg.push_str(&cause.to_string());
        src = cause.source();
    }
    msg
}
