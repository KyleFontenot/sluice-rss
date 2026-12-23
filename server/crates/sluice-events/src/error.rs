//! Errors. Messages are shown to the user as the channel's error, so they
//! name hosts, never whole addresses or tokens.

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum EventError {
    /// The config (or a client's request) is wrong.
    #[error("{0}")]
    Invalid(String),
    /// Nothing there (no such package, a page that's gone).
    #[error("{0}")]
    NotFound(String),
    /// The source failed or answered with something unusable.
    #[error("{0}")]
    Source(String),
    /// The source asks us to slow down.
    #[error("{0} is rate limiting requests; trying again later")]
    RateLimited(String),
    /// The site refused an automated check (a robot check, a bot wall).
    /// Sluice does not try to get around these; it says so and waits.
    #[error("{0}")]
    Blocked(String),
}

impl EventError {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }

    pub fn source(message: impl Into<String>) -> Self {
        Self::Source(message.into())
    }
}
