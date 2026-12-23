//! Dashboard card channels (`/api/v1/cards/...`): creating them, the
//! helpers behind their forms (place search, symbol check, team search), a
//! preview, the integration keys some sources need, and config changes.

use std::hash::{BuildHasher, Hasher};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use sluice_cards::{CardConfig, CardError, Context, Symbol};
use sluice_core::time;
use sluice_store::{Channel, MembershipUpdate};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::native::{NativeUser, channel_json, double_option};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/cards", post(create))
        .route("/cards/preview", post(preview))
        .route("/cards/geocode", post(geocode))
        .route("/cards/symbols", post(symbols))
        .route("/cards/coins", post(coins))
        .route("/cards/teams", post(teams))
        .route("/cards/integrations", get(get_keys).put(put_keys))
}

pub(crate) fn card_error(err: CardError) -> ApiError {
    match err {
        CardError::Invalid(m) => ApiError::bad_request(m),
        CardError::NotFound(m) => ApiError::new(StatusCode::NOT_FOUND, m),
        CardError::Source(m) => ApiError::new(StatusCode::BAD_GATEWAY, m),
        e @ CardError::RateLimited(_) => {
            ApiError::new(StatusCode::SERVICE_UNAVAILABLE, e.to_string())
        }
    }
}

#[derive(Deserialize)]
struct Query {
    q: String,
}

async fn geocode(
    State(state): State<AppState>,
    _user: NativeUser,
    Json(body): Json<Query>,
) -> ApiResult<Json<Value>> {
    let places = sluice_cards::weather::geocode(state.engine.cards_http(), &body.q)
        .await
        .map_err(card_error)?;
    Ok(Json(json!({ "results": places })))
}

async fn coins(
    State(state): State<AppState>,
    _user: NativeUser,
    Json(body): Json<Query>,
) -> ApiResult<Json<Value>> {
    let q = body.q.trim();
    if q.is_empty() || q.len() > 40 {
        return Err(ApiError::bad_request("type a coin's name or symbol"));
    }
    let mut hits = sluice_cards::markets::search_coins(state.engine.cards_http(), q)
        .await
        .map_err(card_error)?;
    hits.truncate(10);
    Ok(Json(json!({ "results": hits })))
}

async fn teams(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<Query>,
) -> ApiResult<Json<Value>> {
    let keys = state.engine.card_keys(user.id()).await?;
    let teams = sluice_cards::scores::search_teams(state.engine.cards_http(), &keys, &body.q)
        .await
        .map_err(card_error)?;
    Ok(Json(json!({ "results": teams })))
}

#[derive(Deserialize)]
struct SymbolsBody {
    symbols: Vec<Symbol>,
}

/// Checks symbols with their sources: each with a quote, or why not.
async fn symbols(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<SymbolsBody>,
) -> ApiResult<Json<Value>> {
    if body.symbols.is_empty() || body.symbols.len() > 20 {
        return Err(ApiError::bad_request("give 1 to 20 symbols"));
    }
    let keys = state.engine.card_keys(user.id()).await?;
    let results = sluice_cards::markets::validate(
        body.symbols,
        state.engine.cards_http(),
        &keys,
        time::now(),
    )
    .await
    .map_err(card_error)?;
    Ok(Json(json!({ "results": results })))
}

#[derive(Deserialize)]
struct CardBody {
    #[serde(rename = "type")]
    card_type: String,
    #[serde(default)]
    config: Value,
    /// Calendars: the private ICS address (a secret; never returned).
    #[serde(default)]
    ics_url: Option<String>,
    #[serde(default)]
    feed_ids: Vec<i64>,
    #[serde(default)]
    weight: Option<f64>,
    #[serde(default)]
    title: Option<String>,
}

/// The config as the client sent it, with a calendar's secret taken out:
/// `(config, secret)`.
async fn config_of(body: &CardBody) -> ApiResult<(CardConfig, Option<String>)> {
    if !sluice_cards::is_card_type(&body.card_type) {
        return Err(ApiError::bad_request(format!(
            "type must be one of {}",
            sluice_cards::CARD_TYPES.join(", ")
        )));
    }
    let mut raw = if body.config.is_null() {
        json!({})
    } else {
        body.config.clone()
    };
    // Never kept in the config, even if a client puts it there.
    let inline = raw
        .as_object_mut()
        .and_then(|o| o.remove("ics_url"))
        .and_then(|v| v.as_str().map(str::to_owned));
    let mut config = CardConfig::from_parts(&body.card_type, raw).map_err(card_error)?;
    let secret = body.ics_url.clone().or(inline);
    if let CardConfig::Calendar(c) = &mut config {
        let url = secret
            .as_deref()
            .ok_or_else(|| ApiError::bad_request("a calendar needs its ics_url"))?;
        let address = sluice_cards::calendar::fetch_address(url).map_err(card_error)?;
        c.ics_url_set = true;
        c.ics_host = url::Url::parse(&address)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned));
        return Ok((config, Some(address)));
    }
    Ok((config, None))
}

/// Refreshes a config once without storing anything.
async fn run_once(
    state: &AppState,
    user_id: i64,
    config: &CardConfig,
    secret: Option<&str>,
) -> ApiResult<sluice_cards::Refresh> {
    let keys = state.engine.card_keys(user_id).await?;
    let ctx = Context {
        http: state.engine.cards_http(),
        now: time::now(),
        keys: &keys,
        secret,
        previous: None,
    };
    sluice_cards::refresh(config, &ctx)
        .await
        .map_err(card_error)
}

fn item_json(i: &sluice_cards::CardItem) -> Value {
    json!({
        "type": i.card_type,
        "period": i.period,
        "title": i.title,
        "data": i.data,
        "expires_at": time::format(i.expires_at),
        "html": i.html,
    })
}

/// What the card would show, fetched now and not stored.
async fn preview(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<CardBody>,
) -> ApiResult<Json<Value>> {
    let (config, secret) = config_of(&body).await?;
    let config = sluice_cards::prepare(config, state.engine.cards_http())
        .await
        .map_err(card_error)?;
    let refresh = run_once(&state, user.id(), &config, secret.as_deref()).await?;
    let mut warnings = Vec::new();
    for item in &refresh.items {
        for q in item.data["quotes"].as_array().into_iter().flatten() {
            if q["error"] == "needs_key" {
                warnings.push(format!(
                    "{}: stock and index quotes need a free Finnhub or Alpha Vantage key (Settings > Integrations)",
                    q["symbol"].as_str().unwrap_or("")
                ));
            }
        }
    }
    if refresh.items.is_empty() && matches!(config, CardConfig::Calendar(_)) {
        warnings.push("Today's card appears at the hour you chose.".to_owned());
    }
    let mut config_json = config.config_json();
    config_json.as_object_mut().map(|o| o.remove("ics_url"));
    Ok(Json(json!({
        "type": config.card_type(),
        "title": config.default_title(),
        "config": config_json,
        "items": refresh.items.iter().map(item_json).collect::<Vec<_>>(),
        "warnings": warnings,
    })))
}

/// A short random string telling apart channels that share a config.
fn nonce() -> String {
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
    );
    format!("{:012x}", h.finish() & 0xffff_ffff_ffff)
}

/// Creates a card channel and makes its first card.
async fn create(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<CardBody>,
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
    let (config, secret) = config_of(&body).await?;
    let config = sluice_cards::prepare(config, state.engine.cards_http())
        .await
        .map_err(card_error)?;
    let identity = config.identity(&nonce());
    if let Some(existing) = state.store.channel_by_url(uid, &identity).await? {
        return Ok((
            StatusCode::CONFLICT,
            Json(json!({ "error": "you already have this card", "channel_id": existing.id })),
        )
            .into_response());
    }
    // A calendar is checked before it's kept: a wrong address fails now.
    if let Some(s) = &secret {
        sluice_cards::calendar::fetch(state.engine.cards_http(), s)
            .await
            .map_err(card_error)?;
    }
    let title = body
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| config.default_title());
    let channel = state
        .store
        .create_typed_channel(
            uid,
            &identity,
            Some(&title),
            Some(config.site_url()),
            config.card_type(),
            Some(&config.config_json().to_string()),
        )
        .await?;
    let setup = async {
        if let Some(s) = &secret {
            state.store.set_channel_secret(channel.id, Some(s)).await?;
        }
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
    tracing::info!(
        channel_id = channel.id,
        card = config.card_type(),
        "card channel created"
    );
    // The first card now; a failure is recorded on the channel and retried.
    state.engine.refresh_now(&channel).await;
    let channel = state.store.channel(uid, channel.id).await?;
    Ok((
        StatusCode::CREATED,
        Json(channel_json(&state, uid, &channel).await?),
    )
        .into_response())
}

/// `PATCH /channels/{id} {config}` for a card channel: merges the changes
/// (`null` removes a key), validates, keeps the identity's nonce for
/// calendars, and refreshes. `ics_url` in the changes replaces the
/// calendar's address (it never stays in the config).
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
    let mut secret = None;
    for (key, value) in changes {
        if key == "ics_url" {
            secret = value.as_str().map(str::to_owned);
            continue;
        }
        if matches!(key.as_str(), "ics_url_set" | "ics_host") {
            continue;
        }
        if value.is_null() {
            config.remove(&key);
        } else {
            config.insert(key, value);
        }
    }
    let mut parsed =
        CardConfig::from_parts(&current.channel_type, Value::Object(config)).map_err(card_error)?;
    if let (CardConfig::Calendar(c), Some(url)) = (&mut parsed, &secret) {
        let address = sluice_cards::calendar::fetch_address(url).map_err(card_error)?;
        sluice_cards::calendar::fetch(state.engine.cards_http(), &address)
            .await
            .map_err(card_error)?;
        c.ics_url_set = true;
        c.ics_host = url::Url::parse(&address)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned));
        state
            .store
            .set_channel_secret(current.id, Some(&address))
            .await?;
    }
    // A moved location needs its tide station found again.
    if let CardConfig::Sky(s) = &mut parsed {
        s.tide_station = None;
    }
    let parsed = sluice_cards::prepare(parsed, state.engine.cards_http())
        .await
        .map_err(card_error)?;
    let identity = match &parsed {
        CardConfig::Calendar(_) => current.feed_url.clone(),
        other => other.identity(""),
    };
    if identity != current.feed_url
        && let Some(other) = state.store.channel_by_url(user_id, &identity).await?
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!("channel {} already shows that", other.id),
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
    state.engine.refresh_now(&channel).await;
    Ok(())
}

// ---- integration keys ------------------------------------------------------------

const KEYS: [&str; 3] = [
    sluice_cards::FINNHUB_KEY,
    sluice_cards::ALPHAVANTAGE_KEY,
    sluice_cards::THESPORTSDB_KEY,
];

async fn keys_json(state: &AppState, user_id: i64) -> ApiResult<Value> {
    let mut out = serde_json::Map::new();
    for key in KEYS {
        let set = state.store.integration(user_id, key).await?.is_some();
        out.insert(format!("{key}_set"), json!(set));
    }
    Ok(Value::Object(out))
}

async fn get_keys(State(state): State<AppState>, user: NativeUser) -> ApiResult<Json<Value>> {
    Ok(Json(keys_json(&state, user.id()).await?))
}

#[derive(Deserialize)]
struct KeysBody {
    #[serde(default, deserialize_with = "double_option")]
    finnhub_api_key: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    alphavantage_api_key: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    thesportsdb_api_key: Option<Option<String>>,
}

/// Sets or (with `null`) removes keys. They are never returned.
async fn put_keys(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<KeysBody>,
) -> ApiResult<Json<Value>> {
    let changes = [
        (sluice_cards::FINNHUB_KEY, body.finnhub_api_key),
        (sluice_cards::ALPHAVANTAGE_KEY, body.alphavantage_api_key),
        (sluice_cards::THESPORTSDB_KEY, body.thesportsdb_api_key),
    ];
    for (key, change) in &changes {
        if let Some(Some(v)) = change {
            let v = v.trim();
            if !(4..=128).contains(&v.len())
                || !v
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                return Err(ApiError::bad_request(format!(
                    "{key} must be 4 to 128 letters, digits, - or _"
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
