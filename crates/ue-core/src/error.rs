use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("validation failed: {0}")]
    Validation(String),
    #[error("unsupported format: {0}")]
    Unsupported(String),
    #[error("integrity failure: {0}")]
    Integrity(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("capacity exhausted: {0}")]
    Capacity(String),
    #[error("serialization failed: {0}")]
    Json(#[from] serde_json::Error),
    #[error("internal error: {0}")]
    Internal(String),
}

impl CoreError {
    pub fn validation(message: impl Into<String>) -> Self {
        Self::Validation(message.into())
    }
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::Unsupported(message.into())
    }
    pub fn integrity(message: impl Into<String>) -> Self {
        Self::Integrity(message.into())
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::NotFound(message.into())
    }
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::Conflict(message.into())
    }
    pub fn capacity(message: impl Into<String>) -> Self {
        Self::Capacity(message.into())
    }
}

pub type CoreResult<T> = Result<T, CoreError>;
