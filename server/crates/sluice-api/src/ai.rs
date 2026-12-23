//! Native API for AI features: settings, connection test, usage, entry
//! summaries and feedback. Digests are in `digests_api`.

use axum::extract::{Path, Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use sluice_store::{AiSettings, THINKING_MODES, TRIAGE_MODES};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::native::{EntryJson, NativeUser, double_option, entries_json};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/ai/settings", get(get_settings).put(put_settings))
        .route("/ai/test", post(test))
        .route("/ai/usage", get(usage))
        .route("/entries/{id}/summary", post(summarize))
        .route("/entries/{id}/feedback", post(feedback))
}

// ---- settings ----------------------------------------------------------------

async fn settings_json(state: &AppState, user_id: i64) -> ApiResult<Value> {
    let r = state.ai.resolve(user_id).await?;
    let s = &r.settings;
    let defaults = state.ai.defaults();
    Ok(json!({
        "settings": {
            "base_url": s.base_url,
            "api_key_set": s.api_key.as_deref().is_some_and(|k| !k.is_empty()),
            "triage_model": s.triage_model,
            "summary_model": s.summary_model,
            "digest_model": s.digest_model,
            "triage_mode": s.triage_mode,
            "hide_confidence": s.hide_confidence,
            "auto_summary_words": s.auto_summary_words,
            "daily_call_limit": s.daily_call_limit,
            "thinking": s.thinking,
        },
        "effective": {
            "configured": r.endpoint.is_some(),
            "base_url": r.endpoint.as_ref().map(|e| e.base_url.clone()),
            "triage_model": r.triage_model,
            "summary_model": r.summary_model,
            "digest_model": r.digest_model,
            // Whether calls ask the server not to think (`auto` does unless
            // the endpoint is a hosted API that rejects the field).
            "thinking": r.endpoint.as_ref().map(|e| match e.thinking {
                sluice_ai::Thinking::On => "on",
                sluice_ai::Thinking::Off => "off",
                sluice_ai::Thinking::Auto if sluice_ai::client::is_hosted(&e.base_url) => "default",
                sluice_ai::Thinking::Auto => "off",
            }),
        },
        "server_default": {
            "base_url": defaults.base_url,
            "model": defaults.model,
        },
        "calls_today": state.store.ai_calls_today(user_id).await?,
    }))
}

async fn get_settings(State(state): State<AppState>, user: NativeUser) -> ApiResult<Json<Value>> {
    Ok(Json(settings_json(&state, user.id()).await?))
}

/// Absent fields keep their value; `null` clears a text field (falling
/// back to the server default).
#[derive(Deserialize)]
struct SettingsBody {
    #[serde(default, deserialize_with = "double_option")]
    base_url: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    api_key: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    triage_model: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    summary_model: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    digest_model: Option<Option<String>>,
    triage_mode: Option<String>,
    hide_confidence: Option<f64>,
    auto_summary_words: Option<i64>,
    daily_call_limit: Option<i64>,
    thinking: Option<String>,
}

fn set_text(field: &mut Option<String>, value: Option<Option<String>>) {
    if let Some(v) = value {
        *field = v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    }
}

async fn put_settings(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<SettingsBody>,
) -> ApiResult<Json<Value>> {
    let mut s: AiSettings = state.store.ai_settings(user.id()).await?;
    if let Some(Some(url)) = &body.base_url {
        let url = url.trim();
        if !url.is_empty() && !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err(ApiError::bad_request(
                "base_url must start with http:// or https://",
            ));
        }
    }
    set_text(&mut s.base_url, body.base_url);
    if let Some(url) = &mut s.base_url {
        *url = url.trim_end_matches('/').to_owned();
    }
    set_text(&mut s.api_key, body.api_key);
    set_text(&mut s.triage_model, body.triage_model);
    set_text(&mut s.summary_model, body.summary_model);
    set_text(&mut s.digest_model, body.digest_model);
    if let Some(mode) = body.triage_mode {
        if !TRIAGE_MODES.contains(&mode.as_str()) {
            return Err(ApiError::bad_request(
                "triage_mode must be off, flag or hide",
            ));
        }
        s.triage_mode = mode;
    }
    if let Some(mode) = body.thinking {
        if !THINKING_MODES.contains(&mode.as_str()) {
            return Err(ApiError::bad_request("thinking must be auto, off or on"));
        }
        s.thinking = mode;
    }
    if let Some(v) = body.hide_confidence {
        s.hide_confidence = v;
    }
    if let Some(v) = body.auto_summary_words {
        s.auto_summary_words = v;
    }
    if let Some(v) = body.daily_call_limit {
        s.daily_call_limit = v;
    }
    state
        .store
        .set_ai_settings(user.id(), &s)
        .await
        .map_err(|e| match e {
            sluice_store::StoreError::Conflict(m) => ApiError::bad_request(m),
            other => other.into(),
        })?;
    state.ai.wake();
    Ok(Json(settings_json(&state, user.id()).await?))
}

async fn test(State(state): State<AppState>, user: NativeUser) -> ApiResult<Json<Value>> {
    let report = state.ai.test(user.id()).await?;
    Ok(Json(serde_json::to_value(report).unwrap_or_default()))
}

#[derive(Deserialize)]
struct UsageQuery {
    days: Option<i64>,
}

async fn usage(
    State(state): State<AppState>,
    user: NativeUser,
    Query(q): Query<UsageQuery>,
) -> ApiResult<Json<Value>> {
    let days = q.days.unwrap_or(30).clamp(1, 366);
    let list = state.store.ai_usage(user.id(), days).await?;
    Ok(Json(json!({ "days": list })))
}

// ---- entries -------------------------------------------------------------------

/// Summarises an entry now (can take a while on a local model).
async fn summarize(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<EntryJson>> {
    let entry = state.ai.summarize(user.id(), id).await?;
    let mut list = entries_json(&state, std::slice::from_ref(&entry)).await?;
    Ok(Json(list.remove(0)))
}

#[derive(Deserialize)]
struct FeedbackBody {
    verdict: String,
}

/// The user's own verdict on an entry. It overrides the AI's and is shown
/// to the model as an example for that feed from then on.
async fn feedback(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
    Json(body): Json<FeedbackBody>,
) -> ApiResult<Json<EntryJson>> {
    let entry = state.store.entry(user.id(), id).await?;
    let verdict = body.verdict.trim();
    state
        .store
        .add_feedback(user.id(), &entry, verdict)
        .await
        .map_err(|e| match e {
            sluice_store::StoreError::Conflict(m) => ApiError::bad_request(m),
            other => other.into(),
        })?;
    state
        .store
        .set_ai_verdict(id, verdict, 1.0, "Your verdict", None)
        .await?;
    let entry = state.store.entry(user.id(), id).await?;
    let mut list = entries_json(&state, std::slice::from_ref(&entry)).await?;
    Ok(Json(list.remove(0)))
}
