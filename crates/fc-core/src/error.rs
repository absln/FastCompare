use std::path::PathBuf;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("content looks binary, cannot treat as text: {0}")]
    Binary(PathBuf),

    #[error("file is too large for the in-memory line index: {0}")]
    TooLarge(PathBuf),
}

pub type Result<T> = std::result::Result<T, Error>;
