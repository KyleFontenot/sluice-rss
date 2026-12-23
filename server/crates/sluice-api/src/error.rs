//! API errors. Each API family renders the same error in its own format.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use sluice_sources::rules::RuleError;
use sluice_sources::{FetchError, FullTextError, SaveError, SubscribeError};
use sluice_store::StoreError;

#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }
    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not found")
    }
    pub fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "unauthorized")
    }
    pub fn internal(err: impl std::fmt::Display) -> Self {
        tracing::error!(error = %err, "internal error");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
    }
}

impl From<StoreError> for ApiError {
    fn from(err: StoreError) -> Self {
        match err {
            StoreError::NotFound => Self::not_found(),
            StoreError::Conflict(msg) => Self::new(StatusCode::CONFLICT, msg),
            other => Self::internal(other),
        }
    }
}

impl From<sluice_channels::ChannelError> for ApiError {
    fn from(err: sluice_channels::ChannelError) -> Self {
        use sluice_channels::ChannelError as E;
        match err {
            E::Unrecognized(_) | E::InvalidConfig(_) | E::InvalidUrl(_) | E::PrivateNetwork => {
                Self::bad_request(err.to_string())
            }
            E::NotFound(_) => Self::new(StatusCode::NOT_FOUND, err.to_string()),
            // Understood, but a kind Sluice no longer follows (Reddit).
            E::Unsupported(_) => Self::new(StatusCode::UNPROCESSABLE_ENTITY, err.to_string()),
            // The other side failed or refused: not the caller's fault.
            E::Status { .. } | E::Blocked(_) | E::Network(_) | E::Parse(_) => {
                Self::new(StatusCode::BAD_GATEWAY, err.to_string())
            }
        }
    }
}

impl From<SubscribeError> for ApiError {
    fn from(err: SubscribeError) -> Self {
        match err {
            SubscribeError::Channel(e) => e.into(),
            SubscribeError::AlreadySubscribed(_) => {
                Self::new(StatusCode::CONFLICT, err.to_string())
            }
            SubscribeError::Store(e) => e.into(),
            // Fetch failures and "no feed here" are the caller's input problem.
            other => Self::bad_request(other.to_string()),
        }
    }
}

impl From<FullTextError> for ApiError {
    fn from(err: FullTextError) -> Self {
        match err {
            FullTextError::Store(e) => e.into(),
            FullTextError::Fetch(e @ FetchError::PrivateNetwork) => {
                Self::bad_request(e.to_string())
            }
            FullTextError::Fetch(e) => Self::new(
                StatusCode::BAD_GATEWAY,
                format!("could not fetch the page: {e}"),
            ),
            other => Self::new(StatusCode::UNPROCESSABLE_ENTITY, other.to_string()),
        }
    }
}

impl From<SaveError> for ApiError {
    fn from(err: SaveError) -> Self {
        match err {
            SaveError::Store(e) => e.into(),
            SaveError::Fetch(FetchError::InvalidUrl(u)) => {
                Self::bad_request(format!("invalid URL: {u}"))
            }
            SaveError::Fetch(e @ FetchError::PrivateNetwork) => Self::bad_request(e.to_string()),
            SaveError::Fetch(e) => Self::new(
                StatusCode::BAD_GATEWAY,
                format!("could not fetch the page: {e}"),
            ),
        }
    }
}

impl From<sluice_ai::AiError> for ApiError {
    fn from(err: sluice_ai::AiError) -> Self {
        use sluice_ai::AiError as E;
        match err {
            E::Store(e) => e.into(),
            E::NotConfigured | E::NoModel(_) => Self::new(StatusCode::CONFLICT, err.to_string()),
            E::DailyLimit(_) => Self::new(StatusCode::TOO_MANY_REQUESTS, err.to_string()),
            E::PrivateNetwork => Self::bad_request(err.to_string()),
            other => Self::new(StatusCode::BAD_GATEWAY, other.to_string()),
        }
    }
}

impl From<RuleError> for ApiError {
    fn from(err: RuleError) -> Self {
        Self::bad_request(err.to_string())
    }
}

/// Native API format: `{"error": "..."}`.
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(serde_json::json!({ "error": self.message })),
        )
            .into_response()
    }
}

pub type ApiResult<T> = Result<T, ApiError>;
