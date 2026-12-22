//! Google Reader-compatible API.
use crate::AppState;
use axum::Router;
pub fn router() -> Router<AppState> {
    Router::new()
}
