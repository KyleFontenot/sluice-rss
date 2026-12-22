//! Miniflux-compatible API (`/v1`), so existing Miniflux clients work with
//! Sluice. Follows the Miniflux API reference: errors are
//! `{"error_message": "..."}`, updates answer 201, list sorting defaults to
//! ascending, and auth is `X-Auth-Token` or HTTP Basic.
//!
//! Sluice features Miniflux has no notion of (triage, budgets, digests) are
//! simply reflected in what these endpoints return.
//!
//! Miniflux "feeds" are Sluice channels and its "categories" are Sluice
//! Feeds. A Miniflux feed has exactly one category: a channel's is its home
//! Feed, or the user's first Feed when the channel is in none. Category
//! views (feeds, entries, counts, mark as read) cover the channels whose
//! category that is, so every channel shows up in exactly one category.

use std::collections::HashMap;

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{FromRequestParts, Path, RawQuery, State};
use axum::http::request::Parts;
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use serde::Deserialize;
use serde_json::{Value, json};
use sluice_store::{
    Channel, ChannelUpdate, Direction, Entry, EntryFilter, EntryOrder, EntryStatus, Feed,
    FeedInput, MarkScope,
};

use crate::AppState;
use crate::auth;
use crate::error::ApiError;
use crate::params::{Params, unix_to_stored};

/// Miniflux version Sluice reports. Clients use it to decide which endpoints exist.
const COMPAT_VERSION: &str = "2.2.0";
/// Go's zero time, which Miniflux sends for timestamps that were never set.
const ZERO_TIME: &str = "0001-01-01T00:00:00Z";

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/me", get(me))
        .route("/version", get(version))
        .route("/users/{id}/mark-all-as-read", put(mark_user_read))
        .route("/feeds", get(list_feeds).post(create_feed))
        .route("/feeds/counters", get(counters))
        .route("/feeds/refresh", put(refresh_all))
        .route(
            "/feeds/{id}",
            get(get_feed).put(update_feed).delete(delete_feed),
        )
        .route("/feeds/{id}/refresh", put(refresh_feed))
        .route("/feeds/{id}/icon", get(feed_icon))
        .route("/feeds/{id}/mark-all-as-read", put(mark_feed_read))
        .route("/feeds/{id}/entries", get(feed_entries))
        .route("/feeds/{id}/entries/{entry_id}", get(feed_entry))
        .route("/categories", get(list_categories).post(create_category))
        .route(
            "/categories/{id}",
            put(update_category).delete(delete_category),
        )
        .route("/categories/{id}/feeds", get(category_feeds))
        .route("/categories/{id}/entries", get(category_entries))
        .route("/categories/{id}/entries/{entry_id}", get(category_entry))
        .route("/categories/{id}/mark-all-as-read", put(mark_category_read))
        .route("/categories/{id}/refresh", put(refresh_category))
        .route("/entries", get(list_entries).put(update_entries))
        .route("/entries/ids", get(entry_ids))
        .route("/entries/{id}", get(get_entry))
        .route("/entries/{id}/bookmark", put(toggle_star))
        .route("/entries/{id}/star", put(toggle_star))
        .route("/entries/{id}/fetch-content", get(fetch_content))
        .route("/entries/{id}/save", post(save_entry))
        .route("/icons/{id}", get(icon_by_id))
        .route("/discover", post(discover))
        .route("/export", get(export))
        .route("/import", post(import))
        .fallback(not_found)
        .layer(axum::middleware::from_fn(cors))
}

// ---- errors and auth ---------------------------------------------------------

/// Miniflux error format.
pub struct MfError(ApiError);

impl From<ApiError> for MfError {
    fn from(e: ApiError) -> Self {
        Self(e)
    }
}
impl From<sluice_store::StoreError> for MfError {
    fn from(e: sluice_store::StoreError) -> Self {
        Self(e.into())
    }
}
impl From<sluice_sources::SubscribeError> for MfError {
    fn from(e: sluice_sources::SubscribeError) -> Self {
        Self(e.into())
    }
}

impl IntoResponse for MfError {
    fn into_response(self) -> Response {
        let message = if self.0.status == StatusCode::UNAUTHORIZED {
            "access unauthorized".to_owned()
        } else {
            self.0.message
        };
        let mut res = (self.0.status, Json(json!({ "error_message": message }))).into_response();
        if self.0.status == StatusCode::UNAUTHORIZED {
            res.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Basic realm=\"Restricted\""),
            );
        }
        res
    }
}

type MfResult<T> = Result<T, MfError>;

fn bad(message: &str) -> MfError {
    MfError(ApiError::bad_request(message))
}

struct MfUser(sluice_store::User);

impl FromRequestParts<AppState> for MfUser {
    type Rejection = MfError;
    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, MfError> {
        Ok(MfUser(auth::authenticate(parts, state).await?.user))
    }
}

/// Browser clients from any origin may call the API: it authenticates with
/// headers, never cookies, so allowing every origin exposes nothing.
pub(crate) async fn cors(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let preflight = req.method() == Method::OPTIONS;
    let mut res = if preflight {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(req).await
    };
    let h = res.headers_mut();
    h.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    h.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE, OPTIONS"),
    );
    h.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("X-Auth-Token, Authorization, Content-Type, Accept"),
    );
    if preflight {
        h.insert(
            header::ACCESS_CONTROL_MAX_AGE,
            HeaderValue::from_static("3600"),
        );
    }
    res
}

async fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "404 page not found").into_response()
}

fn created<T: IntoResponse>(body: T) -> Response {
    (StatusCode::CREATED, body).into_response()
}

// ---- wire format -------------------------------------------------------------

fn category_json(c: &Feed) -> Value {
    json!({ "id": c.id, "title": c.title, "user_id": c.user_id, "hide_globally": false })
}

/// Looks up categories (Feeds) and feeds (channels) while rendering.
struct Lookup {
    /// In the user's order; the first is where channels in no Feed show up.
    categories: Vec<Feed>,
    feeds: HashMap<i64, Channel>,
}

impl Lookup {
    async fn load(state: &AppState, user_id: i64) -> MfResult<Self> {
        let mut categories = state.store.feeds(user_id).await?;
        if categories.is_empty() {
            categories.push(state.store.default_feed(user_id).await?);
        }
        let feeds = state
            .store
            .channels(user_id)
            .await?
            .into_iter()
            .map(|f| (f.id, f))
            .collect();
        Ok(Self { categories, feeds })
    }

    /// A channel's one category: its home Feed, else the first Feed.
    fn category_id(&self, f: &Channel) -> i64 {
        f.home_feed_id
            .filter(|id| self.categories.iter().any(|c| c.id == *id))
            .unwrap_or(self.categories[0].id)
    }

    fn category(&self, f: &Channel) -> Value {
        let id = self.category_id(f);
        match self.categories.iter().find(|c| c.id == id) {
            Some(c) => category_json(c),
            None => json!({ "id": 0, "title": "", "user_id": f.user_id, "hide_globally": false }),
        }
    }

    /// Channels whose category is `category_id`.
    fn in_category(&self, category_id: i64) -> Vec<&Channel> {
        self.feeds
            .values()
            .filter(|f| self.category_id(f) == category_id)
            .collect()
    }

    fn feed(&self, f: &Channel) -> Value {
        json!({
            "id": f.id,
            "user_id": f.user_id,
            "feed_url": f.feed_url,
            "site_url": f.site_url.clone().unwrap_or_default(),
            "title": f.display_title(),
            "description": "",
            "language": "",
            "checked_at": f.last_checked_at.clone().unwrap_or_else(|| ZERO_TIME.into()),
            "next_check_at": f.next_check_at.clone().unwrap_or_else(|| ZERO_TIME.into()),
            "etag_header": f.etag.clone().unwrap_or_default(),
            "last_modified_header": f.last_modified.clone().unwrap_or_default(),
            "parsing_error_message": f.last_error.clone().unwrap_or_default(),
            "parsing_error_count": f.error_count,
            "scraper_rules": f.scraper_selector.clone().unwrap_or_default(),
            "rewrite_rules": "",
            "urlrewrite_rules": "",
            "blocklist_rules": "",
            "keeplist_rules": "",
            "block_filter_entry_rules": "",
            "keep_filter_entry_rules": "",
            "user_agent": "",
            "cookie": "",
            "username": "",
            "password": "",
            "proxy_url": "",
            "disabled": f.disabled,
            "no_media_player": false,
            "ignore_http_cache": false,
            "allow_self_signed_certificates": false,
            "fetch_via_proxy": false,
            "hide_globally": false,
            "disable_http2": false,
            "crawler": f.full_text,
            "ignore_entry_updates": false,
            "category": self.category(f),
            "icon": icon_ref(f),
        })
    }

    fn entry(&self, e: &Entry) -> Value {
        let feed = self.feeds.get(&e.channel_id).map_or_else(
            || json!({ "id": e.channel_id }),
            |f| {
                json!({
                    "id": f.id,
                    "user_id": f.user_id,
                    "title": f.display_title(),
                    "feed_url": f.feed_url,
                    "site_url": f.site_url.clone().unwrap_or_default(),
                    "category": self.category(f),
                    "icon": icon_ref(f),
                })
            },
        );
        let enclosures: Vec<Value> = e
            .enclosures()
            .iter()
            .enumerate()
            .map(|(i, enc)| {
                json!({
                    "id": e.id * 1000 + i64::try_from(i).unwrap_or(0),
                    "user_id": e.user_id,
                    "entry_id": e.id,
                    "url": enc.url,
                    "mime_type": enc.mime_type,
                    "size": enc.size,
                    "media_progression": 0,
                })
            })
            .collect();
        json!({
            "id": e.id,
            "user_id": e.user_id,
            "feed_id": e.channel_id,
            // Miniflux has no "removed" state visible to clients.
            "status": if e.status() == EntryStatus::Read { "read" } else { "unread" },
            "hash": sluice_core::auth::sha256_hex(&e.guid),
            // Social posts have no title; Miniflux clients need one.
            "title": sluice_sources::social::title_for_clients(&e.title, &e.content, &e.url),
            "url": e.url,
            "comments_url": e.comments_url.clone().unwrap_or_default(),
            "published_at": e.published_at,
            "created_at": e.created_at,
            "changed_at": e.changed_at,
            "content": e.content,
            "author": e.author.clone().unwrap_or_default(),
            "share_code": "",
            "starred": e.starred,
            "reading_time": e.reading_time(),
            "language": "",
            "enclosures": enclosures,
            "tags": [],
            "feed": feed,
        })
    }
}

fn user_json(u: &sluice_store::User) -> Value {
    json!({
        "id": u.id,
        "username": u.username,
        "is_admin": u.is_admin,
        "theme": "system_serif",
        "language": "en_US",
        "timezone": "UTC",
        "entry_sorting_direction": "desc",
        "entry_sorting_order": "published_at",
        "categories_sorting_order": "alphabetical",
        "entries_per_page": 100,
        "keyboard_shortcuts": true,
        "show_reading_time": true,
        "entry_swipe": true,
        "mark_read_on_view": true,
        "mark_read_on_media_player_completion": false,
        "always_open_external_links": false,
        "open_external_links_in_new_tab": true,
        "default_reading_speed": 265,
        "cjk_reading_speed": 500,
        "media_playback_rate": 1,
        "default_home_page": "unread",
        "display_mode": "standalone",
        "gesture_nav": "tap",
        "stylesheet": "",
        "custom_js": "",
        "external_font_hosts": "",
        "block_filter_entry_rules": "",
        "keep_filter_entry_rules": "",
        "google_id": "",
        "openid_connect_id": "",
        "last_login_at": null,
    })
}

// ---- user and version --------------------------------------------------------

async fn me(MfUser(user): MfUser) -> Json<Value> {
    Json(user_json(&user))
}

async fn version() -> Json<Value> {
    Json(json!({
        "version": COMPAT_VERSION,
        "commit": format!("sluice-{}", sluice_core::VERSION),
        "build_date": "",
        "go_version": "",
        "compiler": "rustc",
        "arch": std::env::consts::ARCH,
        "os": std::env::consts::OS,
    }))
}

async fn mark_user_read(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    Path(id): Path<i64>,
) -> MfResult<StatusCode> {
    if id != user.id {
        return Err(MfError(ApiError::new(
            StatusCode::FORBIDDEN,
            "access forbidden",
        )));
    }
    state.store.mark_read(user.id, MarkScope::All, None).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- feeds -------------------------------------------------------------------

async fn list_feeds(State(state): State<AppState>, MfUser(user): MfUser) -> MfResult<Json<Value>> {
    let lookup = Lookup::load(&state, user.id).await?;
    let mut feeds: Vec<&Channel> = lookup.feeds.values().collect();
    // Miniflux lists feeds with errors first, then by title.
    feeds.sort_by_key(|f| (f.error_count == 0, f.display_title().to_lowercase()));
    Ok(Json(Value::Array(
        feeds.into_iter().map(|f| lookup.feed(f)).collect(),
    )))
}

async fn get_feed(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    Path(id): Path<i64>,
) -> MfResult<Json<Value>> {
    let lookup = Lookup::load(&state, user.id).await?;
    let feed = lookup
        .feeds
        .get(&id)
        .ok_or(MfError(ApiError::not_found()))?;
    Ok(Json(lookup.feed(feed)))
}

async fn counters(State(state): State<AppState>, MfUser(user): MfUser) -> MfResult<Json<Value>> {
    let counts = state.store.entry_counts(user.id).await?;
    let map = |m: &HashMap<i64, i64>| -> Value {
        m.iter()
            .filter(|(_, n)| **n > 0)
            .map(|(k, v)| (k.to_string(), json!(v)))
            .collect::<serde_json::Map<_, _>>()
            .into()
    };
    Ok(Json(
        json!({ "reads": map(&counts.read), "unreads": map(&counts.unread) }),
    ))
}

#[derive(Deserialize)]
struct CreateFeedBody {
    feed_url: String,
    #[serde(default)]
    category_id: Option<i64>,
}

async fn create_feed(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    Json(body): Json<CreateFeedBody>,
) -> MfResult<Response> {
    // Every Miniflux feed has a category: the user's first one by default.
    let category_id = match body.category_id.filter(|id| *id > 0) {
        Some(id) => id,
        None => state.store.default_feed(user.id).await?.id,
    };
    let feed = state
        .engine
        .subscribe(user.id, &body.feed_url, &[category_id], None)
        .await?;
    Ok(created(Json(json!({ "feed_id": feed.id }))))
}

#[derive(Deserialize, Default)]
struct UpdateFeedBody {
    feed_url: Option<String>,
    site_url: Option<String>,
    title: Option<String>,
    category_id: Option<i64>,
    disabled: Option<bool>,
    /// Miniflux's name for full-text fetching.
    crawler: Option<bool>,
    scraper_rules: Option<String>,
}

async fn update_feed(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    Path(id): Path<i64>,
    Json(body): Json<UpdateFeedBody>,
) -> MfResult<Response> {
    for (field, value) in [
        ("feed_url", &body.feed_url),
        ("site_url", &body.site_url),
        ("title", &body.title),
    ] {
        if value.as_deref().is_some_and(|v| v.trim().is_empty()) {
            return Err(bad(&format!("{field} must not be empty")));
        }
    }
    let update = ChannelUpdate {
        title: body.title,
        feed_url: body.feed_url,
        site_url: body.site_url,
        disabled: body.disabled,
        full_text: body.crawler,
        scraper_selector: body
            .scraper_rules
            .map(|s| Some(s).filter(|s| !s.trim().is_empty())),
        ai_triage: None,
    };
    if let Some(Some(sel)) = &update.scraper_selector
        && !sluice_sources::extract::valid_selector(sel)
    {
        return Err(bad("invalid scraper rules"));
    }
    state.store.channel(user.id, id).await?;
    // Changing the category moves the channel's home Feed; its other Feeds stay.
    if let Some(category_id) = body.category_id.filter(|id| *id > 0) {
        state.store.feed(user.id, category_id).await?;
        let lookup = Lookup::load(&state, user.id).await?;
        let current = lookup.feeds.get(&id).map(|f| lookup.category_id(f));
        let channel = state.store.channel(user.id, id).await?;
        if current != Some(category_id) || channel.home_feed_id != Some(category_id) {
            state.store.move_home_feed(user.id, id, category_id).await?;
        }
    }
    state.store.update_channel(user.id, id, update).await?;
    let lookup = Lookup::load(&state, user.id).await?;
    let feed = lookup
        .feeds
        .get(&id)
        .ok_or(MfError(ApiError::not_found()))?;
    Ok(created(Json(lookup.feed(feed))))
}

async fn delete_feed(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    Path(id): Path<i64>,
) -> MfResult<StatusCode> {
    state.store.delete_channel(user.id, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn refresh_all(State(state): State<AppState>, MfUser(user): MfUser) -> MfResult<StatusCode> {
    state.store.schedule_now(user.id, None).await?;
    state.engine.wake();
    Ok(StatusCode::NO_CONTENT)
}

/// Synchronous, as in Miniflux.
async fn refresh_feed(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    Path(id): Path<i64>,
) -> MfResult<StatusCode> {
    let channel = state.store.channel(user.id, id).await?;
    if let sluice_sources::RefreshOutcome::Failed(message) = state.engine.refresh(&channel).await {
        return Err(MfError(ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            message,
        )));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn refresh_category(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    Path(id): Path<i64>,
) -> MfResult<StatusCode> {
    state.store.feed(user.id, id).await?;
    let lookup = Lookup::load(&state, user.id).await?;
    for channel in lookup.in_category(id) {
        state.store.schedule_now(user.id, Some(channel.id)).await?;
    }
    state.engine.wake();
    Ok(StatusCode::NO_CONTENT)
}

/// A feed's `icon` field; `icon_id` 0 when it has none, as in Miniflux.
fn icon_ref(f: &Channel) -> Value {
    json!({ "feed_id": f.id, "icon_id": f.icon_id.unwrap_or(0), "external_icon_id": "" })
}

/// An icon as Miniflux returns it: `data` is `<mime type>;base64,<bytes>`.
async fn icon_json(state: &AppState, id: i64) -> MfResult<Json<Value>> {
    use base64::Engine as _;
    let icon = state.store.icon(id).await.map_err(|e| match e {
        sluice_store::StoreError::NotFound => no_icon(),
        other => other.into(),
    })?;
    let data = base64::engine::general_purpose::STANDARD.encode(&icon.data);
    Ok(Json(json!({
        "id": icon.id,
        "mime_type": icon.mime_type,
        "data": format!("{};base64,{data}", icon.mime_type),
    })))
}

fn no_icon() -> MfError {
    MfError(ApiError::new(
        StatusCode::NOT_FOUND,
        "this feed doesn't have any icon",
    ))
}

async fn feed_icon(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    Path(id): Path<i64>,
) -> MfResult<Json<Value>> {
    let channel = state.store.channel(user.id, id).await?;
    let icon_id = channel.icon_id.ok_or_else(no_icon)?;
    icon_json(&state, icon_id).await
}

async fn icon_by_id(
    State(state): State<AppState>,
    MfUser(_): MfUser,
    Path(id): Path<i64>,
) -> MfResult<Json<Value>> {
    icon_json(&state, id).await
}

async fn mark_feed_read(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    Path(id): Path<i64>,
) -> MfResult<StatusCode> {
    state.store.channel(user.id, id).await?;
    state
        .store
        .mark_read(user.id, MarkScope::Channel(id), None)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- categories --------------------------------------------------------------

async fn list_categories(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    RawQuery(q): RawQuery,
) -> MfResult<Json<Value>> {
    let params = Params::from_query(q.as_deref());
    let lookup = Lookup::load(&state, user.id).await?;
    if params.bool("counts") == Some(true) {
        let unread = state.store.entry_counts(user.id).await?.unread;
        return Ok(Json(Value::Array(
            lookup
                .categories
                .iter()
                .map(|c| {
                    let feeds = lookup.in_category(c.id);
                    let total_unread: i64 = feeds
                        .iter()
                        .map(|f| unread.get(&f.id).copied().unwrap_or(0))
                        .sum();
                    json!({ "id": c.id, "title": c.title, "user_id": c.user_id, "hide_globally": false,
                            "feed_count": feeds.len(), "total_unread": total_unread })
                })
                .collect(),
        )));
    }
    Ok(Json(Value::Array(
        lookup.categories.iter().map(category_json).collect(),
    )))
}

#[derive(Deserialize)]
struct CategoryBody {
    title: Option<String>,
}

async fn create_category(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    Json(body): Json<CategoryBody>,
) -> MfResult<Response> {
    let title = body.title.unwrap_or_default();
    if title.trim().is_empty() {
        return Err(bad("the title is mandatory"));
    }
    let c = state
        .store
        .create_feed(
            user.id,
            FeedInput {
                title: Some(title),
                ..FeedInput::default()
            },
        )
        .await?;
    Ok(created(Json(category_json(&c))))
}

async fn update_category(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    Path(id): Path<i64>,
    Json(body): Json<CategoryBody>,
) -> MfResult<Response> {
    let c = match body.title.filter(|t| !t.trim().is_empty()) {
        Some(title) => state.store.rename_feed(user.id, id, &title).await?,
        None => state.store.feed(user.id, id).await?,
    };
    Ok(created(Json(category_json(&c))))
}

/// Unlike Miniflux, which deletes the feeds too, Sluice deletes only the
/// Feed: its channels stay (in their other Feeds, or shown under the first
/// category). Losing subscriptions to a client tidying up is worse. The last
/// category can't be deleted (409).
async fn delete_category(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    Path(id): Path<i64>,
) -> MfResult<StatusCode> {
    state.store.delete_feed(user.id, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn category_feeds(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    Path(id): Path<i64>,
) -> MfResult<Json<Value>> {
    state.store.feed(user.id, id).await?;
    let lookup = Lookup::load(&state, user.id).await?;
    let mut feeds = lookup.in_category(id);
    feeds.sort_by_key(|f| f.display_title().to_lowercase());
    Ok(Json(Value::Array(
        feeds.into_iter().map(|f| lookup.feed(f)).collect(),
    )))
}

async fn mark_category_read(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    Path(id): Path<i64>,
) -> MfResult<StatusCode> {
    state.store.feed(user.id, id).await?;
    let lookup = Lookup::load(&state, user.id).await?;
    let channels = lookup.in_category(id).iter().map(|f| f.id).collect();
    state
        .store
        .mark_read(user.id, MarkScope::Channels(channels), None)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- entries -----------------------------------------------------------------

/// A filter built from Miniflux query parameters, and the category asked
/// for (resolved to channels by [`render_entries`]).
struct MfFilter {
    filter: EntryFilter,
    category_id: Option<i64>,
}

/// Builds a filter from Miniflux query parameters. Bad status/order/direction
/// are 400s; other unparseable values are ignored, as Miniflux does.
fn entry_filter(params: &Params, max_limit: i64) -> MfResult<MfFilter> {
    let mut filter = EntryFilter::default();
    for s in params.all("status") {
        filter.statuses.push(match s {
            "unread" => EntryStatus::Unread,
            "read" => EntryStatus::Read,
            "removed" => EntryStatus::Removed,
            _ => return Err(bad("invalid entry status")),
        });
    }
    filter.order = match params.get("order") {
        None | Some("published_at") => EntryOrder::Published,
        Some("id") => EntryOrder::Id,
        Some("created_at") => EntryOrder::Created,
        Some("changed_at") => EntryOrder::Changed,
        // Accepted for compatibility; these sort by publication time.
        Some("status" | "category_title" | "category_id" | "title" | "author") => {
            EntryOrder::Published
        }
        Some(_) => return Err(bad("invalid sorting order")),
    };
    filter.direction = match params.get("direction") {
        None | Some("asc") => Direction::Asc,
        Some("desc") => Direction::Desc,
        Some(_) => return Err(bad("invalid sorting direction")),
    };
    filter.limit = Some(match params.int("limit") {
        Some(n) if n > 0 => n.min(max_limit),
        Some(0) => max_limit,
        _ => 100.min(max_limit),
    });
    filter.offset = params.int("offset").unwrap_or(0).max(0);
    filter.starred = params.bool("starred");
    filter.channel_id = params.int("feed_id").filter(|id| *id > 0);
    let category_id = params.int("category_id").filter(|id| *id > 0);
    filter.search = params.get("search").map(str::to_owned);
    filter.before_id = params.int("before_entry_id").filter(|id| *id > 0);
    filter.after_id = params.int("after_entry_id").filter(|id| *id > 0);
    filter.published_before = params
        .int("published_before")
        .or(params.int("before"))
        .and_then(unix_to_stored);
    filter.published_after = params
        .int("published_after")
        .or(params.int("after"))
        .and_then(unix_to_stored);
    filter.changed_before = params.int("changed_before").and_then(unix_to_stored);
    filter.changed_after = params.int("changed_after").and_then(unix_to_stored);
    Ok(MfFilter {
        filter,
        category_id,
    })
}

/// Checks the feed and category asked for and narrows the filter to the
/// category's channels.
async fn resolve_filter(
    state: &AppState,
    user_id: i64,
    lookup: &Lookup,
    f: MfFilter,
) -> MfResult<EntryFilter> {
    let mut filter = f.filter;
    if let Some(id) = filter.channel_id
        && state.store.channel(user_id, id).await.is_err()
    {
        return Err(bad("invalid feed ID"));
    }
    if let Some(id) = f.category_id {
        if !lookup.categories.iter().any(|c| c.id == id) {
            return Err(bad("invalid category ID"));
        }
        filter.channel_ids = Some(lookup.in_category(id).iter().map(|c| c.id).collect());
    }
    Ok(filter)
}

async fn render_entries(state: &AppState, user_id: i64, f: MfFilter) -> MfResult<Json<Value>> {
    let lookup = Lookup::load(state, user_id).await?;
    let filter = resolve_filter(state, user_id, &lookup, f).await?;
    let (total, entries) = state.store.entries(user_id, &filter).await?;
    Ok(Json(
        json!({ "total": total, "entries": entries.iter().map(|e| lookup.entry(e)).collect::<Vec<_>>() }),
    ))
}

async fn list_entries(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    RawQuery(q): RawQuery,
) -> MfResult<Json<Value>> {
    let filter = entry_filter(&Params::from_query(q.as_deref()), 1000)?;
    render_entries(&state, user.id, filter).await
}

async fn feed_entries(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    Path(id): Path<i64>,
    RawQuery(q): RawQuery,
) -> MfResult<Json<Value>> {
    let mut filter = entry_filter(&Params::from_query(q.as_deref()), 1000)?;
    filter.filter.channel_id = Some(id);
    render_entries(&state, user.id, filter).await
}

async fn category_entries(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    Path(id): Path<i64>,
    RawQuery(q): RawQuery,
) -> MfResult<Json<Value>> {
    let mut filter = entry_filter(&Params::from_query(q.as_deref()), 1000)?;
    filter.category_id = Some(id);
    render_entries(&state, user.id, filter).await
}

async fn entry_ids(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    RawQuery(q): RawQuery,
) -> MfResult<Json<Value>> {
    let params = Params::from_query(q.as_deref());
    let lookup = Lookup::load(&state, user.id).await?;
    let mf = entry_filter(&params, 10_000)?;
    let mut filter = resolve_filter(&state, user.id, &lookup, mf).await?;
    if params.get("order").is_none() {
        filter.order = EntryOrder::Id;
    }
    if params.get("direction").is_none() {
        filter.direction = Direction::Desc;
    }
    if params.get("limit").is_none() {
        filter.limit = Some(10_000);
    }
    let (total, _) = state
        .store
        .entries(
            user.id,
            &EntryFilter {
                limit: Some(0),
                ..filter.clone()
            },
        )
        .await?;
    let ids: Vec<i64> = state
        .store
        .entry_ids(user.id, &filter)
        .await?
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    Ok(Json(json!({ "total": total, "entry_ids": ids })))
}

async fn one_entry(
    state: &AppState,
    user_id: i64,
    id: i64,
    check: impl Fn(&Entry, &Lookup) -> bool,
) -> MfResult<Json<Value>> {
    let entry = state.store.entry(user_id, id).await?;
    let lookup = Lookup::load(state, user_id).await?;
    if entry.status() == EntryStatus::Removed || !check(&entry, &lookup) {
        return Err(MfError(ApiError::not_found()));
    }
    Ok(Json(lookup.entry(&entry)))
}

async fn get_entry(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    Path(id): Path<i64>,
) -> MfResult<Json<Value>> {
    one_entry(&state, user.id, id, |_, _| true).await
}

async fn feed_entry(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    Path((feed_id, id)): Path<(i64, i64)>,
) -> MfResult<Json<Value>> {
    one_entry(&state, user.id, id, |e, _| e.channel_id == feed_id).await
}

async fn category_entry(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    Path((cat_id, id)): Path<(i64, i64)>,
) -> MfResult<Json<Value>> {
    one_entry(&state, user.id, id, |e, l| {
        l.feeds.get(&e.channel_id).map(|f| l.category_id(f)) == Some(cat_id)
    })
    .await
}

#[derive(Deserialize)]
struct UpdateEntriesBody {
    #[serde(default)]
    entry_ids: Vec<i64>,
    status: Option<String>,
    starred: Option<bool>,
}

async fn update_entries(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    Json(body): Json<UpdateEntriesBody>,
) -> MfResult<StatusCode> {
    if body.entry_ids.is_empty() {
        return Err(bad("the list of entries cannot be empty"));
    }
    let status = match body.status.as_deref() {
        None => None,
        Some("read") => Some(EntryStatus::Read),
        Some("unread") => Some(EntryStatus::Unread),
        Some("removed") => Some(EntryStatus::Removed),
        Some(_) => return Err(bad("invalid entry status")),
    };
    if status.is_none() && body.starred.is_none() {
        return Err(bad("you must specify a status or starred"));
    }
    state
        .store
        .set_entries_state(user.id, &body.entry_ids, status, body.starred)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn toggle_star(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    Path(id): Path<i64>,
) -> MfResult<StatusCode> {
    let entry = state.store.entry(user.id, id).await?;
    state
        .store
        .set_entries_state(user.id, &[id], None, Some(!entry.starred))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Miniflux sends the entry to third-party services here; Sluice puts it on
/// its own reading list instead.
async fn save_entry(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    Path(id): Path<i64>,
) -> MfResult<StatusCode> {
    state.store.entry(user.id, id).await?;
    state.engine.set_saved(user.id, &[id], true).await?;
    Ok(StatusCode::ACCEPTED)
}

/// Fetches the original article. Miniflux only stores it with
/// `update_content=true`; Sluice always keeps it, since that's what a reader
/// asking for it wants next time too. When the page has nothing better, the
/// stored content is returned.
async fn fetch_content(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    Path(id): Path<i64>,
) -> MfResult<Json<Value>> {
    let entry = match state.engine.full_text(user.id, id).await {
        Ok(entry) => entry,
        Err(sluice_sources::FullTextError::Store(e)) => return Err(e.into()),
        Err(e) => {
            tracing::debug!(entry_id = id, error = %e, "full text unavailable");
            state.store.entry(user.id, id).await?
        }
    };
    Ok(Json(
        json!({ "content": entry.content, "reading_time": entry.reading_time() }),
    ))
}

// ---- discovery and OPML ------------------------------------------------------

#[derive(Deserialize)]
struct DiscoverBody {
    url: String,
}

async fn discover(
    State(state): State<AppState>,
    MfUser(_): MfUser,
    Json(body): Json<DiscoverBody>,
) -> MfResult<Json<Value>> {
    let found = state
        .engine
        .discover(&body.url)
        .await
        .map_err(|e| match e {
            sluice_sources::SubscribeError::Fetch(sluice_sources::FetchError::InvalidUrl(_)) => {
                bad("Invalid site URL.")
            }
            other => MfError(other.into()),
        })?;
    if found.is_empty() {
        return Err(MfError(ApiError::new(
            StatusCode::NOT_FOUND,
            "no subscription found",
        )));
    }
    Ok(Json(Value::Array(
        found.iter().map(|c| json!({ "title": c.title.clone().unwrap_or_default(), "url": c.url, "type": c.kind })).collect(),
    )))
}

async fn export(State(state): State<AppState>, MfUser(user): MfUser) -> MfResult<Response> {
    let text = state.engine.export_opml(user.id).await?;
    Ok(([(header::CONTENT_TYPE, "text/xml; charset=utf-8")], text).into_response())
}

async fn import(
    State(state): State<AppState>,
    MfUser(user): MfUser,
    body: Bytes,
) -> MfResult<Response> {
    let text = std::str::from_utf8(&body).map_err(|_| bad("invalid OPML"))?;
    let report = state
        .engine
        .import_opml(user.id, text)
        .await
        .map_err(|e| bad(&e.to_string()))?;
    let skipped: Vec<Value> = report
        .invalid
        .iter()
        .map(|u| json!({ "feed_url": u, "error": "invalid URL" }))
        .collect();
    Ok(created(Json(json!({
        "message": "Feeds imported successfully",
        "created": report.created,
        "existing": report.already_subscribed,
        "skipped": skipped,
    }))))
}
