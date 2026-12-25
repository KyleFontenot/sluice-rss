//! HTTP surface of Sluice.
//!
//! Three API families share one store and engine:
//! - native API at `/api/v1` (for Tailrace),
//! - Miniflux-compatible API at `/v1`,
//! - Google Reader-compatible API at `/accounts/ClientLogin` and `/reader/api/0`.
//!
//! Optionally a static web app is served at `/` (see [`with_web_app`]).

mod ai;
mod auth;
mod brokers_api;
mod cards;
mod channels_api;
mod content;
mod curation;
mod digests_api;
mod discover_api;
mod error;
mod events;
mod greader;
mod miniflux;
mod native;
mod newsletters;
mod params;
mod stream;
mod web;
mod worldnews;

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use sluice_ai::Ai;
use sluice_sources::Engine;
use sluice_store::Store;
use tower_http::trace::TraceLayer;

pub use auth::LoginLimiter;
pub use web::with_web_app;

#[derive(Clone)]
pub struct AppState {
    pub store: Store,
    pub engine: Arc<Engine>,
    pub ai: Arc<Ai>,
    pub limiter: Arc<LoginLimiter>,
    /// Trust `CF-Connecting-IP` / `X-Forwarded-For` for client addresses.
    pub trust_proxy: bool,
    /// Public base URL without a trailing slash (`SLUICE_BASE_URL`), for
    /// absolute links in API answers.
    pub base_url: Option<String>,
}

impl AppState {
    pub fn new(engine: Arc<Engine>, ai: Arc<Ai>, trust_proxy: bool) -> Self {
        Self {
            store: engine.store().clone(),
            engine,
            ai,
            limiter: Arc::new(LoginLimiter::default()),
            trust_proxy,
            base_url: None,
        }
    }

    /// Sets the public base URL used for absolute links.
    #[must_use]
    pub fn with_base_url(mut self, base_url: Option<String>) -> Self {
        self.base_url = base_url.map(|u| u.trim_end_matches('/').to_owned());
        self
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        // Apps in web views probe this before signing in, cross-origin.
        .route(
            "/healthz",
            get(healthz).layer(axum::middleware::from_fn(miniflux::cors)),
        )
        // Miniflux serves its health check here; some clients probe it.
        .route("/healthcheck", get(|| async { "OK" }))
        .nest("/api/v1", native::router())
        .nest("/v1", miniflux::router())
        .merge(greader::router())
        .layer(TraceLayer::new_for_http().make_span_with(request_span))
        .with_state(state)
}

/// The span for a request, as tower-http's default but without a webhook
/// address's token (it is the hook's only credential).
fn request_span(request: &axum::http::Request<axum::body::Body>) -> tracing::Span {
    let path = request.uri().path();
    if path.starts_with("/api/v1/hooks/") {
        tracing::debug_span!("request", method = %request.method(), uri = "/api/v1/hooks/…", version = ?request.version())
    } else {
        tracing::debug_span!("request", method = %request.method(), uri = %request.uri(), version = ?request.version())
    }
}

#[derive(Serialize)]
struct Health {
    status: &'static str,
    version: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// Unauthenticated liveness and readiness check. Reports only whether the
/// database answers, never anything about its contents.
async fn healthz(State(state): State<AppState>) -> Response {
    match state.store.ping().await {
        Ok(()) => Json(Health {
            status: "ok",
            version: sluice_core::VERSION,
            error: None,
        })
        .into_response(),
        Err(err) => {
            tracing::error!(%err, "health check failed");
            let body = Health {
                status: "error",
                version: sluice_core::VERSION,
                error: Some("database unavailable".into()),
            };
            (StatusCode::SERVICE_UNAVAILABLE, Json(body)).into_response()
        }
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_brokers;
#[cfg(test)]
mod tests_cards;
#[cfg(test)]
mod tests_channels;
#[cfg(test)]
mod tests_content;
#[cfg(test)]
mod tests_digests;
#[cfg(test)]
mod tests_discover;
#[cfg(test)]
mod tests_events;
#[cfg(test)]
mod tests_newsletters;
#[cfg(test)]
mod tests_social;
#[cfg(test)]
mod tests_ssrf;
#[cfg(test)]
mod tests_thin;
#[cfg(test)]
mod tests_videos;
#[cfg(test)]
mod tests_worldnews;
