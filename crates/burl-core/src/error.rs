use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum BurlError {
    #[error("job not found: {0}")]
    JobNotFound(Uuid),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("invalid state transition: {0}")]
    InvalidState(String),

    #[error("invalid request: {0}")]
    InvalidRequest(String),

    #[error("unauthorized: {0}")]
    Unauthorized(String),

    #[error("forbidden: {0}")]
    Forbidden(String),

    #[error("rate limited: {0}")]
    RateLimited(String),

    #[error("runner error: {0}")]
    Runner(String),

    #[error("agent error: {0}")]
    Agent(String),

    #[error("storage error: {0}")]
    Store(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, BurlError>;
