//! Data providers ("brokers"): the user's keys (never returned), caps,
//! usage, a "Test key" call, the Reddit budget plan; plus the media copies
//! and the re-activation of Reddit channels that come with them.

use std::collections::HashMap;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use sluice_brokers::{Billing, Platform};
use sluice_channels::{ChannelConfig, ChannelSpec};
use tower::ServiceExt;

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::native::{NativeUser, channel_json, double_option, entries_json};

/// Highest monthly spend cap the API accepts, in US dollars.
const MAX_SPEND_CAP_USD: f64 = 1000.0;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/brokers", get(get_brokers).put(put_brokers))
        .route("/brokers/usage", get(usage))
        .route("/brokers/plan", get(get_plan).post(post_plan))
        .route("/brokers/{id}/test", post(test_key))
        .route("/media/{token}", get(media))
        .route("/channels/{id}/reactivate", post(reactivate))
        .route("/entries/{id}/media/refresh", post(refresh_media))
}

fn month() -> String {
    sluice_store::month_start()[..7].to_owned()
}

/// Everything the Data providers page shows.
async fn brokers_json(state: &AppState, user_id: i64) -> ApiResult<Value> {
    let engine = &state.engine;
    let registry = engine.brokers();
    let usage = state
        .store
        .broker_usage_since(user_id, &sluice_store::month_start())
        .await?;
    let budget = engine.broker_budget(user_id).await?;
    let mut brokers = Vec::new();
    for b in registry.all() {
        let info = b.info();
        let key_set = engine.broker_key(user_id, info.id).await?.is_some();
        let used = usage
            .iter()
            .find(|u| u.broker == info.id)
            .cloned()
            .unwrap_or_default();
        let (record_cap, records_left) = if info.billing == Billing::FreeTier {
            let cap = engine.record_cap(user_id, b.as_ref()).await?;
            (Some(cap), Some((i64::from(cap) - used.records).max(0)))
        } else {
            (None, None)
        };
        brokers.push(json!({
            "id": info.id,
            "name": info.name,
            "homepage": info.homepage,
            "signup_url": info.signup_url,
            "docs_url": info.docs_url,
            "key_help": info.key_help,
            "billing": info.billing,
            "pricing": info.pricing,
            "allowance": info.allowance,
            "usd_per_record": info.usd_per_record,
            "capabilities": b.capabilities(),
            "key_set": key_set,
            "usage": {
                "calls": used.calls,
                "errors": used.errors,
                "items": used.items,
                "records": used.records,
                "cost_usd": used.cost_usd,
            },
            "record_cap": record_cap,
            "records_left": records_left,
        }));
    }
    let mut platforms = Vec::new();
    for p in Platform::ALL {
        let chosen = engine
            .choose_broker(user_id, p, sluice_channels::brokered::AUTO)
            .await?;
        let preference = state
            .store
            .integration(user_id, &sluice_store::broker_preference_name(p.as_str()))
            .await?
            .unwrap_or_else(|| sluice_channels::brokered::AUTO.to_owned());
        platforms.push(json!({
            "platform": p,
            "name": p.name(),
            "broker": chosen.as_ref().map(|c| c.broker.id()),
            "preference": preference,
            "offered_by": registry.for_platform(p).map(|b| b.id()).collect::<Vec<_>>(),
        }));
    }
    Ok(json!({
        "notice": sluice_brokers::OWNER_NOTICE,
        "month": month(),
        "spend_cap_usd": budget.spend_cap_usd,
        "spent_usd": budget.spent_usd,
        "brokers": brokers,
        "platforms": platforms,
    }))
}

async fn get_brokers(State(state): State<AppState>, user: NativeUser) -> ApiResult<Json<Value>> {
    Ok(Json(brokers_json(&state, user.id()).await?))
}

#[derive(Deserialize)]
struct BrokersBody {
    /// Broker id → key; null removes it.
    #[serde(default)]
    keys: HashMap<String, Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    spend_cap_usd: Option<Option<f64>>,
    /// Broker id → monthly record cap; null returns to the default.
    #[serde(default)]
    record_caps: HashMap<String, Option<u32>>,
    /// Platform → broker id or `auto`.
    #[serde(default)]
    preferences: HashMap<String, String>,
}

async fn put_brokers(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<BrokersBody>,
) -> ApiResult<Json<Value>> {
    let uid = user.id();
    let registry = state.engine.brokers();
    // Validate everything before changing anything.
    for (id, key) in &body.keys {
        let broker = registry
            .get(id)
            .ok_or_else(|| ApiError::bad_request(format!("unknown data provider {id:?}")))?;
        if let Some(key) = key.as_deref().map(str::trim).filter(|k| !k.is_empty())
            && !broker.key_looks_valid(key)
        {
            return Err(ApiError::bad_request(format!(
                "that doesn't look like a {} key",
                broker.info().name
            )));
        }
    }
    if let Some(Some(cap)) = body.spend_cap_usd
        && !(cap.is_finite() && (0.0..=MAX_SPEND_CAP_USD).contains(&cap))
    {
        return Err(ApiError::bad_request(format!(
            "spend_cap_usd must be between 0 and {MAX_SPEND_CAP_USD}"
        )));
    }
    for (id, cap) in &body.record_caps {
        let broker = registry
            .get(id)
            .ok_or_else(|| ApiError::bad_request(format!("unknown data provider {id:?}")))?;
        let Some(sluice_brokers::Allowance::RecordsPerMonth { records }) = broker.info().allowance
        else {
            return Err(ApiError::bad_request(format!(
                "{} has no record allowance",
                broker.info().name
            )));
        };
        if cap.is_some_and(|c| c > records) {
            return Err(ApiError::bad_request(format!(
                "the record cap can't be above {}'s free {records} a month (past it, usage is charged and doesn't stop by itself)",
                broker.info().name
            )));
        }
    }
    for (platform, id) in &body.preferences {
        let p = Platform::parse(platform)
            .ok_or_else(|| ApiError::bad_request(format!("unknown platform {platform:?}")))?;
        if id != sluice_channels::brokered::AUTO && !registry.get(id).is_some_and(|b| b.supports(p))
        {
            return Err(ApiError::bad_request(format!(
                "{id:?} doesn't offer {}",
                p.name()
            )));
        }
    }
    for (id, key) in body.keys {
        let key = key.map(|k| k.trim().to_owned()).filter(|k| !k.is_empty());
        state
            .store
            .set_integration(uid, &sluice_store::broker_key_name(&id), key.as_deref())
            .await?;
    }
    if let Some(cap) = body.spend_cap_usd {
        state
            .store
            .set_integration(
                uid,
                sluice_store::BROKER_SPEND_CAP,
                cap.map(|c| c.to_string()).as_deref(),
            )
            .await?;
    }
    for (id, cap) in body.record_caps {
        state
            .store
            .set_integration(
                uid,
                &sluice_store::broker_record_cap_name(&id),
                cap.map(|c| c.to_string()).as_deref(),
            )
            .await?;
    }
    for (platform, id) in body.preferences {
        let value = (id != sluice_channels::brokered::AUTO).then_some(id);
        state
            .store
            .set_integration(
                uid,
                &sluice_store::broker_preference_name(&platform),
                value.as_deref(),
            )
            .await?;
    }
    // A raised cap or a new key: channels waiting on one are tried soon.
    state.engine.wake();
    Ok(Json(brokers_json(&state, uid).await?))
}

#[derive(Deserialize)]
struct UsageQuery {
    #[serde(default)]
    limit: Option<i64>,
}

async fn usage(
    State(state): State<AppState>,
    user: NativeUser,
    Query(q): Query<UsageQuery>,
) -> ApiResult<Json<Value>> {
    let uid = user.id();
    let by_broker = state
        .store
        .broker_usage_since(uid, &sluice_store::month_start())
        .await?;
    let calls = state
        .store
        .broker_calls(uid, q.limit.unwrap_or(50).clamp(1, 500))
        .await?;
    Ok(Json(json!({
        "month": month(),
        "by_broker": by_broker,
        "calls": calls,
    })))
}

/// One cheap call with the user's key: the account's status (free) and,
/// for brokers that need one, the smallest paid call (an Instagram profile).
async fn test_key(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let uid = user.id();
    let registry = state.engine.brokers();
    let broker = registry.get(&id).ok_or_else(ApiError::not_found)?.clone();
    let Some(key) = state.engine.broker_key(uid, &id).await? else {
        return Err(ApiError::new(StatusCode::CONFLICT, "add a key first"));
    };
    let http = state.engine.http().clone();
    let account = broker.account(&http, &key).await;
    let mut out = json!({ "ok": true, "broker": id });
    match &account {
        Ok(status) => out["account"] = json!(status),
        Err(e) => {
            out["ok"] = json!(false);
            out["error"] = json!(e.to_string());
        }
    }
    if account.is_ok()
        && let Some(request) = broker.test_request()
    {
        let chosen = sluice_sources::Chosen {
            broker: broker.clone(),
            key: key.clone(),
        };
        out["request"] = json!(request.describe());
        out["est_cost_usd"] = json!(broker.estimate_usd(&request));
        match state
            .engine
            .broker_call(uid, None, "test", &chosen, request)
            .await
        {
            Ok(o) => {
                out["summary"] = json!(o.data.summary());
                out["cost_usd"] = json!(o.cost_usd);
                out["items"] = json!(o.items);
                out["provider"] = json!(o.provider);
            }
            Err(e) => {
                out["ok"] = json!(false);
                out["error"] = json!(sluice_channels::ChannelError::from(e).to_string());
            }
        }
    } else if let Ok(Some(status)) = &account {
        out["summary"] = json!(match (status.balance_usd, status.free_remaining) {
            (Some(b), _) => format!("Key works; wallet balance ${b:.2}"),
            (_, Some(r)) => format!("Key works; {r} free records left"),
            _ => "Key works".to_owned(),
        });
    } else if account.is_ok() {
        out["summary"] = json!("Key accepted");
    }
    Ok(Json(out))
}

/// The plan of the user's Reddit channels on their Reddit provider, with
/// `adding` (a channel being added) last.
async fn plan_json(
    state: &AppState,
    uid: i64,
    adding: Option<&sluice_channels::RedditConfig>,
) -> ApiResult<Value> {
    let Some(chosen) = state
        .engine
        .choose_broker(uid, Platform::Reddit, sluice_channels::brokered::AUTO)
        .await?
    else {
        return Ok(json!({
            "broker": null,
            "plan": null,
            "message": "No data provider for Reddit yet: add one in Settings → Data providers",
        }));
    };
    let plan = state.engine.reddit_plan(uid, &chosen, adding).await?;
    Ok(json!({
        "broker": chosen.broker.id(),
        "broker_name": chosen.broker.info().name,
        "billing": chosen.broker.info().billing,
        "plan": plan,
    }))
}

async fn get_plan(State(state): State<AppState>, user: NativeUser) -> ApiResult<Json<Value>> {
    Ok(Json(plan_json(&state, user.id(), None).await?))
}

#[derive(Deserialize)]
struct PlanBody {
    spec: ChannelSpec,
}

async fn post_plan(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<PlanBody>,
) -> ApiResult<Json<Value>> {
    let ChannelConfig::Reddit(r) = &body.spec.config else {
        return Err(ApiError::bad_request("the plan covers Reddit channels"));
    };
    Ok(Json(plan_json(&state, user.id(), Some(r)).await?))
}

/// A media copy. The token is the capability (random, unlisted), so this
/// needs no session: `<img>` and `<video>` can load it. Range requests work.
async fn media(
    State(state): State<AppState>,
    Path(token): Path<String>,
    request: Request<Body>,
) -> ApiResult<Response> {
    let store = state.engine.media().ok_or_else(ApiError::not_found)?;
    let path = store.path(&token).ok_or_else(ApiError::not_found)?;
    let row = state
        .store
        .media_by_token(&token)
        .await?
        .ok_or_else(ApiError::not_found)?;
    if let Err(e) = state.store.touch_media(row.id).await {
        tracing::debug!(error = %e, "could not mark a media copy as used");
    }
    let mime = row.mime_type.clone();
    let mut response = tower_http::services::ServeFile::new_with_mime(
        &path,
        &mime.parse().map_err(|_| ApiError::not_found())?,
    )
    .oneshot(request)
    .await
    .map_err(ApiError::internal)?
    .map(Body::new);
    if response.status() == StatusCode::NOT_FOUND {
        return Err(ApiError::not_found());
    }
    let headers = response.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        "private, max-age=2592000, immutable"
            .parse()
            .expect("static header"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        "nosniff".parse().expect("static header"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        "default-src 'none'; sandbox"
            .parse()
            .expect("static header"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        "*".parse().expect("static header"),
    );
    Ok(response.into_response())
}

/// Reads a Reddit channel set aside through the user's data provider.
async fn reactivate(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<crate::native::ChannelJson>> {
    let channel = state.engine.reactivate_reddit(user.id(), id).await?;
    Ok(Json(channel_json(&state, user.id(), &channel).await?))
}

/// Checks the entry's channel again through its provider (one call), which
/// renews expired media addresses of posts still in the channel's window,
/// and returns the entry.
async fn refresh_media(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let uid = user.id();
    let entry = state.store.entry(uid, id).await?;
    let channel = state.store.channel(uid, entry.channel_id).await?;
    let spec = sluice_sources::typed::spec_of(&channel).map_err(ApiError::from)?;
    if spec.config.broker().is_none() {
        return Err(ApiError::bad_request(
            "this entry's media isn't read through a data provider",
        ));
    }
    let outcome = state.engine.refresh_now(&channel).await;
    let entry = state.store.entry(uid, id).await?;
    let mut list = entries_json(&state, std::slice::from_ref(&entry)).await?;
    let error = match outcome {
        sluice_sources::RefreshOutcome::Failed(m) => Some(m),
        _ => None,
    };
    Ok(Json(json!({ "entry": list.remove(0), "error": error })))
}

/// What a lookup candidate of a broker-read kind needs: whether the user
/// has a provider for it, and what the preview (one call) costs.
pub(crate) async fn provider_for(
    state: &AppState,
    uid: i64,
    spec: &ChannelSpec,
) -> ApiResult<Option<Value>> {
    let Some(platform) = spec.kind().broker_platform().and_then(Platform::parse) else {
        return Ok(None);
    };
    let chosen = state
        .engine
        .choose_broker(
            uid,
            platform,
            spec.config
                .broker()
                .unwrap_or(sluice_channels::brokered::AUTO),
        )
        .await?;
    let est = chosen.as_ref().and_then(|c| {
        sluice_brokers::request_for(&spec.config, None)
            .ok()
            .map(|r| c.broker.estimate_usd(&r))
    });
    Ok(Some(json!({
        "platform": platform,
        "available": chosen.is_some(),
        "broker": chosen.as_ref().map(|c| c.broker.id()),
        "broker_name": chosen.as_ref().map(|c| c.broker.info().name),
        "billing": chosen.as_ref().map(|c| c.broker.info().billing),
        "est_cost_usd": est,
        "settings_path": "/settings/providers",
    })))
}
