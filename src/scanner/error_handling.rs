use crate::workers::PoolError;
use std::path::PathBuf;

#[derive(Debug)]
pub enum ScanError {
    CommandError(String),
    Io(std::io::Error),
    Pdf(String),
    Html(String),
    /// An error while handling one specific file.
    InFile(PathBuf, Box<ScanError>),
    LockPoisoned,
    Panicked(String),
}

impl From<std::io::Error> for ScanError {
    fn from(e: std::io::Error) -> Self {
        ScanError::Io(e)
    }
}
impl From<PoolError> for ScanError {
    fn from(e: PoolError) -> Self {
        match e {
            PoolError::LockPoisoned => ScanError::LockPoisoned,
            PoolError::Panicked(msg) => ScanError::Panicked(msg),
        }
    }
}
impl std::fmt::Display for ScanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ScanError::CommandError(e) => write!(f, "{}", e),
            ScanError::Io(e) => write!(f, "IO error: {}", e),
            ScanError::Pdf(e) => write!(f, "PDF extraction error: {}", e),
            ScanError::Html(e) => write!(f, "HTML extraction error: {}", e),
            ScanError::InFile(p, e) => write!(f, "{}: {}", p.display(), e),
            ScanError::LockPoisoned => write!(f, "lock poisoned"),
            ScanError::Panicked(m) => write!(f, "worker panicked: {}", m),
        }
    }
}
