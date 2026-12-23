//! Event channels (`/api/v1/events/...`): recognising input, a preview,
//! creating them, a webhook's address, a price history, the keys some
//! sources use, config changes, and the public webhook endpoint
//! (`POST /api/v1/hooks/{id}/{token}`).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use sluice_core::time;
use sluice_events::{Context, EventConfig, EventError, EventItem};
use sluice_store::{Channel, MembershipUpdate};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::native::{NativeUser, channel_json, double_option};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/events", post(create))
        .route("/events/recognize", post(recognize))
        .route("/events/preview", post(preview))
        .route("/events/integrations", get(get_keys).put(put_keys))
        .route("/events/{id}/webhook", post(new_token))
        .route("/events/{id}/history", get(history))
        .route(
            "/hooks/{id}/{token}",
            post(receive)
                .put(receive)
                .layer(DefaultBodyLimit::max(sluice_events::webhook::MAX_BODY)),
        )
}

pub(crate) fn event_error(err: EventError) -> ApiError {
    match err {
        EventError::Invalid(m) => ApiError::bad_request(m),
        EventError::NotFound(m) => ApiError::new(StatusCode::NOT_FOUND, m),
        EventError::Source(m) | EventError::Blocked(m) => ApiError::new(StatusCode::BAD_GATEWAY, m),
        e @ EventError::RateLimited(_) => {
            ApiError::new(StatusCode::SERVICE_UNAVAILABLE, e.to_string())
        }
    }
}

#[derive(Deserialize)]
struct Input {
    input: String,
}

/// What the Add box could make of the input as an event channel.
async fn recognize(_user: NativeUser, Json(body): Json<Input>) -> ApiResult<Json<Value>> {
    let mut suggestions = sluice_events::recognize(&body.input);
    suggestions.sort_by_key(|a| std::cmp::Reverse(a.rank));
    Ok(Json(json!({ "suggestions": suggestions })))
}

#[derive(Deserialize)]
struct EventBody {
    #[serde(rename = "type")]
    event_type: String,
    #[serde(default)]
    config: Value,
    #[serde(default)]
    feed_ids: Vec<i64>,
    #[serde(default)]
    weight: Option<f64>,
    #[serde(default)]
    title: Option<String>,
}

fn config_of(body: &EventBody) -> ApiResult<EventConfig> {
    if !sluice_events::is_event_type(&body.event_type) {
        return Err(ApiError::bad_request(format!(
            "type must be one of {}",
            sluice_events::EVENT_TYPES.join(", ")
        )));
    }
    let mut raw = if body.config.is_null() {
        json!({})
    } else {
        body.config.clone()
    };
    // Set by the server only.
    raw.as_object_mut().map(|o| o.remove("token_set"));
    EventConfig::from_parts(&body.event_type, raw)
        .and_then(EventConfig::validated)
        .map_err(event_error)
}

fn item_json(i: &EventItem) -> Value {
    json!({
        "type": i.item_type,
        "guid": i.guid,
        "title": i.title,
        "url": i.url,
        "html": i.html,
        "data": i.data,
        "published": time::format(i.published),
        "notable": i.notable,
    })
}

/// What the channel would post now, fetched and not stored.
async fn preview(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<EventBody>,
) -> ApiResult<Json<Value>> {
    let config = config_of(&body)?;
    let keys = state.engine.event_keys(user.id()).await?;
    let ctx = Context {
        http: state.engine.events_http(),
        now: time::now(),
        keys: &keys,
        state: None,
    };
    let refresh = sluice_events::refresh(&config, &ctx)
        .await
        .map_err(event_error)?;
    let mut warnings = Vec::new();
    if let EventConfig::Price(c) = &config
        && sluice_events::price::is_amazon(&c.url)
        && keys.keepa.is_none()
    {
        warnings.push(
            "Amazon often answers automated checks with a robot check. When it does, the channel says so and tries again later; it keeps the last price it read.".to_owned(),
        );
    }
    if refresh.items.is_empty() && matches!(config, EventConfig::Earthquakes(_)) {
        warnings
            .push("No quakes match right now; new ones will post as USGS reports them.".to_owned());
    }
    Ok(Json(json!({
        "type": config.event_type(),
        "title": config.default_title(refresh.title.as_deref()),
        "config": config.config_json(),
        "items": refresh.items.iter().map(item_json).collect::<Vec<_>>(),
        "warnings": warnings,
    })))
}

/// A short random string telling apart channels with nothing public to
/// tell them apart (webhooks).
fn nonce() -> String {
    sluice_core::auth::new_webhook_token()
        .map(|t| t.hash[..16].to_owned())
        .unwrap_or_else(|_| time::now_string())
}

fn hook_path(channel_id: i64, token: &str) -> String {
    format!("/api/v1/hooks/{channel_id}/{token}")
}

/// Makes a new webhook token: stores its hash, returns the address.
async fn issue_token(state: &AppState, channel: &Channel) -> ApiResult<Value> {
    let token = sluice_core::auth::new_webhook_token().map_err(ApiError::internal)?;
    state
        .store
        .set_channel_secret(channel.id, Some(&format!("sha256:{}", token.hash)))
        .await?;
    let path = hook_path(channel.id, &token.plaintext);
    Ok(json!({
        "path": path,
        "url": state.base_url.as_ref().map(|b| format!("{b}{path}")),
        "token": token.plaintext,
    }))
}

/// Creates an event channel and runs its first check.
async fn create(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<EventBody>,
) -> ApiResult<Response> {
    let uid = user.id();
    if let Some(w) = body.weight
        && !(w.is_finite() && w > 0.0)
    {
        return Err(ApiError::bad_request("weight must be a number above 0"));
    }
    for id in &body.feed_ids {
        state.store.feed(uid, *id).await?;
    }
    let mut config = config_of(&body)?;
    if let EventConfig::Webhook(c) = &mut config {
        c.token_set = true;
    }
    let identity = config.identity(&nonce());
    if let Some(existing) = state.store.channel_by_url(uid, &identity).await? {
        return Ok((
            StatusCode::CONFLICT,
            Json(json!({ "error": "you already have this channel", "channel_id": existing.id })),
        )
            .into_response());
    }
    // Without a title, the first check names it (the page's or product's).
    let title = body
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| t.chars().take(200).collect::<String>());
    let channel = state
        .store
        .create_typed_channel(
            uid,
            &identity,
            title.as_deref(),
            config.site_url().as_deref(),
            config.event_type(),
            Some(&config.config_json().to_string()),
        )
        .await?;
    let setup = async {
        let mut feed_ids = body.feed_ids.clone();
        feed_ids.sort_unstable();
        feed_ids.dedup();
        for feed_id in &feed_ids {
            state.store.add_to_feed(uid, *feed_id, channel.id).await?;
            if let Some(weight) = body.weight {
                state
                    .store
                    .set_membership(
                        uid,
                        *feed_id,
                        channel.id,
                        MembershipUpdate {
                            weight: Some(weight),
                            ..MembershipUpdate::default()
                        },
                    )
                    .await?;
            }
        }
        Ok::<_, sluice_store::StoreError>(())
    }
    .await;
    if let Err(e) = setup {
        let _ = state.store.delete_channel(uid, channel.id).await;
        return Err(e.into());
    }
    let webhook = if matches!(config, EventConfig::Webhook(_)) {
        match issue_token(&state, &channel).await {
            Ok(w) => Some(w),
            Err(e) => {
                let _ = state.store.delete_channel(uid, channel.id).await;
                return Err(e);
            }
        }
    } else {
        None
    };
    tracing::info!(
        channel_id = channel.id,
        event = config.event_type(),
        "event channel created"
    );
    // The first check now; a failure is recorded on the channel and retried.
    state.engine.refresh_now(&channel).await;
    let mut channel = state.store.channel(uid, channel.id).await?;
    if channel.title.is_none() {
        channel = state
            .store
            .update_channel(
                uid,
                channel.id,
                sluice_store::ChannelUpdate {
                    title: Some(config.default_title(None)),
                    ..Default::default()
                },
            )
            .await?;
    }
    let mut out = serde_json::to_value(channel_json(&state, uid, &channel).await?)
        .map_err(ApiError::internal)?;
    if let Some(w) = webhook {
        out["webhook"] = w;
    }
    Ok((StatusCode::CREATED, Json(out)).into_response())
}

/// A new webhook address for the channel; the old one stops working.
async fn new_token(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let channel = state.store.channel(user.id(), id).await?;
    if channel.channel_type != "webhook" {
        return Err(ApiError::bad_request("not a webhook channel"));
    }
    let out = issue_token(&state, &channel).await?;
    tracing::info!(channel_id = id, "webhook token replaced");
    Ok(Json(out))
}

/// A price tracker's history: `{currency, points: [{at, price, available}]}`.
async fn history(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let channel = state.store.channel(user.id(), id).await?;
    if channel.channel_type != "price" {
        return Err(ApiError::bad_request("not a price channel"));
    }
    let saved: sluice_events::price::PriceState = state
        .store
        .event_state(id)
        .await?
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    Ok(Json(json!({
        "title": saved.title,
        "currency": saved.currency,
        "since": saved.since,
        "source": saved.source,
        "points": saved.history,
    })))
}

/// `PATCH /channels/{id} {config}` for an event channel: merges the
/// changes (`null` removes a key), validates, and checks again. A change
/// of what's followed (another page, product or package) starts its
/// history over.
pub(crate) async fn update_config(
    state: &AppState,
    user_id: i64,
    current: &Channel,
    changes: Value,
) -> ApiResult<()> {
    let Value::Object(changes) = changes else {
        return Err(ApiError::bad_request("config must be an object"));
    };
    let mut config = current
        .config
        .as_deref()
        .and_then(|c| serde_json::from_str::<Value>(c).ok())
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default();
    for (key, value) in changes {
        if key == "token_set" {
            continue;
        }
        if value.is_null() {
            config.remove(&key);
        } else {
            config.insert(key, value);
        }
    }
    let parsed = EventConfig::from_parts(&current.channel_type, Value::Object(config))
        .and_then(EventConfig::validated)
        .map_err(event_error)?;
    let identity = match &parsed {
        EventConfig::Webhook(_) => current.feed_url.clone(),
        other => other.identity(""),
    };
    if identity != current.feed_url
        && let Some(other) = state.store.channel_by_url(user_id, &identity).await?
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!("channel {} already follows that", other.id),
        ));
    }
    let channel = state
        .store
        .set_channel_config(
            user_id,
            current.id,
            &identity,
            &parsed.config_json().to_string(),
        )
        .await?;
    if identity != current.feed_url {
        state.store.set_event_state(current.id, None).await?;
    }
    if !matches!(parsed, EventConfig::Webhook(_)) {
        state.engine.refresh_now(&channel).await;
    }
    Ok(())
}

// ---- integration keys ------------------------------------------------------------

async fn keys_json(state: &AppState, user_id: i64) -> ApiResult<Value> {
    Ok(json!({
        "github_token_set": state.store.integration(user_id, sluice_events::GITHUB_TOKEN_KEY).await?.is_some(),
        "keepa_api_key_set": state.store.integration(user_id, sluice_events::KEEPA_KEY).await?.is_some(),
    }))
}

async fn get_keys(State(state): State<AppState>, user: NativeUser) -> ApiResult<Json<Value>> {
    Ok(Json(keys_json(&state, user.id()).await?))
}

#[derive(Deserialize)]
struct KeysBody {
    #[serde(default, deserialize_with = "double_option")]
    github_token: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    keepa_api_key: Option<Option<String>>,
}

/// Sets or (with `null`) removes keys. They are never returned.
async fn put_keys(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<KeysBody>,
) -> ApiResult<Json<Value>> {
    let changes = [
        (sluice_events::GITHUB_TOKEN_KEY, body.github_token),
        (sluice_events::KEEPA_KEY, body.keepa_api_key),
    ];
    for (key, change) in &changes {
        if let Some(Some(v)) = change {
            let v = v.trim();
            if !(8..=256).contains(&v.len())
                || !v
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                return Err(ApiError::bad_request(format!(
                    "{key} must be 8 to 256 letters, digits, - or _"
                )));
            }
        }
    }
    for (key, change) in changes {
        if let Some(value) = change {
            let value = value.map(|v| v.trim().to_owned());
            state
                .store
                .set_integration(user.id(), key, value.as_deref())
                .await?;
        }
    }
    Ok(Json(keys_json(&state, user.id()).await?))
}

// ---- the webhook endpoint --------------------------------------------------------

/// Accepted posts per channel: a burst limit per minute, and the channel's
/// own hourly limit.
const PER_MINUTE: u32 = 20;

#[derive(Default)]
struct Window {
    minute: (Option<Instant>, u32),
    hour: (Option<Instant>, u32),
}

/// Counts a post for the channel; `Err(seconds)` to wait when over a limit.
fn take_turn(channel_id: i64, per_hour: u32) -> Result<(), u64> {
    static WINDOWS: OnceLock<Mutex<HashMap<i64, Window>>> = OnceLock::new();
    let mut windows = WINDOWS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = Instant::now();
    if windows.len() > 10_000 {
        windows.retain(|_, w| {
            w.hour
                .0
                .is_some_and(|t| now.duration_since(t) < Duration::from_secs(3600))
        });
    }
    let w = windows.entry(channel_id).or_default();
    let check = |slot: &mut (Option<Instant>, u32), span: Duration, limit: u32| {
        match slot.0 {
            Some(start) if now.duration_since(start) < span => {
                if slot.1 >= limit {
                    return Err((span - now.duration_since(start)).as_secs() + 1);
                }
            }
            _ => *slot = (Some(now), 0),
        }
        Ok(())
    };
    check(&mut w.minute, Duration::from_secs(60), PER_MINUTE)?;
    check(&mut w.hour, Duration::from_secs(3600), per_hour)?;
    w.minute.1 += 1;
    w.hour.1 += 1;
    Ok(())
}

fn refuse(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

/// `POST /api/v1/hooks/{id}/{token}`: a post for a webhook channel. The
/// token is the only credential: compared in constant time against the
/// stored hash; any mismatch (or a channel that isn't a webhook) is a
/// plain 404. Headers and the token are never logged.
async fn receive(
    State(state): State<AppState>,
    Path((id, token)): Path<(i64, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let not_found = || refuse(StatusCode::NOT_FOUND, "not found");
    if !token.starts_with(sluice_core::auth::WEBHOOK_TOKEN_PREFIX) || token.len() > 100 {
        return not_found();
    }
    let channel = match state.store.channel_any_user(id).await {
        Ok(c) if c.channel_type == "webhook" && !c.disabled => c,
        Ok(_) | Err(sluice_store::StoreError::NotFound) => return not_found(),
        Err(e) => {
            tracing::error!(error = %e, "webhook lookup failed");
            return refuse(StatusCode::SERVICE_UNAVAILABLE, "try again shortly");
        }
    };
    let stored = match state.store.channel_secret(id).await {
        Ok(Some(s)) => s,
        Ok(None) => return not_found(),
        Err(e) => {
            tracing::error!(error = %e, "webhook lookup failed");
            return refuse(StatusCode::SERVICE_UNAVAILABLE, "try again shortly");
        }
    };
    let given = format!("sha256:{}", sluice_core::auth::hash_token(&token));
    if !sluice_core::auth::constant_time_eq(given.as_bytes(), stored.as_bytes()) {
        return not_found();
    }
    // Only the headers payload formats use; never credentials.
    let wanted = [
        "content-type",
        "x-github-event",
        "title",
        "x-title",
        "t",
        "priority",
        "x-priority",
        "prio",
        "tags",
        "x-tags",
        "tag",
        "ta",
        "click",
        "x-click",
        "markdown",
        "x-markdown",
        "md",
    ];
    let headers: HashMap<String, String> = headers
        .iter()
        .filter(|(name, _)| wanted.contains(&name.as_str()))
        .filter_map(|(name, value)| {
            Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
        })
        .collect();
    let message = match sluice_events::webhook::parse(&headers, &body) {
        Ok(m) => m,
        Err(e) => return refuse(StatusCode::BAD_REQUEST, &e.to_string()),
    };
    // Only posts that read count against the limits.
    let per_hour = channel
        .config
        .as_deref()
        .and_then(|c| serde_json::from_str::<sluice_events::WebhookConfig>(c).ok())
        .map_or(60, |c| c.max_per_hour.clamp(1, 600));
    if let Err(wait) = take_turn(id, per_hour) {
        tracing::info!(channel_id = id, "webhook rate limited");
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, wait.to_string())],
            Json(json!({ "error": "too many posts; try again later" })),
        )
            .into_response();
    }
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = time::now();
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let item = sluice_events::webhook::item(
        &message,
        format!("hook:{}:{n}", now.timestamp_millis()),
        now,
    );
    match state
        .engine
        .store_event_items(&channel, std::slice::from_ref(&item))
        .await
    {
        Ok(_) => {
            let next = time::format(now + chrono::Duration::days(1));
            let _ = state
                .store
                .record_fetch_ok(id, None, None, None, None, &next)
                .await;
            tracing::info!(channel_id = id, format = message.format, "webhook received");
            (StatusCode::ACCEPTED, Json(json!({ "ok": true }))).into_response()
        }
        Err(e) => {
            tracing::error!(channel_id = id, error = %e, "could not store webhook post");
            refuse(StatusCode::SERVICE_UNAVAILABLE, "try again shortly")
        }
    }
}
