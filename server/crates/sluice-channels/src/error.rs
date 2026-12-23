//! Errors.

#[derive(Debug, thiserror::Error)]
pub enum ChannelError {
    #[error("could not recognise {0:?} as a channel")]
    Unrecognized(String),
    #[error("invalid channel config: {0}")]
    InvalidConfig(String),
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    #[error("HTTP {status} from {url}")]
    Status { status: u16, url: String },
    /// The service refused an anonymous client (Reddit's network block,
    /// rate limiting, a login wall).
    #[error("{0}")]
    Blocked(String),
    #[error("network error: {0}")]
    Network(String),
    /// The address is, or leads to, a private or local address, which the
    /// guard refuses (see `sluice-net`).
    #[error("{}", sluice_net::BLOCKED_MESSAGE)]
    PrivateNetwork,
    #[error("could not parse response: {0}")]
    Parse(String),
    #[error("not found: {0}")]
    NotFound(String),
    /// A kind Sluice recognises but no longer follows (Reddit); the message
    /// says why and what to try instead.
    #[error("{0}")]
    Unsupported(String),
}

impl ChannelError {
    /// True for errors that mean "try another way" rather than "this is wrong":
    /// blocked, rate-limited, unauthorised.
    pub fn is_blocked(&self) -> bool {
        match self {
            Self::Blocked(_) => true,
            Self::Status { status, .. } => matches!(status, 401 | 403 | 422 | 429),
            _ => false,
        }
    }
}
