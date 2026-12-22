//! HTTP surface of Sluice.
//!
//! Three API families will hang off this router, all thin layers over the same
//! core: the native API (`/api/v1`), a Miniflux-compatible API (`/v1`) and a
//! Google Reader-compatible API (`/accounts/ClientLogin`, `/reader/api/0`).
//! Phase 0 only serves the health check.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use sluice_store::Store;
use tower_http::trace::TraceLayer;

#[derive(Clone)]
pub struct AppState {
    pub store: Store,
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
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
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use tower::ServiceExt;

    #[tokio::test]
    async fn healthz_reports_ok() {
        let store = Store::open_in_memory().await.unwrap();
        let app = router(AppState { store });

        let res = app
            .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(res.into_body(), 1024).await.unwrap()).unwrap();
        assert_eq!(body["status"], "ok");
        assert_eq!(body["version"], sluice_core::VERSION);
    }

    #[tokio::test]
    async fn unknown_routes_are_404() {
        let store = Store::open_in_memory().await.unwrap();
        let res = router(AppState { store })
            .oneshot(Request::get("/v1/me").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }
}
