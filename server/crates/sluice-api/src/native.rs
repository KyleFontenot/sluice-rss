//! Native API (`/api/v1`), built for Tailrace. JSON in and out; errors are
//! `{"error": "..."}`; auth is `Authorization: Bearer <token>`.

use std::collections::{HashMap, HashSet};

use axum::body::Bytes;
use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Deserializer, Serialize};
use sluice_sources::RefreshOutcome;
use sluice_store::{
    Direction, Entry, EntryFilter, EntryOrder, EntryStatus, Feed, FeedUpdate, MarkScope, User,
};

use crate::AppState;
use crate::auth::{self, Authed};
use crate::error::{ApiError, ApiResult};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/auth/login", post(login))
        .route("/auth/logout", post(logout))
        .route("/me", get(me))
        .route("/me/password", post(change_password))
        .route("/tokens", get(list_tokens).post(create_token))
        .route("/tokens/{id}", delete(revoke_token))
        .route("/categories", get(list_categories).post(create_category))
        .route(
            "/categories/{id}",
            axum::routing::patch(rename_category).delete(delete_category),
        )
        .route("/feeds", get(list_feeds).post(create_feed))
        .route("/feeds/refresh", post(refresh_all))
        .route(
            "/feeds/{id}",
            get(get_feed).patch(update_feed).delete(delete_feed),
        )
        .route("/feeds/{id}/refresh", post(refresh_feed))
        // Unauthenticated: web views load icons with <img>, which can't send a token.
        .route("/icons/{id}", get(get_icon))
        .route("/discover", post(discover))
        .route("/entries", get(list_entries))
        .route("/entries/state", post(set_state))
        .route("/entries/mark-read", post(mark_read))
        .route("/saved", post(save_url))
        .route("/entries/{id}", get(get_entry))
        .route("/sync", get(sync))
        .route("/opml", get(export_opml).post(import_opml))
        .merge(crate::curation::router())
        .merge(crate::ai::router())
        // Tailrace runs in a web view (Tauri), whose origin isn't Sluice's.
        .layer(axum::middleware::from_fn(crate::miniflux::cors))
}

/// Authenticated user for native routes.
pub(crate) struct NativeUser(Authed);

impl FromRequestParts<AppState> for NativeUser {
    type Rejection = ApiError;
    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        auth::authenticate(parts, state).await.map(NativeUser)
    }
}

impl NativeUser {
    pub(crate) fn id(&self) -> i64 {
        self.0.user.id
    }
}

// ---- wire types --------------------------------------------------------------

#[derive(Serialize)]
struct UserJson {
    id: i64,
    username: String,
    is_admin: bool,
    created_at: String,
}

impl From<&User> for UserJson {
    fn from(u: &User) -> Self {
        Self {
            id: u.id,
            username: u.username.clone(),
            is_admin: u.is_admin,
            created_at: u.created_at.clone(),
        }
    }
}

#[derive(Serialize)]
pub struct FeedJson {
    id: i64,
    title: String,
    feed_url: String,
    site_url: Option<String>,
    category_id: Option<i64>,
    unread_count: i64,
    disabled: bool,
    last_checked_at: Option<String>,
    next_check_at: Option<String>,
    error_count: i64,
    last_error: Option<String>,
    created_at: String,
    full_text: bool,
    scraper_selector: Option<String>,
    /// `feed`, `saved` (pages saved by URL) or `digest`.
    kind: String,
    /// off, flag or hide; null follows the AI settings.
    ai_triage: Option<String>,
    /// The feed's icon, served at `/api/v1/icons/{icon_id}`.
    icon_id: Option<i64>,
}

fn feed_json(f: &Feed, unread: &HashMap<i64, i64>) -> FeedJson {
    FeedJson {
        id: f.id,
        title: f.display_title().to_owned(),
        feed_url: f.feed_url.clone(),
        site_url: f.site_url.clone(),
        category_id: f.category_id,
        unread_count: unread.get(&f.id).copied().unwrap_or(0),
        disabled: f.disabled,
        last_checked_at: f.last_checked_at.clone(),
        next_check_at: f.next_check_at.clone(),
        error_count: f.error_count,
        last_error: f.last_error.clone(),
        created_at: f.created_at.clone(),
        full_text: f.full_text,
        scraper_selector: f.scraper_selector.clone(),
        kind: f.kind.clone(),
        ai_triage: f.ai_triage.clone(),
        icon_id: f.icon_id,
    }
}

#[derive(Serialize)]
pub(crate) struct EntryJson {
    id: i64,
    feed_id: i64,
    url: String,
    title: String,
    author: Option<String>,
    content: String,
    published_at: String,
    created_at: String,
    changed_at: String,
    status: EntryStatus,
    starred: bool,
    comments_url: Option<String>,
    enclosures: Vec<sluice_store::Enclosure>,
    reading_time: i64,
    /// Why the entry is in the Filtered bin.
    filtered_reason: Option<String>,
    /// Raised by boost rules, lowered by demote rules.
    score: i64,
    /// Whether `content` is the extracted article rather than the feed's text.
    full_text: bool,
    /// Other feeds that carried the same story.
    also_in: Vec<i64>,
    /// When saved for later; null when not on the reading list.
    saved_at: Option<String>,
    /// AI triage verdict, when the entry has been classified.
    ai: Option<AiVerdictJson>,
    /// AI summary, when one was made.
    summary: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct AiVerdictJson {
    verdict: String,
    confidence: f64,
    reason: Option<String>,
}

/// Renders entries with the feeds their duplicates came from.
pub(crate) async fn entries_json(state: &AppState, entries: &[Entry]) -> ApiResult<Vec<EntryJson>> {
    let ids: Vec<i64> = entries.iter().map(|e| e.id).collect();
    let mut sources = state.store.duplicate_sources(&ids).await?;
    Ok(entries
        .iter()
        .map(|e| {
            let mut json = entry_json(e);
            if let Some(mut feeds) = sources.remove(&e.id) {
                feeds.retain(|f| *f != e.feed_id);
                feeds.sort_unstable();
                feeds.dedup();
                json.also_in = feeds;
            }
            json
        })
        .collect())
}

fn entry_json(e: &Entry) -> EntryJson {
    EntryJson {
        id: e.id,
        feed_id: e.feed_id,
        url: e.url.clone(),
        title: e.title.clone(),
        author: e.author.clone(),
        content: e.content.clone(),
        published_at: e.published_at.clone(),
        created_at: e.created_at.clone(),
        changed_at: e.changed_at.clone(),
        status: e.status(),
        starred: e.starred,
        comments_url: e.comments_url.clone(),
        enclosures: e.enclosures(),
        reading_time: e.reading_time(),
        filtered_reason: e.filtered_reason.clone(),
        score: e.score,
        full_text: e.full_text_at.is_some(),
        also_in: Vec::new(),
        saved_at: e.saved_at.clone(),
        ai: e.ai_verdict.clone().map(|verdict| AiVerdictJson {
            verdict,
            confidence: e.ai_confidence.unwrap_or(0.0),
            reason: e.ai_reason.clone().filter(|r| !r.is_empty()),
        }),
        summary: e.summary.clone(),
    }
}

/// Lets a JSON field distinguish "absent" (`None`) from `null` (`Some(None)`).
pub(crate) fn double_option<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

// ---- auth --------------------------------------------------------------------

#[derive(Deserialize)]
struct LoginBody {
    username: String,
    password: String,
    #[serde(default)]
    device_name: Option<String>,
}

async fn login(
    State(state): State<AppState>,
    parts: Parts,
    Json(body): Json<LoginBody>,
) -> ApiResult<Response> {
    let client = auth::client_ip(&parts, state.trust_proxy);
    let user = auth::login(&state, &body.username, &body.password, &client).await?;
    let name = body
        .device_name
        .map(|n| n.trim().to_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "Device".into());
    let (_, token) = auth::issue_token(&state, user.id, &name).await?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "token": token, "user": UserJson::from(&user) })),
    )
        .into_response())
}

async fn logout(State(state): State<AppState>, user: NativeUser) -> ApiResult<StatusCode> {
    if let Some(token_id) = user.0.token_id {
        state.store.revoke_token(user.id(), token_id).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct PasswordBody {
    current_password: String,
    new_password: String,
}

/// Changes the signed-in user's password. The current password is checked
/// like a login (and rate limited the same way); every other device is
/// signed out, the one asking stays signed in.
async fn change_password(
    State(state): State<AppState>,
    parts: Parts,
    user: NativeUser,
    Json(body): Json<PasswordBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let length = body.new_password.chars().count();
    if !(8..=1024).contains(&length) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "the new password must be 8 to 1024 characters",
        ));
    }
    let client = auth::client_ip(&parts, state.trust_proxy);
    auth::login(
        &state,
        &user.0.user.username,
        &body.current_password,
        &client,
    )
    .await
    .map_err(|e| {
        if e.status == StatusCode::UNAUTHORIZED {
            ApiError::new(StatusCode::FORBIDDEN, "the current password is wrong")
        } else {
            e
        }
    })?;
    let password = body.new_password;
    let hash = tokio::task::spawn_blocking(move || sluice_core::auth::hash_password(&password))
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::internal)?;
    state.store.set_password_hash(user.id(), &hash).await?;
    let revoked = state
        .store
        .revoke_other_tokens(user.id(), user.0.token_id)
        .await?;
    Ok(Json(serde_json::json!({ "signed_out_devices": revoked })))
}

async fn me(user: NativeUser) -> Json<UserJson> {
    Json(UserJson::from(&user.0.user))
}

async fn list_tokens(
    State(state): State<AppState>,
    user: NativeUser,
) -> ApiResult<Json<serde_json::Value>> {
    let tokens = state.store.tokens(user.id()).await?;
    let current = user.0.token_id;
    let list: Vec<_> = tokens
        .iter()
        .map(|t| serde_json::json!({ "id": t.id, "name": t.name, "created_at": t.created_at, "last_used_at": t.last_used_at, "current": Some(t.id) == current }))
        .collect();
    Ok(Json(serde_json::json!({ "tokens": list })))
}

#[derive(Deserialize)]
struct TokenBody {
    name: String,
}

async fn create_token(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<TokenBody>,
) -> ApiResult<Response> {
    let name = body.name.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request("name is required"));
    }
    let (id, token) = auth::issue_token(&state, user.id(), name).await?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "id": id, "token": token })),
    )
        .into_response())
}

async fn revoke_token(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    state.store.revoke_token(user.id(), id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- categories --------------------------------------------------------------

async fn list_categories(
    State(state): State<AppState>,
    user: NativeUser,
) -> ApiResult<Json<serde_json::Value>> {
    let list = state.store.categories_with_counts(user.id()).await?;
    Ok(Json(serde_json::json!({ "categories": list })))
}

#[derive(Deserialize)]
struct CategoryBody {
    title: String,
}

async fn create_category(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<CategoryBody>,
) -> ApiResult<Response> {
    if body.title.trim().is_empty() {
        return Err(ApiError::bad_request("title is required"));
    }
    let category = state.store.create_category(user.id(), &body.title).await?;
    Ok((StatusCode::CREATED, Json(category)).into_response())
}

async fn rename_category(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
    Json(body): Json<CategoryBody>,
) -> ApiResult<Json<sluice_store::Category>> {
    if body.title.trim().is_empty() {
        return Err(ApiError::bad_request("title is required"));
    }
    Ok(Json(
        state
            .store
            .rename_category(user.id(), id, &body.title)
            .await?,
    ))
}

async fn delete_category(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    state.store.delete_category(user.id(), id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- feeds -------------------------------------------------------------------

async fn list_feeds(
    State(state): State<AppState>,
    user: NativeUser,
) -> ApiResult<Json<serde_json::Value>> {
    let feeds = state.store.feeds(user.id()).await?;
    let counts = state.store.entry_counts(user.id()).await?;
    let list: Vec<_> = feeds.iter().map(|f| feed_json(f, &counts.unread)).collect();
    Ok(Json(serde_json::json!({ "feeds": list })))
}

async fn get_feed(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<FeedJson>> {
    let feed = state.store.feed(user.id(), id).await?;
    let counts = state.store.entry_counts(user.id()).await?;
    Ok(Json(feed_json(&feed, &counts.unread)))
}

#[derive(Deserialize)]
struct CreateFeedBody {
    url: String,
    #[serde(default)]
    category_id: Option<i64>,
    #[serde(default)]
    title: Option<String>,
}

async fn create_feed(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<CreateFeedBody>,
) -> ApiResult<Response> {
    let feed = state
        .engine
        .subscribe(
            user.id(),
            &body.url,
            body.category_id,
            body.title.as_deref(),
        )
        .await?;
    let counts = state.store.entry_counts(user.id()).await?;
    Ok((StatusCode::CREATED, Json(feed_json(&feed, &counts.unread))).into_response())
}

#[derive(Deserialize)]
struct UpdateFeedBody {
    title: Option<String>,
    feed_url: Option<String>,
    site_url: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    category_id: Option<Option<i64>>,
    disabled: Option<bool>,
    full_text: Option<bool>,
    /// CSS selector for the article body; null clears it.
    #[serde(default, deserialize_with = "double_option")]
    scraper_selector: Option<Option<String>>,
    /// off, flag or hide; null follows the AI settings.
    #[serde(default, deserialize_with = "double_option")]
    ai_triage: Option<Option<String>>,
}

async fn update_feed(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
    Json(body): Json<UpdateFeedBody>,
) -> ApiResult<Json<FeedJson>> {
    let update = FeedUpdate {
        title: body
            .title
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty()),
        feed_url: body.feed_url,
        site_url: body.site_url,
        category_id: body.category_id,
        disabled: body.disabled,
        full_text: body.full_text,
        scraper_selector: body.scraper_selector,
        ai_triage: body.ai_triage,
    };
    if let Some(Some(mode)) = &update.ai_triage
        && !sluice_store::TRIAGE_MODES.contains(&mode.as_str())
    {
        return Err(ApiError::bad_request("ai_triage must be off, flag or hide"));
    }
    if let Some(Some(sel)) = &update.scraper_selector
        && !sel.trim().is_empty()
        && !sluice_sources::extract::valid_selector(sel)
    {
        return Err(ApiError::bad_request(
            "scraper_selector is not a valid CSS selector",
        ));
    }
    let feed = state.store.update_feed(user.id(), id, update).await?;
    let counts = state.store.entry_counts(user.id()).await?;
    Ok(Json(feed_json(&feed, &counts.unread)))
}

async fn delete_feed(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    state.store.delete_feed(user.id(), id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Checks one feed now and reports what happened.
async fn refresh_feed(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<serde_json::Value>> {
    let feed = state.store.feed(user.id(), id).await?;
    let body = match state.engine.refresh_now(&feed).await {
        RefreshOutcome::NotModified => serde_json::json!({ "result": "not_modified" }),
        RefreshOutcome::Updated { inserted, updated } => {
            serde_json::json!({ "result": "updated", "inserted": inserted, "updated": updated })
        }
        RefreshOutcome::Failed(error) => serde_json::json!({ "result": "failed", "error": error }),
    };
    Ok(Json(body))
}

/// A feed icon. Needs no token: icons aren't private and web views load
/// them with `<img>`. An icon's id changes whenever its bytes do, so it can
/// be cached for good.
async fn get_icon(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult<Response> {
    let icon = state.store.icon(id).await?;
    Ok((
        [
            (header::CONTENT_TYPE, icon.mime_type),
            (
                header::CACHE_CONTROL,
                "public, max-age=604800, immutable".to_owned(),
            ),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
            // SVG can carry scripts: never run them on Sluice's origin.
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; style-src 'unsafe-inline'; sandbox".to_owned(),
            ),
        ],
        icon.data,
    )
        .into_response())
}

/// Queues every feed for a check and returns immediately.
async fn refresh_all(State(state): State<AppState>, user: NativeUser) -> ApiResult<StatusCode> {
    state.store.schedule_now(user.id(), None).await?;
    state.engine.wake();
    Ok(StatusCode::ACCEPTED)
}

#[derive(Deserialize)]
struct DiscoverBody {
    url: String,
}

async fn discover(
    State(state): State<AppState>,
    _user: NativeUser,
    Json(body): Json<DiscoverBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let found = state.engine.discover(&body.url).await?;
    let list: Vec<_> = found
        .iter()
        .map(|c| serde_json::json!({ "url": c.url, "title": c.title, "type": c.kind }))
        .collect();
    Ok(Json(serde_json::json!({ "feeds": list })))
}

// ---- entries -----------------------------------------------------------------

#[derive(Deserialize, Default)]
struct EntriesQuery {
    /// Comma-separated: unread, read, removed.
    status: Option<String>,
    starred: Option<bool>,
    /// true: only the reading list; false: leave saved entries out.
    saved: Option<bool>,
    /// true: only the Filtered bin; false: leave filtered entries out.
    filtered: Option<bool>,
    feed_id: Option<i64>,
    category_id: Option<i64>,
    q: Option<String>,
    before_id: Option<i64>,
    after_id: Option<i64>,
    /// published (default), created, changed, id or saved.
    order: Option<String>,
    /// desc (default) or asc.
    direction: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

async fn list_entries(
    State(state): State<AppState>,
    user: NativeUser,
    Query(q): Query<EntriesQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let mut statuses = Vec::new();
    for s in q
        .status
        .as_deref()
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        statuses.push(
            EntryStatus::parse(s)
                .ok_or_else(|| ApiError::bad_request(format!("unknown status {s:?}")))?,
        );
    }
    let order = match q.order.as_deref() {
        None | Some("published") => EntryOrder::Published,
        Some("created") => EntryOrder::Created,
        Some("changed") => EntryOrder::Changed,
        Some("id") => EntryOrder::Id,
        Some("saved") => EntryOrder::Saved,
        Some(other) => return Err(ApiError::bad_request(format!("unknown order {other:?}"))),
    };
    let direction = match q.direction.as_deref() {
        None | Some("desc") => Direction::Desc,
        Some("asc") => Direction::Asc,
        Some(other) => {
            return Err(ApiError::bad_request(format!(
                "unknown direction {other:?}"
            )));
        }
    };
    let filter = EntryFilter {
        statuses,
        starred: q.starred,
        saved: q.saved,
        filtered: q.filtered,
        feed_id: q.feed_id,
        category_id: q.category_id,
        search: q.q,
        before_id: q.before_id,
        after_id: q.after_id,
        order,
        direction,
        limit: Some(q.limit.unwrap_or(100).clamp(1, 1000)),
        offset: q.offset.unwrap_or(0),
        ..EntryFilter::default()
    };
    let (total, entries) = state.store.entries(user.id(), &filter).await?;
    let list = entries_json(&state, &entries).await?;
    Ok(Json(serde_json::json!({ "total": total, "entries": list })))
}

async fn get_entry(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<EntryJson>> {
    let entry = state.store.entry(user.id(), id).await?;
    let mut list = entries_json(&state, std::slice::from_ref(&entry)).await?;
    Ok(Json(list.remove(0)))
}

#[derive(Deserialize)]
struct StateBody {
    ids: Vec<i64>,
    status: Option<EntryStatus>,
    starred: Option<bool>,
    /// Save for later (true) or take off the reading list (false).
    saved: Option<bool>,
}

/// Batch read, star and save changes; built for replaying an offline queue.
async fn set_state(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<StateBody>,
) -> ApiResult<Json<serde_json::Value>> {
    if body.ids.len() > 5000 {
        return Err(ApiError::bad_request("at most 5000 ids per request"));
    }
    let mut changed = state
        .store
        .set_entries_state(user.id(), &body.ids, body.status, body.starred)
        .await?;
    if let Some(saved) = body.saved {
        changed += state.engine.set_saved(user.id(), &body.ids, saved).await?;
    }
    Ok(Json(serde_json::json!({ "changed": changed })))
}

#[derive(Deserialize)]
struct SaveUrlBody {
    url: String,
}

/// Saves any web page for later, from a share sheet or a pasted link.
async fn save_url(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<SaveUrlBody>,
) -> ApiResult<(StatusCode, Json<EntryJson>)> {
    let entry = state.engine.save_url(user.id(), body.url.trim()).await?;
    let mut list = entries_json(&state, std::slice::from_ref(&entry)).await?;
    Ok((StatusCode::CREATED, Json(list.remove(0))))
}

#[derive(Deserialize, Default)]
struct MarkReadBody {
    feed_id: Option<i64>,
    category_id: Option<i64>,
    /// Only entries first seen at or before this time (RFC 3339).
    before: Option<String>,
}

async fn mark_read(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<MarkReadBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let scope = match (body.feed_id, body.category_id) {
        (Some(_), Some(_)) => {
            return Err(ApiError::bad_request(
                "give feed_id or category_id, not both",
            ));
        }
        (Some(id), None) => MarkScope::Feed(id),
        (None, Some(id)) => MarkScope::Category(id),
        (None, None) => MarkScope::All,
    };
    let before = match body.before.as_deref() {
        Some(text) => Some(sluice_core::time::format(
            sluice_core::time::parse(text)
                .ok_or_else(|| ApiError::bad_request("before must be an RFC 3339 time"))?,
        )),
        None => None,
    };
    let changed = state
        .store
        .mark_read(user.id(), scope, before.as_deref())
        .await?;
    Ok(Json(serde_json::json!({ "changed": changed })))
}

// ---- sync --------------------------------------------------------------------

#[derive(Deserialize)]
struct SyncQuery {
    #[serde(default)]
    since: i64,
    limit: Option<i64>,
}

#[derive(Serialize, Default)]
struct Deleted {
    feeds: Vec<i64>,
    categories: Vec<i64>,
    entries: Vec<i64>,
}

/// Delta sync. Returns everything that changed after `since` (a cursor from
/// a previous call; 0 for a first sync), with current objects for upserts
/// and ids for deletions. Repeat with the returned cursor while `has_more`.
async fn sync(
    State(state): State<AppState>,
    user: NativeUser,
    Query(q): Query<SyncQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let limit = q.limit.unwrap_or(1000).clamp(1, 5000);
    // Tombstones older than the floor are gone: an older cursor may have
    // missed deletions, so the client must start over from 0.
    if q.since > 0 && q.since < state.store.tombstone_floor().await? {
        return Ok(Json(serde_json::json!({ "reset": true })));
    }
    let changes = state
        .store
        .changes_since(user.id(), q.since.max(0), limit)
        .await?;
    let has_more = i64::try_from(changes.len()).unwrap_or(i64::MAX) == limit;
    let cursor = changes.last().map_or(q.since.max(0), |c| c.seq);

    // Only the latest change per object matters.
    let mut latest: HashMap<(String, i64), String> = HashMap::new();
    for c in &changes {
        latest.insert((c.object_type.clone(), c.object_id), c.op.clone());
    }
    let mut deleted = Deleted::default();
    let mut upsert: HashMap<&str, HashSet<i64>> = HashMap::new();
    for ((kind, id), op) in &latest {
        if op == "delete" {
            match kind.as_str() {
                "feed" => deleted.feeds.push(*id),
                "category" => deleted.categories.push(*id),
                _ => deleted.entries.push(*id),
            }
        } else {
            upsert.entry(kind.as_str()).or_default().insert(*id);
        }
    }

    let uid = user.id();
    let mut feeds = Vec::new();
    if let Some(ids) = upsert.get("feed") {
        let counts = state.store.entry_counts(uid).await?;
        feeds = state
            .store
            .feeds(uid)
            .await?
            .iter()
            .filter(|f| ids.contains(&f.id))
            .map(|f| feed_json(f, &counts.unread))
            .collect();
    }
    let mut categories = Vec::new();
    if let Some(ids) = upsert.get("category") {
        categories = state
            .store
            .categories(uid)
            .await?
            .into_iter()
            .filter(|c| ids.contains(&c.id))
            .collect();
    }
    let mut entries = Vec::new();
    if let Some(ids) = upsert.get("entry") {
        let filter = EntryFilter {
            ids: Some(ids.iter().copied().collect()),
            statuses: vec![EntryStatus::Unread, EntryStatus::Read, EntryStatus::Removed],
            order: EntryOrder::Id,
            direction: Direction::Asc,
            ..EntryFilter::default()
        };
        let (_, found) = state.store.entries(uid, &filter).await?;
        // Removed entries (read and pruned, filtered, duplicates) leave the
        // client's view, so they are reported as deletions.
        let (removed, visible): (Vec<Entry>, Vec<Entry>) = found
            .into_iter()
            .partition(|e| e.status() == EntryStatus::Removed);
        deleted.entries.extend(removed.iter().map(|e| e.id));
        entries = entries_json(&state, &visible).await?;
    }
    // A first sync has nothing to delete.
    if q.since <= 0 {
        deleted = Deleted::default();
    }
    for list in [
        &mut deleted.feeds,
        &mut deleted.categories,
        &mut deleted.entries,
    ] {
        list.sort_unstable();
    }

    Ok(Json(serde_json::json!({
        "reset": false,
        "cursor": cursor,
        "has_more": has_more,
        "categories": categories,
        "feeds": feeds,
        "entries": entries,
        "deleted": deleted,
    })))
}

// ---- OPML --------------------------------------------------------------------

async fn export_opml(State(state): State<AppState>, user: NativeUser) -> ApiResult<Response> {
    let text = state.engine.export_opml(user.id()).await?;
    Ok(([(header::CONTENT_TYPE, "text/x-opml; charset=utf-8")], text).into_response())
}

async fn import_opml(
    State(state): State<AppState>,
    user: NativeUser,
    body: Bytes,
) -> ApiResult<Json<serde_json::Value>> {
    let text =
        std::str::from_utf8(&body).map_err(|_| ApiError::bad_request("OPML must be UTF-8"))?;
    let report = state.engine.import_opml(user.id(), text).await?;
    Ok(Json(serde_json::json!({
        "created": report.created,
        "already_subscribed": report.already_subscribed,
        "invalid": report.invalid,
    })))
}
