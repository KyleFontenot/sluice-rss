//! Errors. Messages are shown to the user as the channel's error, so they
//! never carry a request's address (a calendar's address is a secret).

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum CardError {
    /// The config (or a client's request) is wrong.
    #[error("{0}")]
    Invalid(String),
    /// Nothing matched (an unknown symbol, no such team).
    #[error("{0}")]
    NotFound(String),
    /// The source failed or answered with something unusable.
    #[error("{0}")]
    Source(String),
    /// The source asks us to slow down.
    #[error("{0} is rate limiting requests; trying again later")]
    RateLimited(String),
}

impl CardError {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }

    pub fn source(message: impl Into<String>) -> Self {
        Self::Source(message.into())
    }
}
