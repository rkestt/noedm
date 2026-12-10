//! Error taxonomy shared by every module.

#[derive(Debug, thiserror::Error)]
pub enum EdmError {
    #[error("engine error: {0}")]
    Engine(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("other: {0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, EdmError>;
