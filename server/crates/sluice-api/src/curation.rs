//! Native API endpoints for curation: rules, the Filtered bin, full text,
//! retention and the feed catalog. Merged into `/api/v1`.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use sluice_sources::{catalog, rules};
use sluice_store::{EntryFilter, EntryStatus, Ingest, NewRule, Retention, RetentionScope, Rule};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::native::{EntryJson, NativeUser, entries_json};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/entries/{id}/fetch-content", post(fetch_content))
        .route("/entries/{id}/rescue", post(rescue))
        .route("/rules", get(list_rules).post(create_rule))
        .route("/rules/test", post(test_rule))
        .route(
            "/rules/{id}",
            axum::routing::patch(update_rule).delete(delete_rule),
        )
        .route("/rules/{id}/run", post(run_rule))
        .route(
            "/retention",
            get(get_user_retention).put(put_user_retention),
        )
        .route(
            "/channels/{id}/retention",
            get(get_channel_retention).put(put_channel_retention),
        )
        .route("/catalog", get(catalog))
        .route("/catalog/suggestions", get(suggestions))
}

// ---- entries -----------------------------------------------------------------

/// Fetches the full article now and stores it as the entry's content.
async fn fetch_content(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<EntryJson>> {
    let entry = state.engine.full_text(user.id(), id).await?;
    let mut list = entries_json(&state, std::slice::from_ref(&entry)).await?;
    Ok(Json(list.remove(0)))
}

/// Takes an entry out of the Filtered bin, as unread.
async fn rescue(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<EntryJson>> {
    let before = state.store.entry(user.id(), id).await?;
    state.store.rescue_entry(user.id(), id).await?;
    // Rescuing something the AI hid teaches it about this feed.
    if before
        .filtered_reason
        .as_deref()
        .is_some_and(|r| r.starts_with("AI:"))
    {
        state.store.add_feedback(user.id(), &before, "keep").await?;
        state
            .store
            .set_ai_verdict(id, "keep", 1.0, "Your verdict", None)
            .await?;
    }
    let entry = state.store.entry(user.id(), id).await?;
    let mut list = entries_json(&state, std::slice::from_ref(&entry)).await?;
    Ok(Json(list.remove(0)))
}

// ---- rules -------------------------------------------------------------------

#[derive(Deserialize, Default)]
struct RuleBody {
    name: Option<String>,
    enabled: Option<bool>,
    #[serde(default, deserialize_with = "crate::native::double_option")]
    channel_id: Option<Option<i64>>,
    #[serde(default, deserialize_with = "crate::native::double_option")]
    feed_id: Option<Option<i64>>,
    field: Option<String>,
    match_type: Option<String>,
    pattern: Option<String>,
    action: Option<String>,
    position: Option<i64>,
}

impl RuleBody {
    /// Applies the body over `base` (an existing rule, or defaults) and validates.
    fn merge(self, base: NewRule) -> ApiResult<NewRule> {
        let rule = NewRule {
            name: self.name.map(|n| n.trim().to_owned()).unwrap_or(base.name),
            enabled: self.enabled.unwrap_or(base.enabled),
            channel_id: self.channel_id.unwrap_or(base.channel_id),
            feed_id: self.feed_id.unwrap_or(base.feed_id),
            field: self.field.unwrap_or(base.field),
            match_type: self.match_type.unwrap_or(base.match_type),
            pattern: self.pattern.unwrap_or(base.pattern),
            action: self.action.unwrap_or(base.action),
            position: self.position.unwrap_or(base.position),
        };
        if rule.channel_id.is_some() && rule.feed_id.is_some() {
            return Err(ApiError::bad_request(
                "a rule applies to a channel or a feed, not both",
            ));
        }
        rules::validate(&rule.field, &rule.match_type, &rule.pattern, &rule.action)?;
        Ok(rule)
    }
}

fn blank_rule() -> NewRule {
    NewRule {
        name: String::new(),
        enabled: true,
        channel_id: None,
        feed_id: None,
        field: "title".into(),
        match_type: "contains".into(),
        pattern: String::new(),
        action: String::new(),
        position: 0,
    }
}

fn editable(r: &Rule) -> NewRule {
    NewRule {
        name: r.name.clone(),
        enabled: r.enabled,
        channel_id: r.channel_id,
        feed_id: r.feed_id,
        field: r.field.clone(),
        match_type: r.match_type.clone(),
        pattern: r.pattern.clone(),
        action: r.action.clone(),
        position: r.position,
    }
}

async fn list_rules(State(state): State<AppState>, user: NativeUser) -> ApiResult<Json<Value>> {
    Ok(Json(
        json!({ "rules": state.store.rules(user.id()).await? }),
    ))
}

async fn create_rule(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<RuleBody>,
) -> ApiResult<(StatusCode, Json<Rule>)> {
    let mut rule = body.merge(blank_rule())?;
    if rule.name.is_empty() {
        rule.name = format!("{} {} \"{}\"", rule.action, rule.field, rule.pattern);
    }
    let created = state.store.create_rule(user.id(), &rule).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn update_rule(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
    Json(body): Json<RuleBody>,
) -> ApiResult<Json<Rule>> {
    let existing = state.store.rule(user.id(), id).await?;
    let rule = body.merge(editable(&existing))?;
    Ok(Json(state.store.update_rule(user.id(), id, &rule).await?))
}

async fn delete_rule(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    state.store.delete_rule(user.id(), id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Recent entries a rule would act on, newest first, with what it would do.
async fn matching(
    state: &AppState,
    user_id: i64,
    rule: Rule,
    days: i64,
    limit: usize,
) -> ApiResult<Vec<(sluice_store::Entry, Ingest)>> {
    let compiled = rules::compile(vec![rule]);
    let feed_ids = state.store.feed_ids_by_channel(user_id).await?;
    let filter = EntryFilter {
        statuses: vec![EntryStatus::Unread, EntryStatus::Read],
        created_after: Some(sluice_core::time::format(
            sluice_core::time::now() - chrono::Duration::days(days.clamp(1, 365)),
        )),
        limit: Some(5000),
        ..EntryFilter::default()
    };
    let (_, entries) = state.store.entries(user_id, &filter).await?;
    let mut hits = Vec::new();
    for e in entries {
        let subject = rules::Subject {
            channel_id: e.channel_id,
            feed_ids: feed_ids.get(&e.channel_id).map_or(&[], Vec::as_slice),
            title: &e.title,
            author: e.author.as_deref().unwrap_or(""),
            url: &e.url,
            content: &e.content,
        };
        let mut ingest = Ingest::default();
        if rules::apply(&compiled, &subject, &mut ingest).matched > 0 {
            hits.push((e, ingest));
            if hits.len() >= limit {
                break;
            }
        }
    }
    Ok(hits)
}

#[derive(Deserialize)]
struct TestBody {
    #[serde(flatten)]
    rule: RuleBody,
    /// How far back to look; default 30 days.
    days: Option<i64>,
}

/// Previews a rule against recent entries without saving or applying it.
async fn test_rule(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<TestBody>,
) -> ApiResult<Json<Value>> {
    let mut base = blank_rule();
    base.action = "mark_read".into();
    let r = body.rule.merge(base)?;
    let rule = Rule {
        id: 0,
        name: "test".into(),
        enabled: true,
        channel_id: r.channel_id,
        feed_id: r.feed_id,
        field: r.field,
        match_type: r.match_type,
        pattern: r.pattern,
        action: r.action,
        position: 0,
        created_at: String::new(),
    };
    let hits = matching(&state, user.id(), rule, body.days.unwrap_or(30), 50).await?;
    let list: Vec<Value> = hits
        .iter()
        .map(|(e, _)| {
            json!({
                "id": e.id, "channel_id": e.channel_id,
                // Social posts have no title: the start of their text.
                "title": sluice_sources::social::title_for_clients(&e.title, &e.content, &e.url),
                "is_social": e.social, "published_at": e.published_at,
            })
        })
        .collect();
    Ok(Json(json!({ "count": list.len(), "entries": list })))
}

#[derive(Deserialize, Default)]
struct RunBody {
    days: Option<i64>,
}

/// Applies a saved rule to entries already stored (unread and read, first
/// seen in the last `days`, default 30). New entries get rules automatically.
async fn run_rule(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
    body: Option<Json<RunBody>>,
) -> ApiResult<Json<Value>> {
    let mut rule = state.store.rule(user.id(), id).await?;
    rule.enabled = true;
    let days = body.and_then(|Json(b)| b.days).unwrap_or(30);
    let hits = matching(&state, user.id(), rule, days, usize::MAX).await?;
    for (entry, ingest) in &hits {
        state
            .store
            .apply_ingest(user.id(), entry.id, ingest)
            .await?;
    }
    Ok(Json(json!({ "matched": hits.len() })))
}

// ---- retention ---------------------------------------------------------------

async fn retention_json(
    state: &AppState,
    user_id: i64,
    scope: RetentionScope,
) -> ApiResult<Json<Value>> {
    let policy = state.store.retention(user_id, scope).await?;
    let effective = match scope {
        RetentionScope::Channel(id) => {
            let channel = state.store.channel(user_id, id).await?;
            state.store.effective_retention(&channel).await?
        }
        RetentionScope::User => policy.or(Retention::DEFAULT),
    };
    Ok(Json(json!({ "policy": policy, "effective": effective })))
}

async fn put_retention(
    state: &AppState,
    user_id: i64,
    scope: RetentionScope,
    policy: Retention,
) -> ApiResult<Json<Value>> {
    state
        .store
        .set_retention(user_id, scope, policy)
        .await
        .map_err(|e| match e {
            sluice_store::StoreError::Conflict(m) => ApiError::bad_request(m),
            other => other.into(),
        })?;
    retention_json(state, user_id, scope).await
}

async fn get_user_retention(
    State(state): State<AppState>,
    user: NativeUser,
) -> ApiResult<Json<Value>> {
    retention_json(&state, user.id(), RetentionScope::User).await
}

async fn put_user_retention(
    State(state): State<AppState>,
    user: NativeUser,
    Json(policy): Json<Retention>,
) -> ApiResult<Json<Value>> {
    put_retention(&state, user.id(), RetentionScope::User, policy).await
}

async fn get_channel_retention(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    retention_json(&state, user.id(), RetentionScope::Channel(id)).await
}

async fn put_channel_retention(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
    Json(policy): Json<Retention>,
) -> ApiResult<Json<Value>> {
    put_retention(&state, user.id(), RetentionScope::Channel(id), policy).await
}

// ---- catalog -----------------------------------------------------------------

#[derive(Deserialize, Default)]
struct CatalogQuery {
    topic: Option<String>,
    q: Option<String>,
}

async fn subscriptions(
    state: &AppState,
    user_id: i64,
) -> ApiResult<Vec<(String, Option<String>, i64)>> {
    let starred = state.store.starred_counts(user_id).await?;
    Ok(state
        .store
        .channels(user_id)
        .await?
        .into_iter()
        .filter(sluice_store::Channel::is_fetched)
        .map(|c| {
            let n = starred.get(&c.id).copied().unwrap_or(0);
            (c.feed_url, c.site_url, n)
        })
        .collect())
}

/// Browse and search the bundled catalog. Each feed says whether you already
/// have it as a channel; subscribing is an ordinary `POST /channels` with
/// its `feed_url`.
async fn catalog(
    State(state): State<AppState>,
    user: NativeUser,
    Query(q): Query<CatalogQuery>,
) -> ApiResult<Json<Value>> {
    let c = catalog::bundled();
    let subs = subscriptions(&state, user.id()).await?;
    let subs: Vec<catalog::Subscribed<'_>> = subs
        .iter()
        .map(|(feed_url, site_url, starred)| catalog::Subscribed {
            feed_url,
            site_url: site_url.as_deref(),
            starred: *starred,
        })
        .collect();
    let have = c.subscribed_keys(&subs);
    let feeds: Vec<Value> = c
        .search(q.topic.as_deref(), q.q.as_deref())
        .into_iter()
        .map(|f| {
            let mut v = json!(f);
            v["subscribed"] = json!(have.contains(&catalog::url_key(&f.feed_url)));
            v
        })
        .collect();
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for f in &c.feeds {
        *counts.entry(f.topic.as_str()).or_default() += 1;
    }
    let topics: Vec<Value> = c
        .topics
        .iter()
        .map(|t| json!({ "id": t.id, "title": t.title, "group": t.group, "feed_count": counts.get(t.id.as_str()).copied().unwrap_or(0) }))
        .collect();
    Ok(Json(json!({
        "version": c.version,
        "updated": c.updated,
        "topics": topics,
        "feeds": feeds,
    })))
}

#[derive(Deserialize, Default)]
struct SuggestionsQuery {
    limit: Option<usize>,
}

/// "More like what you read", from the tags of channels you follow and star from.
async fn suggestions(
    State(state): State<AppState>,
    user: NativeUser,
    Query(q): Query<SuggestionsQuery>,
) -> ApiResult<Json<Value>> {
    let subs = subscriptions(&state, user.id()).await?;
    let subs: Vec<catalog::Subscribed<'_>> = subs
        .iter()
        .map(|(feed_url, site_url, starred)| catalog::Subscribed {
            feed_url,
            site_url: site_url.as_deref(),
            starred: *starred,
        })
        .collect();
    let list = catalog::bundled().suggestions(&subs, q.limit.unwrap_or(20).clamp(1, 100));
    Ok(Json(json!({ "suggestions": list })))
}
