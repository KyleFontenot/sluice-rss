//! Google Reader-compatible API, as implemented by FreshRSS and Miniflux, for
//! clients such as Reeder, NetNewsWire and FeedMe.
//!
//! Login: `POST /accounts/ClientLogin` with `Email` and `Passwd`, answered
//! with `SID=/LSID=/Auth=` lines; afterwards `Authorization: GoogleLogin auth=<token>`.
//! The token is an ordinary Sluice API token.
//!
//! Stream ids: `user/-/state/com.google/{reading-list,starred,read}`,
//! `feed/<id or url>` (a Sluice channel), `user/-/label/<title>` (a Sluice
//! Feed; a channel in several Feeds has several labels). `user/<anything>/`
//! is treated as `user/-/`. Item ids are accepted in the long form
//! (`tag:google.com,2005:reader/item/<hex>`), as decimal, or as bare hex.

use axum::Router;
use axum::body::Bytes;
use axum::extract::{FromRequestParts, Path, RawQuery, State};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Value, json};
use std::collections::HashMap;

use sluice_store::{
    Channel, ChannelUpdate, Direction, Entry, EntryFilter, EntryOrder, EntryStatus, Feed,
    MarkScope, User,
};

use crate::AppState;
use crate::auth;
use crate::error::ApiError;
use crate::params::{Params, stored_to_micros, unix_to_stored};

const READING_LIST: &str = "user/-/state/com.google/reading-list";
const STARRED: &str = "user/-/state/com.google/starred";
const READ: &str = "user/-/state/com.google/read";
const KEPT_UNREAD: &str = "user/-/state/com.google/kept-unread";
const LABEL_PREFIX: &str = "user/-/label/";
const ITEM_PREFIX: &str = "tag:google.com,2005:reader/item/";

pub fn router() -> Router<AppState> {
    let api = Router::new()
        .route("/token", get(token).post(token))
        .route("/user-info", get(user_info))
        .route("/subscription/list", get(subscription_list))
        .route("/subscription/edit", post(subscription_edit))
        .route("/subscription/quickadd", post(quickadd))
        .route("/subscription/export", get(export))
        .route("/subscription/import", post(import))
        .route("/tag/list", get(tag_list))
        .route("/unread-count", get(unread_count))
        .route("/stream/items/ids", get(item_ids).post(item_ids))
        .route(
            "/stream/items/contents",
            get(item_contents).post(item_contents),
        )
        .route("/stream/contents", get(stream_contents))
        .route("/stream/contents/{*stream}", get(stream_contents_path))
        .route("/edit-tag", post(edit_tag))
        .route("/mark-all-as-read", post(mark_all_read))
        .route("/rename-tag", post(rename_tag))
        .route("/disable-tag", post(disable_tag))
        .fallback(|| async { (StatusCode::NOT_FOUND, "Not found") });
    Router::new()
        .route(
            "/accounts/ClientLogin",
            get(client_login).post(client_login),
        )
        .nest("/reader/api/0", api)
}

// ---- errors, auth, params ----------------------------------------------------

/// Google Reader errors are plain text.
pub struct GrError(ApiError);

impl<E: Into<ApiError>> From<E> for GrError {
    fn from(e: E) -> Self {
        Self(e.into())
    }
}

impl IntoResponse for GrError {
    fn into_response(self) -> Response {
        let mut res = (self.0.status, self.0.message).into_response();
        if self.0.status == StatusCode::UNAUTHORIZED {
            res.headers_mut()
                .insert("google-bad-token", HeaderValue::from_static("true"));
        }
        res
    }
}

type GrResult<T> = Result<T, GrError>;

fn bad(message: &str) -> GrError {
    GrError(ApiError::bad_request(message))
}

struct GrUser(User);

impl FromRequestParts<AppState> for GrUser {
    type Rejection = GrError;
    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, GrError> {
        auth::authenticate(parts, state)
            .await
            .map(|a| GrUser(a.user))
            .map_err(|_| GrError(ApiError::new(StatusCode::UNAUTHORIZED, "Unauthorized!")))
    }
}

/// Query string and form body together; clients put parameters in either.
fn params(query: Option<&str>, body: &[u8]) -> Params {
    let mut p = Params::from_query(query);
    if let Ok(text) = std::str::from_utf8(body) {
        p.extend(Params::parse(text));
    }
    p
}

fn ok() -> Response {
    ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], "OK").into_response()
}

fn json_response(v: Value) -> Response {
    axum::Json(v).into_response()
}

/// Treats `user/<anything>/...` as `user/-/...`.
fn normalize_stream(s: &str) -> String {
    let s = s.trim();
    if let Some(rest) = s.strip_prefix("user/")
        && let Some((_, tail)) = rest.split_once('/')
    {
        return format!("user/-/{tail}");
    }
    s.to_owned()
}

fn parse_item_id(raw: &str) -> Option<i64> {
    let raw = raw.trim();
    if let Some(hex) = raw.strip_prefix(ITEM_PREFIX) {
        return u64::from_str_radix(hex, 16)
            .ok()
            .and_then(|n| i64::try_from(n).ok());
    }
    if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) && !raw.starts_with('0') {
        return raw.parse().ok();
    }
    u64::from_str_radix(raw, 16)
        .ok()
        .and_then(|n| i64::try_from(n).ok())
}

fn long_item_id(id: i64) -> String {
    format!("{ITEM_PREFIX}{id:016x}")
}

/// What a stream id selects.
enum Stream {
    All,
    Starred,
    Read,
    Channel(i64),
    /// A Sluice Feed.
    Label(i64),
}

async fn resolve_stream(state: &AppState, user_id: i64, raw: &str) -> GrResult<Stream> {
    let s = normalize_stream(raw);
    match s.as_str() {
        READING_LIST => return Ok(Stream::All),
        STARRED => return Ok(Stream::Starred),
        READ => return Ok(Stream::Read),
        _ => {}
    }
    if let Some(feed) = s.strip_prefix("feed/") {
        if let Ok(id) = feed.parse::<i64>() {
            state.store.channel(user_id, id).await?;
            return Ok(Stream::Channel(id));
        }
        return match state.store.channel_by_url(user_id, feed).await? {
            Some(c) => Ok(Stream::Channel(c.id)),
            None => Err(GrError(ApiError::not_found())),
        };
    }
    if let Some(label) = s.strip_prefix(LABEL_PREFIX) {
        return feed_by_label(state, user_id, label)
            .await
            .map(|f| Stream::Label(f.id));
    }
    Err(bad("unsupported stream"))
}

async fn feed_by_label(state: &AppState, user_id: i64, label: &str) -> GrResult<Feed> {
    state
        .store
        .feed_by_title(user_id, label)
        .await?
        .ok_or(GrError(ApiError::not_found()))
}

/// Builds a filter from stream-list parameters: s, xt, it, n, c, r, ot, nt.
async fn stream_filter(
    state: &AppState,
    user_id: i64,
    stream: &str,
    p: &Params,
) -> GrResult<EntryFilter> {
    let mut f = EntryFilter {
        order: EntryOrder::Published,
        direction: if p.get("r") == Some("o") {
            Direction::Asc
        } else {
            Direction::Desc
        },
        limit: Some(p.int("n").unwrap_or(20).clamp(1, 10_000)),
        offset: p.get("c").and_then(|c| c.parse().ok()).unwrap_or(0),
        ..EntryFilter::default()
    };
    match resolve_stream(state, user_id, stream).await? {
        Stream::All => {}
        Stream::Starred => f.starred = Some(true),
        Stream::Read => f.statuses = vec![EntryStatus::Read],
        Stream::Channel(id) => f.channel_id = Some(id),
        Stream::Label(id) => f.feed_id = Some(id),
    }
    for xt in p.all("xt") {
        match normalize_stream(xt).as_str() {
            READ => f.statuses = vec![EntryStatus::Unread],
            STARRED => f.starred = Some(false),
            _ => {}
        }
    }
    for it in p.all("it") {
        match normalize_stream(it).as_str() {
            READ => f.statuses = vec![EntryStatus::Read],
            STARRED => f.starred = Some(true),
            _ => {}
        }
    }
    f.created_after = p.int("ot").filter(|t| *t > 0).and_then(unix_to_stored);
    f.created_before = p.int("nt").filter(|t| *t > 0).and_then(unix_to_stored);
    Ok(f)
}

// ---- login and user ----------------------------------------------------------

async fn client_login(
    State(state): State<AppState>,
    parts: Parts,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> GrResult<Response> {
    let p = params(q.as_deref(), &body);
    let (Some(email), Some(password)) = (p.get("Email"), p.get("Passwd")) else {
        return Err(GrError(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "Unauthorized!",
        )));
    };
    let client = auth::client_ip(&parts, state.trust_proxy);
    let user = auth::login(&state, email, password, &client)
        .await
        .map_err(|e| {
            if e.status == StatusCode::TOO_MANY_REQUESTS {
                GrError(e)
            } else {
                GrError(ApiError::new(StatusCode::UNAUTHORIZED, "Unauthorized!"))
            }
        })?;
    let (_, token) = auth::issue_token(&state, user.id, "Google Reader client").await?;
    if p.get("output") == Some("json") {
        return Ok(json_response(
            json!({ "SID": token, "LSID": token, "Auth": token }),
        ));
    }
    Ok((
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        format!("SID={token}\nLSID={token}\nAuth={token}\n"),
    )
        .into_response())
}

/// Token for write requests (`T`). Sluice relies on the Authorization header
/// and does not check `T`, as Miniflux doesn't.
async fn token(GrUser(user): GrUser) -> Response {
    let t = format!(
        "{:Z<57}",
        sluice_core::auth::sha256_hex(&format!("sluice-t-{}", user.id))[..40].to_owned()
    );
    ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], t).into_response()
}

async fn user_info(GrUser(user): GrUser) -> Response {
    json_response(json!({
        "userId": user.id.to_string(),
        "userName": user.username,
        "userProfileId": user.id.to_string(),
        "userEmail": user.username,
    }))
}

// ---- subscriptions and tags --------------------------------------------------

fn label(f: &Feed) -> Value {
    json!({ "id": format!("{LABEL_PREFIX}{}", f.title), "label": f.title, "type": "folder" })
}

/// The labels (Feeds) of each channel.
struct Labels {
    feeds: Vec<Feed>,
    by_channel: HashMap<i64, Vec<i64>>,
}

impl Labels {
    async fn load(state: &AppState, user_id: i64) -> GrResult<Self> {
        Ok(Self {
            feeds: state.store.feeds(user_id).await?,
            by_channel: state.store.feed_ids_by_channel(user_id).await?,
        })
    }

    fn of(&self, channel_id: i64) -> impl Iterator<Item = &Feed> {
        self.by_channel
            .get(&channel_id)
            .into_iter()
            .flatten()
            .filter_map(|id| self.feeds.iter().find(|f| f.id == *id))
    }
}

async fn subscription_list(
    State(state): State<AppState>,
    GrUser(user): GrUser,
) -> GrResult<Response> {
    let labels = Labels::load(&state, user.id).await?;
    let channels = state.store.channels(user.id).await?;
    let subs: Vec<Value> = channels
        .iter()
        .map(|f| {
            let cats: Vec<Value> = labels.of(f.id).map(label).collect();
            json!({
                "id": format!("feed/{}", f.id),
                "title": f.display_title(),
                "categories": cats,
                "url": f.feed_url,
                "htmlUrl": f.site_url.clone().unwrap_or_default(),
                // Absolute, so only when the public base URL is known.
                "iconUrl": match (&state.base_url, f.icon_id) {
                    (Some(base), Some(id)) => format!("{base}/api/v1/icons/{id}"),
                    _ => String::new(),
                },
            })
        })
        .collect();
    Ok(json_response(json!({ "subscriptions": subs })))
}

async fn subscription_edit(
    State(state): State<AppState>,
    GrUser(user): GrUser,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> GrResult<Response> {
    let p = params(q.as_deref(), &body);
    let streams = p.all("s");
    let title = p.get("t").map(str::trim).filter(|t| !t.is_empty());
    // Labels to add (created when new) and to remove, as Feeds.
    let mut add = Vec::new();
    for a in p.all("a") {
        if let Some(name) = normalize_stream(a).strip_prefix(LABEL_PREFIX)
            && !name.trim().is_empty()
        {
            add.push(state.store.feed_by_title_or_create(user.id, name).await?.id);
        }
    }
    let mut remove = Vec::new();
    for r in p.all("r") {
        if let Some(name) = normalize_stream(r).strip_prefix(LABEL_PREFIX)
            && let Some(feed) = state.store.feed_by_title(user.id, name).await?
        {
            remove.push(feed.id);
        }
    }
    if streams.is_empty() {
        return Err(bad("missing stream"));
    }

    match p.get("ac") {
        Some("subscribe") => {
            for s in &streams {
                let url = s.strip_prefix("feed/").unwrap_or(s);
                match state.engine.subscribe(user.id, url, &add, title).await {
                    Ok(_) => {}
                    Err(sluice_sources::SubscribeError::AlreadySubscribed(id)) if id > 0 => {
                        for feed_id in &add {
                            state.store.add_to_feed(user.id, *feed_id, id).await?;
                        }
                    }
                    Err(sluice_sources::SubscribeError::AlreadySubscribed(_)) => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }
        Some("unsubscribe") => {
            for s in &streams {
                match resolve_stream(&state, user.id, s).await? {
                    Stream::Channel(id) => state.store.delete_channel(user.id, id).await?,
                    _ => return Err(bad("not a feed stream")),
                }
            }
        }
        Some("edit") => {
            // Adding a label puts the channel in that Feed, removing one takes
            // it out (the channel stays); its other labels are untouched.
            for s in &streams {
                let Stream::Channel(id) = resolve_stream(&state, user.id, s).await? else {
                    return Err(bad("not a feed stream"));
                };
                for feed_id in &add {
                    state.store.add_to_feed(user.id, *feed_id, id).await?;
                }
                for feed_id in remove.iter().filter(|f| !add.contains(f)) {
                    match state.store.remove_from_feed(user.id, *feed_id, id).await {
                        Ok(()) | Err(sluice_store::StoreError::NotFound) => {}
                        Err(e) => return Err(e.into()),
                    }
                }
                if let Some(title) = title {
                    let update = ChannelUpdate {
                        title: Some(title.to_owned()),
                        ..ChannelUpdate::default()
                    };
                    state.store.update_channel(user.id, id, update).await?;
                }
            }
        }
        _ => return Err(bad("unknown action")),
    }
    Ok(ok())
}

async fn quickadd(
    State(state): State<AppState>,
    GrUser(user): GrUser,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> GrResult<Response> {
    let p = params(q.as_deref(), &body);
    let Some(input) = p.get("quickadd") else {
        return Err(bad("missing quickadd"));
    };
    let url = input.strip_prefix("feed/").unwrap_or(input);
    let feed = match state.engine.subscribe(user.id, url, &[], None).await {
        Ok(f) => f,
        Err(sluice_sources::SubscribeError::AlreadySubscribed(id)) if id > 0 => {
            state.store.channel(user.id, id).await?
        }
        Err(e) => {
            return Ok(json_response(
                json!({ "numResults": 0, "error": e.to_string() }),
            ));
        }
    };
    Ok(json_response(json!({
        "numResults": 1,
        "query": feed.feed_url,
        "streamId": format!("feed/{}", feed.id),
        "streamName": feed.display_title(),
    })))
}

async fn export(State(state): State<AppState>, GrUser(user): GrUser) -> GrResult<Response> {
    let text = state.engine.export_opml(user.id).await?;
    Ok((
        [(header::CONTENT_TYPE, "application/xml; charset=utf-8")],
        text,
    )
        .into_response())
}

async fn import(
    State(state): State<AppState>,
    GrUser(user): GrUser,
    body: Bytes,
) -> GrResult<Response> {
    let text = std::str::from_utf8(&body).map_err(|_| bad("invalid OPML"))?;
    state
        .engine
        .import_opml(user.id, text)
        .await
        .map_err(|e| bad(&e.to_string()))?;
    Ok(ok())
}

async fn tag_list(State(state): State<AppState>, GrUser(user): GrUser) -> GrResult<Response> {
    let mut tags = vec![json!({ "id": STARRED }), json!({ "id": READING_LIST })];
    tags.extend(
        state
            .store
            .feeds(user.id)
            .await?
            .iter()
            .map(|f| json!({ "id": format!("{LABEL_PREFIX}{}", f.title), "type": "folder" })),
    );
    Ok(json_response(json!({ "tags": tags })))
}

async fn unread_count(State(state): State<AppState>, GrUser(user): GrUser) -> GrResult<Response> {
    let stats = state.store.unread_stats(user.id).await?;
    let labels = Labels::load(&state, user.id).await?;
    let mut counts = Vec::new();
    let mut total = 0;
    let mut newest_overall = 0;
    // A channel in several Feeds counts in each of its labels.
    let mut by_label: HashMap<i64, (i64, i64)> = HashMap::new();
    for (channel_id, count, newest) in &stats {
        let newest = stored_to_micros(newest);
        total += count;
        newest_overall = newest_overall.max(newest);
        counts.push(json!({ "id": format!("feed/{channel_id}"), "count": count, "newestItemTimestampUsec": newest.to_string() }));
        for feed in labels.of(*channel_id) {
            let e = by_label.entry(feed.id).or_default();
            e.0 += count;
            e.1 = e.1.max(newest);
        }
    }
    for f in &labels.feeds {
        if let Some((count, newest)) = by_label.get(&f.id) {
            counts.push(json!({ "id": format!("{LABEL_PREFIX}{}", f.title), "count": count, "newestItemTimestampUsec": newest.to_string() }));
        }
    }
    counts.push(json!({ "id": READING_LIST, "count": total, "newestItemTimestampUsec": newest_overall.to_string() }));
    Ok(json_response(
        json!({ "max": total.max(1000), "unreadcounts": counts }),
    ))
}

async fn rename_tag(
    State(state): State<AppState>,
    GrUser(user): GrUser,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> GrResult<Response> {
    let p = params(q.as_deref(), &body);
    let (Some(src), Some(dest)) = (
        p.get("s").map(normalize_stream),
        p.get("dest").map(normalize_stream),
    ) else {
        return Err(bad("s and dest are required"));
    };
    let (Some(old), Some(new)) = (
        src.strip_prefix(LABEL_PREFIX),
        dest.strip_prefix(LABEL_PREFIX),
    ) else {
        return Err(bad("only labels can be renamed"));
    };
    if new.trim().is_empty() {
        return Err(bad("empty destination"));
    }
    let feed = feed_by_label(&state, user.id, old).await?;
    state.store.rename_feed(user.id, feed.id, new).await?;
    Ok(ok())
}

async fn disable_tag(
    State(state): State<AppState>,
    GrUser(user): GrUser,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> GrResult<Response> {
    let p = params(q.as_deref(), &body);
    for s in p.all("s") {
        let s = normalize_stream(s);
        let Some(name) = s.strip_prefix(LABEL_PREFIX) else {
            return Err(bad("only labels can be removed"));
        };
        // Deletes the Feed; its channels stay. The last Feed can't go (409).
        let feed = feed_by_label(&state, user.id, name).await?;
        state.store.delete_feed(user.id, feed.id).await?;
    }
    Ok(ok())
}

// ---- items -------------------------------------------------------------------

async fn item_ids(
    State(state): State<AppState>,
    GrUser(user): GrUser,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> GrResult<Response> {
    let p = params(q.as_deref(), &body);
    let stream = p.get("s").unwrap_or(READING_LIST).to_owned();
    let filter = stream_filter(&state, user.id, &stream, &p).await?;
    let rows = state.store.entry_ids(user.id, &filter).await?;
    let refs: Vec<Value> = rows
        .iter()
        .map(|(id, created)| json!({ "id": id.to_string(), "directStreamIds": [], "timestampUsec": stored_to_micros(created).to_string() }))
        .collect();
    let mut out = json!({ "itemRefs": refs });
    if i64::try_from(rows.len()).unwrap_or(0) >= filter.limit.unwrap_or(0) {
        out["continuation"] = json!((filter.offset + filter.limit.unwrap_or(0)).to_string());
    }
    Ok(json_response(out))
}

struct ItemContext {
    channels: Vec<Channel>,
    labels: Labels,
}

impl ItemContext {
    async fn load(state: &AppState, user_id: i64) -> GrResult<Self> {
        Ok(Self {
            channels: state.store.channels(user_id).await?,
            labels: Labels::load(state, user_id).await?,
        })
    }

    fn item(&self, e: &Entry) -> Value {
        let feed = self.channels.iter().find(|f| f.id == e.channel_id);
        let mut categories = vec![READING_LIST.to_owned()];
        for f in self.labels.of(e.channel_id) {
            categories.push(format!("{LABEL_PREFIX}{}", f.title));
        }
        if e.status() == EntryStatus::Read {
            categories.push(READ.to_owned());
        }
        if e.starred {
            categories.push(STARRED.to_owned());
        }
        let published = sluice_core::time::parse(&e.published_at).map_or(0, |t| t.timestamp());
        let updated = sluice_core::time::parse(&e.changed_at).map_or(published, |t| t.timestamp());
        let crawl_micros = stored_to_micros(&e.created_at);
        let enclosures: Vec<Value> = e
            .enclosures()
            .iter()
            .map(|x| json!({ "href": x.url, "url": x.url, "type": x.mime_type, "length": x.size }))
            .collect();
        json!({
            "id": long_item_id(e.id),
            "crawlTimeMsec": (crawl_micros / 1000).to_string(),
            "timestampUsec": stored_to_micros(&e.published_at).to_string(),
            "published": published,
            "updated": updated,
            // Social posts have no title; Reader clients need one.
            "title": sluice_sources::social::title_for_clients(&e.title, &e.content, &e.url),
            "author": e.author.clone().unwrap_or_default(),
            "canonical": [{ "href": e.url }],
            "alternate": [{ "href": e.url, "type": "text/html" }],
            "categories": categories,
            "origin": {
                "streamId": format!("feed/{}", e.channel_id),
                "title": feed.map(Channel::display_title).unwrap_or_default(),
                "htmlUrl": feed.and_then(|f| f.site_url.clone()).unwrap_or_default(),
            },
            "summary": { "direction": "ltr", "content": e.content },
            "content": { "direction": "ltr", "content": e.content },
            "enclosure": enclosures,
        })
    }
}

fn stream_response(stream: &str, items: Vec<Value>, continuation: Option<String>) -> Response {
    let mut out = json!({
        "direction": "ltr",
        "id": stream,
        "title": "Reading List",
        "updated": sluice_core::time::now().timestamp(),
        "items": items,
    });
    if let Some(c) = continuation {
        out["continuation"] = json!(c);
    }
    json_response(out)
}

async fn item_contents(
    State(state): State<AppState>,
    GrUser(user): GrUser,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> GrResult<Response> {
    let p = params(q.as_deref(), &body);
    let ids: Vec<i64> = p.all("i").into_iter().filter_map(parse_item_id).collect();
    if ids.len() > 10_000 {
        return Err(bad("too many items"));
    }
    let filter = EntryFilter {
        ids: Some(ids.clone()),
        order: EntryOrder::Id,
        ..EntryFilter::default()
    };
    let (_, entries) = state.store.entries(user.id, &filter).await?;
    let ctx = ItemContext::load(&state, user.id).await?;
    // Answer in the order the client asked.
    let mut items = Vec::with_capacity(entries.len());
    for id in ids {
        if let Some(e) = entries.iter().find(|e| e.id == id) {
            items.push(ctx.item(e));
        }
    }
    Ok(stream_response(READING_LIST, items, None))
}

async fn contents_for(
    state: &AppState,
    user: &User,
    stream: &str,
    p: &Params,
) -> GrResult<Response> {
    let filter = stream_filter(state, user.id, stream, p).await?;
    let (_, entries) = state.store.entries(user.id, &filter).await?;
    let ctx = ItemContext::load(state, user.id).await?;
    let continuation = (i64::try_from(entries.len()).unwrap_or(0) >= filter.limit.unwrap_or(0))
        .then(|| (filter.offset + filter.limit.unwrap_or(0)).to_string());
    let items = entries.iter().map(|e| ctx.item(e)).collect();
    Ok(stream_response(
        &normalize_stream(stream),
        items,
        continuation,
    ))
}

async fn stream_contents(
    State(state): State<AppState>,
    GrUser(user): GrUser,
    RawQuery(q): RawQuery,
) -> GrResult<Response> {
    let p = Params::from_query(q.as_deref());
    let stream = p.get("s").unwrap_or(READING_LIST).to_owned();
    contents_for(&state, &user, &stream, &p).await
}

/// `/stream/contents/<stream id>`, with the stream id URL-encoded or not.
async fn stream_contents_path(
    State(state): State<AppState>,
    GrUser(user): GrUser,
    Path(stream): Path<String>,
    RawQuery(q): RawQuery,
) -> GrResult<Response> {
    let p = Params::from_query(q.as_deref());
    contents_for(&state, &user, &stream, &p).await
}

// ---- state changes -----------------------------------------------------------

async fn edit_tag(
    State(state): State<AppState>,
    GrUser(user): GrUser,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> GrResult<Response> {
    let p = params(q.as_deref(), &body);
    let ids: Vec<i64> = p.all("i").into_iter().filter_map(parse_item_id).collect();
    let mut status = None;
    let mut starred = None;
    for (tags, adding) in [(p.all("a"), true), (p.all("r"), false)] {
        for tag in tags {
            match normalize_stream(tag).as_str() {
                READ => {
                    status = Some(if adding {
                        EntryStatus::Read
                    } else {
                        EntryStatus::Unread
                    })
                }
                KEPT_UNREAD => {
                    status = Some(if adding {
                        EntryStatus::Unread
                    } else {
                        EntryStatus::Read
                    })
                }
                STARRED => starred = Some(adding),
                // Labels on items, broadcast and like have no Sluice equivalent; ignore them.
                _ => {}
            }
        }
    }
    state
        .store
        .set_entries_state(user.id, &ids, status, starred)
        .await?;
    Ok(ok())
}

async fn mark_all_read(
    State(state): State<AppState>,
    GrUser(user): GrUser,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> GrResult<Response> {
    let p = params(q.as_deref(), &body);
    let stream = p.get("s").ok_or_else(|| bad("missing stream"))?.to_owned();
    let scope = match resolve_stream(&state, user.id, &stream).await? {
        Stream::All => MarkScope::All,
        Stream::Starred => MarkScope::Starred,
        Stream::Channel(id) => MarkScope::Channel(id),
        Stream::Label(id) => MarkScope::Feed(id),
        Stream::Read => return Ok(ok()),
    };
    // `ts` is microseconds when 16+ digits long, else seconds; missing or 0 means now.
    let before = p.get("ts").and_then(|ts| {
        let n: i64 = ts.trim().parse().ok().filter(|n| *n > 0)?;
        let secs = if ts.trim().len() >= 16 {
            n / 1_000_000
        } else {
            n
        };
        unix_to_stored(secs)
    });
    state
        .store
        .mark_read(user.id, scope, before.as_deref())
        .await?;
    Ok(ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_id_forms() {
        assert_eq!(
            parse_item_id("tag:google.com,2005:reader/item/000000000000002a"),
            Some(42)
        );
        assert_eq!(parse_item_id("42"), Some(42));
        assert_eq!(parse_item_id("2a"), Some(42));
        assert_eq!(parse_item_id("000000000000002a"), Some(42));
        assert_eq!(
            long_item_id(42),
            "tag:google.com,2005:reader/item/000000000000002a"
        );
    }

    #[test]
    fn stream_normalisation() {
        assert_eq!(
            normalize_stream("user/1234/label/Tech"),
            "user/-/label/Tech"
        );
        assert_eq!(normalize_stream("user/-/state/com.google/read"), READ);
        assert_eq!(normalize_stream("feed/12"), "feed/12");
    }
}
