//! Native API for digest mode and the AI channels (briefing, catch-up):
//! the `digest` part of channel objects and of `PATCH /channels/{id}`,
//! creating and configuring AI channels, running a digest now, a Feed's
//! catch-up, and the deprecated `/digests` routes.

use std::collections::{HashMap, HashSet};

use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use sluice_ai::{BriefingConfig, Catchup, CatchupConfig};
use sluice_store::{
    BRIEFING_TYPE, CATCHUP_TYPE, CATCHUP_URL, Channel, ChannelDigest, DIGEST_KIND, Digest,
    DigestInput, DigestPatch, DigestSchedule, MembershipUpdate, MigratedTo, REGULAR_KIND,
    StoreError, briefing_url,
};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::native::{NativeUser, channel_json, entries_json};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/channels/{id}/digest/run", post(run_now))
        .route("/feeds/{id}/catchup", get(get_catchup).post(post_catchup))
        .route("/entries/{id}/mark-covered-read", post(mark_covered_read))
        .route("/digests", get(list_legacy).post(create_legacy))
        .route(
            "/digests/{id}",
            get(get_legacy).patch(update_legacy).delete(delete_legacy),
        )
        .route("/digests/{id}/run", post(run_legacy))
}

fn bad_request(e: StoreError) -> ApiError {
    match e {
        StoreError::Conflict(m) => ApiError::bad_request(m),
        other => other.into(),
    }
}

// ---- channel objects -----------------------------------------------------------

/// What rendering channels' `digest` needs.
pub(crate) struct DigestContext {
    digests: HashMap<i64, ChannelDigest>,
    pending: HashMap<i64, i64>,
    running: HashSet<i64>,
}

impl DigestContext {
    pub(crate) async fn load(state: &AppState, user_id: i64) -> ApiResult<Self> {
        let digests = state.store.channel_digests(user_id).await?;
        let running = digests
            .keys()
            .copied()
            .filter(|id| state.ai.is_running(*id))
            .collect();
        Ok(Self {
            pending: state.store.pending_digest_counts(user_id).await?,
            digests,
            running,
        })
    }

    /// A channel's `digest`: `null` when it never had digest mode.
    pub(crate) fn json(&self, channel_id: i64) -> Option<Value> {
        let d = self.digests.get(&channel_id)?;
        Some(json!({
            "enabled": d.enabled,
            "schedule": d.schedule(),
            "max_posts_per_digest": d.max_posts,
            "covers_from": d.covers_from,
            "next_run_at": d.next_run_at,
            "last_run_at": d.last_run_at,
            "last_error": d.last_error,
            "last_entry_id": d.last_entry_id,
            "pending": if d.enabled { self.pending.get(&channel_id).copied().unwrap_or(0) } else { 0 },
            "running": self.running.contains(&channel_id),
            "fallback": d.fallback(),
        }))
    }
}

/// An entry's `digest`, from its stored metadata.
pub(crate) fn entry_digest(meta: Option<&str>) -> Option<Value> {
    meta.and_then(|m| serde_json::from_str(m).ok())
}

/// `PATCH /channels/{id} {digest}`: `null` or `{"enabled": false}` turns
/// digest mode off; anything else is merged into the settings. Turning it
/// on without an AI endpoint works but records the error (fallback).
pub(crate) async fn patch_digest(
    state: &AppState,
    user_id: i64,
    channel: &Channel,
    value: Value,
) -> ApiResult<()> {
    if channel.kind != REGULAR_KIND {
        return Err(ApiError::bad_request(
            "only regular channels have digest mode",
        ));
    }
    if value.is_null() {
        return Ok(state
            .store
            .disable_channel_digest(user_id, channel.id)
            .await?);
    }
    let patch: DigestPatch = serde_json::from_value(value)
        .map_err(|e| ApiError::bad_request(format!("invalid digest settings: {e}")))?;
    let current = state.store.channel_digest(channel.id).await?;
    let turning_on = patch.enabled != Some(false)
        && current
            .as_ref()
            .is_none_or(|c| !c.enabled || c.last_error.is_some());
    let error = if turning_on && state.ai.resolve(user_id).await?.endpoint.is_none() {
        Some(sluice_ai::AiError::NotConfigured.to_string())
    } else {
        current
            .as_ref()
            .filter(|_| !turning_on)
            .and_then(|c| c.last_error.clone())
    };
    state
        .store
        .set_channel_digest(user_id, channel, &patch, error.as_deref())
        .await
        .map_err(bad_request)?;
    state.ai.wake();
    Ok(())
}

// ---- AI channels -------------------------------------------------------------------

/// The AI channel a `POST /channels {spec}` asks for, if it is one:
/// `{"kind": "briefing", "config": {...}}` or
/// `{"config": {"kind": "briefing", "config": {...}}}`.
pub(crate) fn ai_spec(spec: &Value) -> Option<(String, Value)> {
    let (kind, config) = match spec.get("kind").and_then(Value::as_str) {
        Some(kind) => (kind, spec.get("config")),
        None => {
            let inner = spec.get("config")?;
            (
                inner.get("kind").and_then(Value::as_str)?,
                inner.get("config"),
            )
        }
    };
    (kind == BRIEFING_TYPE || kind == CATCHUP_TYPE).then(|| {
        (
            kind.to_owned(),
            config
                .cloned()
                .filter(|c| !c.is_null())
                .unwrap_or(json!({})),
        )
    })
}

fn parse_briefing(config: Value) -> ApiResult<BriefingConfig> {
    let c: BriefingConfig = serde_json::from_value(config)
        .map_err(|e| ApiError::bad_request(format!("invalid briefing config: {e}")))?;
    c.validate().map_err(ApiError::bad_request)?;
    Ok(c)
}

fn parse_catchup(config: Value) -> ApiResult<CatchupConfig> {
    let c: CatchupConfig = serde_json::from_value(config)
        .map_err(|e| ApiError::bad_request(format!("invalid catch-up config: {e}")))?;
    c.validate().map_err(ApiError::bad_request)?;
    Ok(c)
}

/// Creates a briefing or catch-up channel, in the given Feeds.
pub(crate) async fn create_ai_channel(
    state: &AppState,
    user_id: i64,
    kind: &str,
    config: Value,
    feed_ids: &[i64],
    weight: Option<f64>,
    title: Option<&str>,
) -> ApiResult<Channel> {
    for feed_id in feed_ids {
        state.store.feed(user_id, *feed_id).await?;
    }
    let title = title.map(str::trim).filter(|t| !t.is_empty());
    let channel = if kind == BRIEFING_TYPE {
        let c = parse_briefing(config)?;
        let default_title = match c.feed_id {
            Some(id) => format!(
                "Morning briefing: {}",
                state.store.feed(user_id, id).await?.title
            ),
            None => "Morning briefing".to_owned(),
        };
        let channel = state
            .store
            .create_ai_channel(
                user_id,
                &briefing_url(c.feed_id),
                title.unwrap_or(&default_title),
                BRIEFING_TYPE,
                &serde_json::to_value(&c).unwrap_or_default(),
            )
            .await?;
        state
            .store
            .set_briefing_schedule(user_id, &channel, c.hour, c.utc_offset_minutes, true)
            .await?;
        channel
    } else {
        let c = parse_catchup(config)?;
        state
            .store
            .create_ai_channel(
                user_id,
                CATCHUP_URL,
                title.unwrap_or("What I missed"),
                CATCHUP_TYPE,
                &serde_json::to_value(&c).unwrap_or_default(),
            )
            .await?
    };
    for feed_id in feed_ids {
        state
            .store
            .set_membership(
                user_id,
                *feed_id,
                channel.id,
                MembershipUpdate {
                    weight,
                    ..MembershipUpdate::default()
                },
            )
            .await?;
    }
    Ok(state.store.channel(user_id, channel.id).await?)
}

/// `PATCH /channels/{id} {config}` for an AI channel, with the changes
/// already merged into its config: validated, and for a briefing its
/// schedule follows.
pub(crate) async fn set_ai_config(
    state: &AppState,
    user_id: i64,
    channel: &Channel,
    merged: Value,
) -> ApiResult<()> {
    if channel.channel_type == BRIEFING_TYPE {
        let c = parse_briefing(merged)?;
        if let Some(feed_id) = c.feed_id {
            state.store.feed(user_id, feed_id).await?;
        }
        let channel = state
            .store
            .set_ai_channel_config(
                user_id,
                channel.id,
                &briefing_url(c.feed_id),
                &serde_json::to_value(&c).unwrap_or_default(),
            )
            .await?;
        let enabled = state
            .store
            .channel_digest(channel.id)
            .await?
            .is_none_or(|d| d.enabled);
        state
            .store
            .set_briefing_schedule(user_id, &channel, c.hour, c.utc_offset_minutes, enabled)
            .await?;
    } else {
        let c = parse_catchup(merged)?;
        state
            .store
            .set_ai_channel_config(
                user_id,
                channel.id,
                &channel.feed_url,
                &serde_json::to_value(&c).unwrap_or_default(),
            )
            .await?;
    }
    Ok(())
}

pub(crate) fn is_ai_channel(c: &Channel) -> bool {
    c.kind == DIGEST_KIND && (c.channel_type == BRIEFING_TYPE || c.channel_type == CATCHUP_TYPE)
}

// ---- routes ------------------------------------------------------------------------

/// Makes a digest (or a briefing) now, in the background.
async fn run_now(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let uid = user.id();
    let channel = state.store.channel(uid, id).await?;
    if channel.channel_type == CATCHUP_TYPE {
        return Err(ApiError::bad_request(
            "a catch-up is written per Feed: POST /feeds/{id}/catchup",
        ));
    }
    let digest = state.store.channel_digest(id).await?;
    let briefing = channel.channel_type == BRIEFING_TYPE;
    if !briefing && digest.as_ref().is_none_or(|d| !d.enabled) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "digest mode is off for this channel",
        ));
    }
    if state.ai.resolve(uid).await?.endpoint.is_none() {
        return Err(sluice_ai::AiError::NotConfigured.into());
    }
    let pending = match &digest {
        Some(d) if !briefing => state
            .store
            .pending_digest_posts(id, &d.covers_from, 5_000)
            .await?
            .len(),
        _ => 0,
    };
    let started = (briefing || pending > 0) && state.ai.start_channel_digest(uid, id);
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "started": started,
            "pending": pending,
            "channel": channel_json(&state, uid, &channel).await?,
        })),
    ))
}

fn catchup_header(mut res: Response, reason: &'static str) -> Response {
    let h = res.headers_mut();
    h.insert("sluice-catchup", HeaderValue::from_static(reason));
    h.insert(
        "access-control-expose-headers",
        HeaderValue::from_static("Sluice-Catchup"),
    );
    res
}

/// The Feed's current catch-up, or 204 with the reason in `Sluice-Catchup`.
async fn get_catchup(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<Response> {
    let uid = user.id();
    let status = state.ai.catchup(uid, id, true).await?;
    let reason = status.reason();
    Ok(match status {
        Catchup::Ready(entry) => {
            let mut list = entries_json(&state, std::slice::from_ref(&*entry)).await?;
            catchup_header(Json(list.remove(0)).into_response(), reason)
        }
        _ => catchup_header(StatusCode::NO_CONTENT.into_response(), reason),
    })
}

/// Writes a catch-up for the Feed now.
async fn post_catchup(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let uid = user.id();
    match state.ai.catchup(uid, id, false).await? {
        Catchup::NotConfigured => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "add a \"What I missed\" channel first",
            ));
        }
        Catchup::NoAi => return Err(sluice_ai::AiError::NotConfigured.into()),
        _ => {}
    }
    let started = state.ai.start_catchup(uid, id);
    Ok((StatusCode::ACCEPTED, Json(json!({ "started": started }))))
}

async fn mark_covered_read(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let uid = user.id();
    let ids = state
        .store
        .covered_ids(uid, id)
        .await
        .map_err(bad_request)?;
    let mut changed = 0;
    for chunk in ids.chunks(1000) {
        changed += state
            .store
            .set_entries_state(uid, chunk, Some(sluice_store::EntryStatus::Read), None)
            .await?;
    }
    Ok(Json(json!({ "changed": changed })))
}

// ---- deprecated /digests ---------------------------------------------------------------

/// An old digest job as before, with what it became and that channel's
/// schedule state.
async fn legacy_json(state: &AppState, d: &Digest) -> ApiResult<Value> {
    let mut v = serde_json::to_value(d).unwrap_or_default();
    v["deprecated"] = json!(true);
    let to = state.store.digest_migrated_to(d.id).await?;
    let channel = match to {
        Some(id) => state.store.channel(d.user_id, id).await.ok(),
        None => None,
    };
    match channel {
        Some(c) => {
            let kind = if c.kind == DIGEST_KIND {
                "briefing"
            } else {
                "channel_digest"
            };
            v["migrated_to"] = json!({ "type": kind, "channel_id": c.id });
            let state_row = state.store.channel_digest(c.id).await?;
            let enabled = state_row.as_ref().is_some_and(|s| s.enabled) && !c.disabled;
            v["enabled"] = json!(enabled);
            v["next_run_at"] = json!(state_row.as_ref().and_then(|s| s.next_run_at.clone()));
            v["last_run_at"] = json!(state_row.as_ref().and_then(|s| s.last_run_at.clone()));
            v["last_error"] = json!(state_row.as_ref().and_then(|s| s.last_error.clone()));
            v["last_entry_id"] = json!(state_row.as_ref().and_then(|s| s.last_entry_id));
            v["running"] = json!(state.ai.is_running(c.id));
        }
        None => {
            v["migrated_to"] = Value::Null;
            v["running"] = json!(false);
        }
    }
    Ok(v)
}

async fn migrate(state: &AppState, d: &Digest) -> ApiResult<MigratedTo> {
    let to = state.store.migrate_legacy_digest(d).await?;
    state.ai.wake();
    Ok(to)
}

async fn list_legacy(State(state): State<AppState>, user: NativeUser) -> ApiResult<Json<Value>> {
    let mut list = Vec::new();
    for d in state.store.digests(user.id()).await? {
        list.push(legacy_json(&state, &d).await?);
    }
    Ok(Json(json!({ "digests": list, "deprecated": true })))
}

async fn get_legacy(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let d = state.store.digest(user.id(), id).await?;
    Ok(Json(legacy_json(&state, &d).await?))
}

async fn create_legacy(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<DigestInput>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let d = state
        .store
        .create_digest(user.id(), body)
        .await
        .map_err(bad_request)?;
    migrate(&state, &d).await?;
    Ok((StatusCode::CREATED, Json(legacy_json(&state, &d).await?)))
}

/// Applies `enabled`, `hour`, `utc_offset_minutes`, `every_days` and
/// `max_items` to what the job became.
async fn update_legacy(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
    Json(body): Json<DigestInput>,
) -> ApiResult<Json<Value>> {
    let uid = user.id();
    let d = state
        .store
        .update_digest(uid, id, body)
        .await
        .map_err(bad_request)?;
    match migrate(&state, &d).await? {
        MigratedTo::ChannelDigest(cid) => {
            let channel = state.store.channel(uid, cid).await?;
            let offset = d.utc_offset_minutes;
            let schedule = if d.every_days <= 1 {
                DigestSchedule::Daily {
                    hour: d.hour,
                    utc_offset_minutes: offset,
                }
            } else {
                DigestSchedule::EveryHours {
                    hours: (24 * d.every_days).min(168),
                    utc_offset_minutes: offset,
                }
            };
            let patch = DigestPatch {
                enabled: Some(d.enabled),
                schedule: Some(schedule),
                max_posts_per_digest: Some(d.max_items.clamp(5, 100)),
            };
            let error = state
                .store
                .channel_digest(cid)
                .await?
                .and_then(|c| c.last_error);
            state
                .store
                .set_channel_digest(uid, &channel, &patch, error.as_deref())
                .await
                .map_err(bad_request)?;
        }
        MigratedTo::Briefing(cid) => {
            let channel = state.store.channel(uid, cid).await?;
            let mut config: Value = channel
                .config
                .as_deref()
                .and_then(|c| serde_json::from_str(c).ok())
                .unwrap_or_else(|| json!({}));
            config["hour"] = json!(d.hour);
            config["utc_offset_minutes"] = json!(d.utc_offset_minutes);
            set_ai_config(&state, uid, &channel, config).await?;
            state
                .store
                .update_channel(
                    uid,
                    cid,
                    sluice_store::ChannelUpdate {
                        disabled: Some(!d.enabled),
                        ..Default::default()
                    },
                )
                .await?;
            let channel = state.store.channel(uid, cid).await?;
            let config: BriefingConfig = channel
                .config
                .as_deref()
                .and_then(|c| serde_json::from_str(c).ok())
                .unwrap_or_default();
            state
                .store
                .set_briefing_schedule(
                    uid,
                    &channel,
                    config.hour,
                    config.utc_offset_minutes,
                    d.enabled,
                )
                .await?;
        }
    }
    Ok(Json(legacy_json(&state, &d).await?))
}

/// Deletes the job: digest mode goes off, a briefing channel is disabled
/// (its posts stay).
async fn delete_legacy(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    let uid = user.id();
    let d = state.store.digest(uid, id).await?;
    match migrate(&state, &d).await? {
        MigratedTo::ChannelDigest(cid) => state.store.disable_channel_digest(uid, cid).await?,
        MigratedTo::Briefing(cid) => {
            state
                .store
                .update_channel(
                    uid,
                    cid,
                    sluice_store::ChannelUpdate {
                        disabled: Some(true),
                        ..Default::default()
                    },
                )
                .await?;
            let channel = state.store.channel(uid, cid).await?;
            state
                .store
                .set_briefing_schedule(uid, &channel, d.hour, d.utc_offset_minutes, false)
                .await?;
        }
    }
    state.store.delete_digest(uid, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn run_legacy(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let uid = user.id();
    let d = state.store.digest(uid, id).await?;
    if state.ai.resolve(uid).await?.endpoint.is_none() {
        return Err(sluice_ai::AiError::NotConfigured.into());
    }
    let to = migrate(&state, &d).await?;
    let started = state.ai.start_channel_digest(uid, to.channel_id());
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({ "started": started, "digest": legacy_json(&state, &d).await? })),
    ))
}
