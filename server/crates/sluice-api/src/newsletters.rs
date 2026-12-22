//! Newsletters by email (`/api/v1/inbound/email`, `/api/v1/newsletters`).
//!
//! A Cloudflare Email Worker (deploy/cloudflare-email-worker) POSTs each
//! raw message to the inbound endpoint with the user's inbound secret; the
//! engine files it under the sender's newsletter channel, or in the notice
//! list when it's a confirmation or sign-in mail.

use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Serialize;
use serde_json::json;
use sluice_core::auth as core_auth;
use sluice_sources::{EmailError, EmailOutcome};
use sluice_store::Notice;

use crate::AppState;
use crate::auth::client_ip;
use crate::error::{ApiError, ApiResult};
use crate::native::{ChannelContext, ChannelJson, NativeUser};

/// Largest message accepted (bytes).
pub const MAX_EMAIL_BYTES: usize = 10 * 1024 * 1024;
/// Emails accepted per user per hour.
const MAX_EMAILS_PER_HOUR: u32 = 300;
/// Notices listed in `GET /newsletters`.
const RECENT_NOTICES: i64 = 20;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/inbound/email", post(inbound_email))
        .route("/newsletters", get(overview))
        .route("/newsletters/secret", post(rotate_secret))
        .route(
            "/newsletters/notices/{id}",
            get(get_notice).delete(delete_notice),
        )
}

fn too_large() -> ApiError {
    ApiError::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        format!("message larger than {} MB", MAX_EMAIL_BYTES / (1024 * 1024)),
    )
}

/// `POST /api/v1/inbound/email`: one raw RFC 822 message
/// (`Content-Type: message/rfc822`), with `Authorization: Bearer <inbound
/// secret>` and optionally `X-Sluice-Recipient: <address it was sent to>`.
async fn inbound_email(State(state): State<AppState>, request: Request) -> ApiResult<Response> {
    let (parts, body) = request.into_parts();
    let client = client_ip(&parts, state.trust_proxy);
    let keys = [format!("inbound-ip:{client}")];
    if state.limiter.blocked(&keys) {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too many failed attempts; try again later",
        ));
    }

    // Authenticate before reading the body.
    let secret = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let user_id = match secret {
        Some(secret) => {
            let hash = core_auth::hash_token(secret);
            match state.store.inbound_user(&hash).await? {
                // The lookup is by hash; the comparison of what was found
                // is constant-time all the same.
                Some((user_id, stored))
                    if core_auth::constant_time_eq(stored.as_bytes(), hash.as_bytes()) =>
                {
                    Some(user_id)
                }
                _ => None,
            }
        }
        None => None,
    };
    let Some(user_id) = user_id else {
        state.limiter.record_failure(&keys);
        tracing::warn!(client, "inbound email with a missing or wrong secret");
        return Err(ApiError::unauthorized());
    };

    if let Some(ct) = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    {
        let mime = ct
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if !matches!(
            mime.as_str(),
            "message/rfc822" | "application/octet-stream" | "text/plain" | ""
        ) {
            return Err(ApiError::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "send the raw message as message/rfc822",
            ));
        }
    }
    let declared = parts
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok());
    if declared.is_some_and(|n| n > MAX_EMAIL_BYTES) {
        return Err(too_large());
    }
    if !state
        .limiter
        .allow_inbound(user_id, MAX_EMAILS_PER_HOUR, Duration::from_secs(3600))
    {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too many emails this hour; try again later",
        ));
    }
    let raw = axum::body::to_bytes(Body::new(body), MAX_EMAIL_BYTES)
        .await
        .map_err(|_| too_large())?;
    if raw.is_empty() {
        return Err(ApiError::bad_request("empty message"));
    }

    let recipient = parts
        .headers
        .get("x-sluice-recipient")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|r| !r.is_empty() && r.len() <= 320);
    let outcome = match state.engine.ingest_email(user_id, &raw).await {
        Ok(outcome) => outcome,
        Err(EmailError::NotAnEmail) => {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "not an email message",
            ));
        }
        Err(EmailError::Store(e)) => return Err(e.into()),
    };
    state.store.record_inbound(user_id, recipient).await?;

    let (status, body) = match outcome {
        EmailOutcome::Stored {
            channel_id,
            entry_id,
            new_channel,
        } => (
            StatusCode::CREATED,
            json!({"status": "stored", "channel_id": channel_id, "entry_id": entry_id,
                   "new_channel": new_channel}),
        ),
        EmailOutcome::Duplicate {
            channel_id,
            entry_id,
        } => (
            StatusCode::OK,
            json!({"status": "duplicate", "channel_id": channel_id, "entry_id": entry_id}),
        ),
        EmailOutcome::Notice { notice_id } => (
            StatusCode::OK,
            json!({"status": "notice", "notice_id": notice_id}),
        ),
        EmailOutcome::Ignored { channel_id } => (
            StatusCode::OK,
            json!({"status": "ignored", "channel_id": channel_id}),
        ),
    };
    Ok((status, Json(body)).into_response())
}

#[derive(Serialize)]
struct NoticeSummary {
    id: i64,
    kind: String,
    subject: String,
    from_name: Option<String>,
    from_address: Option<String>,
    received_at: String,
}

impl From<Notice> for NoticeSummary {
    fn from(n: Notice) -> Self {
        Self {
            id: n.id,
            kind: n.kind,
            subject: n.subject,
            from_name: n.from_name,
            from_address: n.from_address,
            received_at: n.received_at,
        }
    }
}

#[derive(Serialize)]
struct Overview {
    /// An inbound secret exists.
    configured: bool,
    /// The address mail was last sent to, else a suggestion
    /// (`news+<username>@<your domain>`).
    address_hint: String,
    /// The endpoint the worker posts to, when Sluice knows its public URL.
    inbound_url: Option<String>,
    secret_created_at: Option<String>,
    last_received_at: Option<String>,
    channels: Vec<ChannelJson>,
    recent_notices: Vec<NoticeSummary>,
}

/// `GET /api/v1/newsletters`
async fn overview(State(state): State<AppState>, user: NativeUser) -> ApiResult<Json<Overview>> {
    let uid = user.id();
    let settings = state.store.inbound_settings(uid).await?;
    let ctx = ChannelContext::load(&state, uid).await?;
    let channels = state
        .store
        .newsletter_channels(uid)
        .await?
        .iter()
        .map(|c| ctx.json(c))
        .collect();
    let recent_notices = state
        .store
        .notices(uid, RECENT_NOTICES)
        .await?
        .into_iter()
        .map(NoticeSummary::from)
        .collect();
    let tag: String = user
        .username()
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();
    let address_hint = settings
        .as_ref()
        .and_then(|s| s.last_recipient.clone())
        .unwrap_or_else(|| format!("news+{tag}@your-domain"));
    Ok(Json(Overview {
        configured: settings.is_some(),
        address_hint,
        inbound_url: state
            .base_url
            .as_ref()
            .map(|b| format!("{b}/api/v1/inbound/email")),
        secret_created_at: settings.as_ref().map(|s| s.created_at.clone()),
        last_received_at: settings.and_then(|s| s.last_received_at),
        channels,
        recent_notices,
    }))
}

/// `POST /api/v1/newsletters/secret`: creates or replaces the inbound
/// secret. The plaintext is in this answer only.
async fn rotate_secret(
    State(state): State<AppState>,
    user: NativeUser,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    let secret = core_auth::new_inbound_secret().map_err(ApiError::internal)?;
    state
        .store
        .set_inbound_secret(user.id(), &secret.hash)
        .await?;
    tracing::info!(user_id = user.id(), "newsletter inbound secret set");
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "secret": secret.plaintext,
            "inbound_url": state.base_url.as_ref().map(|b| format!("{b}/api/v1/inbound/email")),
        })),
    ))
}

/// `GET /api/v1/newsletters/notices/{id}`: one notice with its content.
async fn get_notice(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Notice>> {
    Ok(Json(state.store.notice(user.id(), id).await?))
}

async fn delete_notice(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    state.store.delete_notice(user.id(), id).await?;
    Ok(StatusCode::NO_CONTENT)
}
