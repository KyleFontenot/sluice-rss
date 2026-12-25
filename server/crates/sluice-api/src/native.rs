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
    Channel, ChannelUpdate, Direction, Entry, EntryFilter, EntryOrder, EntryStatus, FeedInput,
    FeedWithCounts, MarkScope, Membership, MembershipUpdate, User,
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
        .route("/channels", get(list_channels).post(create_channel))
        .route("/channels/refresh", post(refresh_all))
        .route(
            "/channels/{id}",
            get(get_channel)
                .patch(update_channel)
                .delete(delete_channel),
        )
        .route("/channels/{id}/refresh", post(refresh_channel))
        .route("/feeds", get(list_feeds).post(create_feed))
        .route(
            "/feeds/{id}",
            get(get_feed).patch(update_feed).delete(delete_feed),
        )
        .route("/feeds/{id}/channels", get(feed_channels))
        .route(
            "/feeds/{id}/channels/{channel_id}",
            axum::routing::put(put_membership).delete(delete_membership),
        )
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
        .merge(crate::channels_api::router())
        .merge(crate::brokers_api::router())
        .merge(crate::stream::router())
        .merge(crate::curation::router())
        .merge(crate::ai::router())
        .merge(crate::digests_api::router())
        .merge(crate::newsletters::router())
        .merge(crate::cards::router())
        .merge(crate::events::router())
        .merge(crate::worldnews::router())
        .merge(crate::content::router())
        .merge(crate::discover_api::router())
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

    pub(crate) fn username(&self) -> &str {
        &self.0.user.username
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
pub struct ChannelJson {
    id: i64,
    title: String,
    /// Where the channel is fetched from.
    url: String,
    site_url: Option<String>,
    /// `regular`, `saved` (pages saved by URL) or `digest`.
    kind: String,
    /// The channel's icon, served at `/api/v1/icons/{icon_id}`.
    icon_id: Option<i64>,
    full_text: bool,
    scraper_selector: Option<String>,
    /// off, flag or hide; null follows the AI settings.
    ai_triage: Option<String>,
    disabled: bool,
    last_checked_at: Option<String>,
    next_check_at: Option<String>,
    last_error: Option<String>,
    error_count: i64,
    unread_count: i64,
    created_at: String,
    /// The Feeds the channel is in, in Feed order.
    feed_ids: Vec<i64>,
    /// rss, website, youtube, github, hackernews, mastodon, bluesky, lemmy,
    /// reddit (set aside: see `unsupported`) or newsletter (received by email).
    channel_type: String,
    /// The type's settings (e.g. `{"target": {...}, "sort": "top", "min_score": 500}`); null for rss.
    config: Option<serde_json::Value>,
    /// The service the channel belongs to, for a brand mark: mastodon,
    /// bluesky, twitter, lemmy, reddit, youtube, hackernews, github,
    /// substack, lobsters, medium; rss for any other feed, web for watched pages.
    brand: &'static str,
    /// Its posts are social posts (no titles; see `is_social` on entries).
    is_social: bool,
    /// Why Sluice no longer checks this channel, for a type it has set
    /// aside (Reddit); null otherwise. Its entries are kept.
    unsupported: Option<&'static str>,
    /// Digest mode settings and state; null when it never had digest mode.
    digest: Option<serde_json::Value>,
}

/// What rendering channels needs besides the channels themselves.
pub(crate) struct ChannelContext {
    unread: HashMap<i64, i64>,
    feed_ids: HashMap<i64, Vec<i64>>,
    digests: crate::digests_api::DigestContext,
}

impl ChannelContext {
    pub(crate) async fn load(state: &AppState, user_id: i64) -> ApiResult<Self> {
        Ok(Self {
            unread: state.store.entry_counts(user_id).await?.unread,
            feed_ids: state.store.feed_ids_by_channel(user_id).await?,
            digests: crate::digests_api::DigestContext::load(state, user_id).await?,
        })
    }

    pub(crate) fn json(&self, c: &Channel) -> ChannelJson {
        ChannelJson {
            id: c.id,
            title: c.display_title().to_owned(),
            url: c.feed_url.clone(),
            site_url: c.site_url.clone(),
            kind: c.kind_name().to_owned(),
            icon_id: c.icon_id,
            full_text: c.full_text,
            scraper_selector: c.scraper_selector.clone(),
            ai_triage: c.ai_triage.clone(),
            disabled: c.disabled,
            last_checked_at: c.last_checked_at.clone(),
            next_check_at: c.next_check_at.clone(),
            last_error: c.last_error.clone(),
            error_count: c.error_count,
            unread_count: self.unread.get(&c.id).copied().unwrap_or(0),
            created_at: c.created_at.clone(),
            feed_ids: self.feed_ids.get(&c.id).cloned().unwrap_or_default(),
            channel_type: c.channel_type.clone(),
            config: c
                .config
                .as_deref()
                .and_then(|json| serde_json::from_str(json).ok()),
            brand: if c.is_fetched() {
                sluice_channels::brand(&c.channel_type, &c.feed_url, c.site_url.as_deref())
            } else {
                "web"
            },
            is_social: c.is_fetched() && sluice_channels::is_social(&c.channel_type, &c.feed_url),
            unsupported: (c.is_fetched() && c.is_retired())
                .then_some(sluice_channels::REDDIT_RETIRED_MESSAGE),
            digest: self.digests.json(c.id),
        }
    }
}

pub(crate) async fn channel_json(
    state: &AppState,
    user_id: i64,
    c: &Channel,
) -> ApiResult<ChannelJson> {
    Ok(ChannelContext::load(state, user_id).await?.json(c))
}

#[derive(Serialize)]
struct MembershipJson {
    feed_id: i64,
    channel_id: i64,
    weight: f64,
    /// off, flag or hide in this Feed; null follows the channel.
    ai_triage: Option<String>,
    position: i64,
}

impl From<&Membership> for MembershipJson {
    fn from(m: &Membership) -> Self {
        Self {
            feed_id: m.feed_id,
            channel_id: m.channel_id,
            weight: m.weight,
            ai_triage: m.ai_triage.clone(),
            position: m.position,
        }
    }
}

#[derive(Serialize)]
pub(crate) struct EntryJson {
    id: i64,
    channel_id: i64,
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
    /// The feed's text is next to nothing (a link aggregator's "Comments"
    /// link, a one-line teaser) and no article has been extracted yet.
    thin: bool,
    /// Other channels that carried the same story.
    also_in: Vec<i64>,
    /// When saved for later; null when not on the reading list.
    saved_at: Option<String>,
    /// AI triage verdict, when the entry has been classified.
    ai: Option<AiVerdictJson>,
    /// AI summary, when one was made.
    summary: Option<String>,
    /// Raw engagement from the source (points, upvotes, likes); null for feeds.
    engagement: Option<f64>,
    /// Comments at the source (Lemmy, Hacker News); null when it doesn't say.
    comment_count: Option<i64>,
    /// A social post (Mastodon, Bluesky, a Nitter-style feed): `title` is
    /// empty; show the author and the text.
    is_social: bool,
    /// Social posts: the author's avatar URL (on the service's own server;
    /// load it with `referrerpolicy="no-referrer"`).
    author_avatar: Option<String>,
    /// Social posts: the author's handle, `@user@instance` or `@handle`.
    author_handle: Option<String>,
    /// The YouTube video the entry is (or links to), for an embedded player.
    video_id: Option<String>,
    /// YouTube videos: `video`, `short`, `live` or `upcoming`; null until
    /// looked up (a `/shorts/` link is a `short` straight away).
    video_kind: Option<String>,
    /// YouTube videos: the length in seconds; null when unknown (streams,
    /// premieres, not looked up yet).
    duration_seconds: Option<i64>,
    /// Dashboard cards: `{type, period, data, updated_at, expires_at}`.
    #[serde(skip_serializing_if = "Option::is_none")]
    card: Option<serde_json::Value>,
    /// A digest, briefing or catch-up: what it covers, by topic.
    digest: Option<serde_json::Value>,
    /// A post in a channel digest: that digest's entry id.
    in_digest: Option<i64>,
    /// How prominently to show it: 0 normal, 1 notable, 2 top story
    /// (fading), 3 top story.
    prominence: i64,
    /// World news: the story behind the entry (every outlet's article).
    #[serde(skip_serializing_if = "Option::is_none")]
    story: Option<crate::worldnews::StoryJson>,
    /// Kind-specific structured data (a podcast episode, a review, APOD,
    /// Wikipedia's day): a JSON object with a `type`; see docs/API.md.
    #[serde(skip_serializing_if = "Option::is_none")]
    extra: Option<serde_json::Value>,
    /// Where the user is in the entry's audio or video, when they started it.
    #[serde(skip_serializing_if = "Option::is_none")]
    playback: Option<sluice_store::Playback>,
}

#[derive(Serialize)]
pub(crate) struct AiVerdictJson {
    verdict: String,
    confidence: f64,
    reason: Option<String>,
}

/// Renders entries with the channels their duplicates came from.
pub(crate) async fn entries_json(state: &AppState, entries: &[Entry]) -> ApiResult<Vec<EntryJson>> {
    let ids: Vec<i64> = entries.iter().map(|e| e.id).collect();
    let mut sources = state.store.duplicate_sources(&ids).await?;
    let mut cards = state.store.cards_of(&ids).await?;
    let mut stories = crate::worldnews::stories_json(state, entries).await?;
    let mut extras = state.store.extras_of(&ids).await?;
    let mut playback = match entries.first() {
        Some(e) => state.store.playback_of(e.user_id, &ids).await?,
        None => Default::default(),
    };
    Ok(entries
        .iter()
        .map(|e| {
            let mut json = entry_json(e);
            json.card = cards.remove(&e.id).map(|c| {
                serde_json::json!({
                    "type": c.card_type,
                    "period": c.period,
                    "data": serde_json::from_str::<serde_json::Value>(&c.data).unwrap_or_default(),
                    "updated_at": c.updated_at,
                    "expires_at": c.expires_at,
                })
            });
            json.story = stories.remove(&e.id);
            json.extra = extras
                .remove(&e.id)
                .and_then(|d| serde_json::from_str(&d).ok());
            json.playback = playback.remove(&e.id);
            if let Some(mut channels) = sources.remove(&e.id) {
                channels.retain(|c| *c != e.channel_id);
                channels.sort_unstable();
                channels.dedup();
                json.also_in = channels;
            }
            json
        })
        .collect())
}

fn entry_json(e: &Entry) -> EntryJson {
    EntryJson {
        id: e.id,
        channel_id: e.channel_id,
        url: e.url.clone(),
        title: e.title.clone(),
        author: e.author.clone(),
        // Aggregator boilerplate (a lone "Comments" link) isn't worth showing.
        content: if e.full_text_at.is_none() {
            sluice_sources::thin::strip_boilerplate(&e.content)
        } else {
            e.content.clone()
        },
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
        thin: e.thin == Some(true) && e.full_text_at.is_none(),
        also_in: Vec::new(),
        saved_at: e.saved_at.clone(),
        ai: e.ai_verdict.clone().map(|verdict| AiVerdictJson {
            verdict,
            confidence: e.ai_confidence.unwrap_or(0.0),
            reason: e.ai_reason.clone().filter(|r| !r.is_empty()),
        }),
        summary: e.summary.clone(),
        engagement: e.engagement,
        comment_count: e.comment_count,
        is_social: e.social,
        author_avatar: e.author_avatar.clone(),
        author_handle: e.author_handle.clone(),
        video_id: sluice_channels::video::video_id(&e.url),
        video_kind: e
            .video_kind
            .clone()
            .or_else(|| sluice_channels::video::is_shorts_url(&e.url).then(|| "short".to_owned())),
        duration_seconds: e.duration_seconds,
        card: None,
        digest: crate::digests_api::entry_digest(e.digest_meta.as_deref()),
        in_digest: e.in_digest,
        prominence: e.prominence,
        story: None,
        extra: None,
        playback: None,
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

// ---- channels ----------------------------------------------------------------

async fn list_channels(
    State(state): State<AppState>,
    user: NativeUser,
) -> ApiResult<Json<serde_json::Value>> {
    let channels = state.store.channels(user.id()).await?;
    let ctx = ChannelContext::load(&state, user.id()).await?;
    let list: Vec<_> = channels.iter().map(|c| ctx.json(c)).collect();
    Ok(Json(serde_json::json!({ "channels": list })))
}

async fn get_channel(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<ChannelJson>> {
    let channel = state.store.channel(user.id(), id).await?;
    Ok(Json(channel_json(&state, user.id(), &channel).await?))
}

#[derive(Deserialize)]
struct CreateChannelBody {
    /// A feed or site address (feed discovery, as before).
    #[serde(default)]
    url: Option<String>,
    /// A spec from `/channels/lookup` or `/channels/preview`, or an AI
    /// channel's (`{"kind": "briefing", "config": {...}}`).
    #[serde(default)]
    spec: Option<serde_json::Value>,
    /// Anything the user typed: `r/rust top 500`, `hn 100`, an address...
    #[serde(default)]
    input: Option<String>,
    /// Feeds to add the channel to; none by default.
    #[serde(default)]
    feed_ids: Vec<i64>,
    /// Weight of the channel in those Feeds (default 1).
    #[serde(default)]
    weight: Option<f64>,
    #[serde(default)]
    title: Option<String>,
}

async fn create_channel(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<CreateChannelBody>,
) -> ApiResult<Response> {
    let mut feed_ids = body.feed_ids;
    feed_ids.sort_unstable();
    feed_ids.dedup();
    if let Some(w) = body.weight
        && !(w.is_finite() && w > 0.0)
    {
        return Err(ApiError::bad_request("weight must be a number above 0"));
    }
    let title = body.title.as_deref();
    let uid = user.id();
    if let (None, Some(spec), None) = (&body.url, &body.spec, &body.input)
        && let Some((kind, config)) = crate::digests_api::ai_spec(spec)
    {
        let channel = crate::digests_api::create_ai_channel(
            &state,
            uid,
            &kind,
            config,
            &feed_ids,
            body.weight,
            title,
        )
        .await?;
        return Ok((
            StatusCode::CREATED,
            Json(channel_json(&state, uid, &channel).await?),
        )
            .into_response());
    }
    let spec = match body.spec {
        Some(v) => Some(
            serde_json::from_value::<sluice_channels::ChannelSpec>(v)
                .map_err(|e| ApiError::bad_request(format!("invalid spec: {e}")))?,
        ),
        None => None,
    };
    let channel = match (body.url, spec, body.input) {
        (Some(url), None, None) => {
            let channel = state.engine.subscribe(uid, &url, &feed_ids, title).await?;
            if let Some(weight) = body.weight {
                for feed_id in &feed_ids {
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
            channel
        }
        (None, Some(spec), None) => {
            state
                .engine
                .subscribe_spec(uid, &spec, &feed_ids, title, body.weight)
                .await?
        }
        (None, None, Some(input)) => {
            state
                .engine
                .subscribe_input(uid, &input, &feed_ids, title, body.weight)
                .await?
        }
        _ => {
            return Err(ApiError::bad_request(
                "give exactly one of url, spec and input",
            ));
        }
    };
    Ok((
        StatusCode::CREATED,
        Json(channel_json(&state, user.id(), &channel).await?),
    )
        .into_response())
}

#[derive(Deserialize)]
struct UpdateChannelBody {
    title: Option<String>,
    /// The fetch URL.
    url: Option<String>,
    site_url: Option<String>,
    disabled: Option<bool>,
    full_text: Option<bool>,
    /// CSS selector for the article body; null clears it.
    #[serde(default, deserialize_with = "double_option")]
    scraper_selector: Option<Option<String>>,
    /// off, flag or hide; null follows the AI settings.
    #[serde(default, deserialize_with = "double_option")]
    ai_triage: Option<Option<String>>,
    /// The Feeds the channel should be in: it joins the missing ones (with
    /// default settings) and leaves the others.
    feed_ids: Option<Vec<i64>>,
    /// Changes to a typed channel's config, merged into it (a null value
    /// removes that key).
    config: Option<serde_json::Value>,
    /// Digest mode settings, merged; null turns it off.
    #[serde(default, deserialize_with = "double_option")]
    digest: Option<Option<serde_json::Value>>,
}

async fn update_channel(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
    Json(body): Json<UpdateChannelBody>,
) -> ApiResult<Json<ChannelJson>> {
    let update = ChannelUpdate {
        title: body
            .title
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty()),
        feed_url: body.url,
        site_url: body.site_url,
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
    let uid = user.id();
    let current = state.store.channel(uid, id).await?;
    if current.is_newsletter() && (update.feed_url.is_some() || body.config.is_some()) {
        return Err(ApiError::bad_request(
            "a newsletter channel is identified by its sender; its url and config can't change",
        ));
    }
    if let Some(digest) = body.digest {
        crate::digests_api::patch_digest(
            &state,
            uid,
            &current,
            digest.unwrap_or(serde_json::Value::Null),
        )
        .await?;
    }
    if let Some(changes) = body
        .config
        .clone()
        .filter(|_| sluice_cards::is_card_type(&current.channel_type))
    {
        crate::cards::update_config(&state, uid, &current, changes).await?;
    } else if let Some(changes) = body
        .config
        .clone()
        .filter(|_| sluice_events::is_event_type(&current.channel_type))
    {
        crate::events::update_config(&state, uid, &current, changes).await?;
    } else if let Some(changes) = body.config {
        let serde_json::Value::Object(changes) = changes else {
            return Err(ApiError::bad_request("config must be an object"));
        };
        let mut config = current
            .config
            .as_deref()
            .and_then(|c| serde_json::from_str::<serde_json::Value>(c).ok())
            .and_then(|v| match v {
                serde_json::Value::Object(map) => Some(map),
                _ => None,
            })
            .unwrap_or_default();
        for (key, value) in changes {
            if value.is_null() {
                config.remove(&key);
            } else {
                config.insert(key, value);
            }
        }
        let merged = serde_json::Value::Object(config);
        if crate::digests_api::is_ai_channel(&current) {
            crate::digests_api::set_ai_config(&state, uid, &current, merged).await?;
        } else if current
            .config
            .as_deref()
            .and_then(|c| serde_json::from_str(c).ok())
            != Some(merged.clone())
        {
            state.engine.set_channel_config(uid, id, merged).await?;
        }
    }
    if let Some(wanted) = &body.feed_ids {
        for feed_id in wanted {
            state.store.feed(uid, *feed_id).await?;
        }
        let current = state.store.channel_feed_ids(id).await?;
        for feed_id in wanted {
            if !current.contains(feed_id) {
                state.store.add_to_feed(uid, *feed_id, id).await?;
            }
        }
        for feed_id in current.iter().filter(|f| !wanted.contains(f)) {
            state.store.remove_from_feed(uid, *feed_id, id).await?;
        }
    }
    let channel = state.store.update_channel(uid, id, update).await?;
    Ok(Json(channel_json(&state, uid, &channel).await?))
}

async fn delete_channel(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    state.store.delete_channel(user.id(), id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Checks one channel now and reports what happened.
async fn refresh_channel(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<serde_json::Value>> {
    let channel = state.store.channel(user.id(), id).await?;
    let body = match state.engine.refresh_now(&channel).await {
        RefreshOutcome::NotModified => serde_json::json!({ "result": "not_modified" }),
        RefreshOutcome::Updated { inserted, updated } => {
            serde_json::json!({ "result": "updated", "inserted": inserted, "updated": updated })
        }
        RefreshOutcome::Failed(error) => serde_json::json!({ "result": "failed", "error": error }),
    };
    Ok(Json(body))
}

// ---- Feeds -------------------------------------------------------------------

#[derive(Serialize)]
struct FeedJson {
    id: i64,
    title: String,
    position: i64,
    use_proportions: bool,
    /// chronological, diverse or strictly_diverse.
    order: String,
    allow_quantity_overflow: bool,
    channel_count: i64,
    unread_count: i64,
}

impl From<FeedWithCounts> for FeedJson {
    fn from(f: FeedWithCounts) -> Self {
        Self {
            id: f.id,
            title: f.title,
            position: f.position,
            use_proportions: f.use_proportions,
            order: f.order,
            allow_quantity_overflow: f.allow_quantity_overflow,
            channel_count: f.channel_count,
            unread_count: f.unread_count,
        }
    }
}

async fn feeds_json(state: &AppState, user_id: i64) -> ApiResult<Vec<FeedJson>> {
    Ok(state
        .store
        .feeds_with_counts(user_id)
        .await?
        .into_iter()
        .map(FeedJson::from)
        .collect())
}

async fn one_feed_json(state: &AppState, user_id: i64, id: i64) -> ApiResult<FeedJson> {
    feeds_json(state, user_id)
        .await?
        .into_iter()
        .find(|f| f.id == id)
        .ok_or_else(ApiError::not_found)
}

async fn list_feeds(
    State(state): State<AppState>,
    user: NativeUser,
) -> ApiResult<Json<serde_json::Value>> {
    Ok(Json(
        serde_json::json!({ "feeds": feeds_json(&state, user.id()).await? }),
    ))
}

async fn get_feed(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<FeedJson>> {
    Ok(Json(one_feed_json(&state, user.id(), id).await?))
}

#[derive(Deserialize)]
struct FeedBody {
    title: Option<String>,
    position: Option<i64>,
    use_proportions: Option<bool>,
    order: Option<String>,
    allow_quantity_overflow: Option<bool>,
}

impl FeedBody {
    fn input(self) -> ApiResult<FeedInput> {
        if self.title.as_deref().is_some_and(|t| t.trim().is_empty()) {
            return Err(ApiError::bad_request("title can't be empty"));
        }
        if let Some(order) = &self.order
            && !sluice_store::FEED_ORDERS.contains(&order.as_str())
        {
            return Err(ApiError::bad_request(
                "order must be chronological, diverse or strictly_diverse",
            ));
        }
        Ok(FeedInput {
            title: self.title.map(|t| t.trim().to_owned()),
            position: self.position,
            use_proportions: self.use_proportions,
            order: self.order,
            allow_quantity_overflow: self.allow_quantity_overflow,
        })
    }
}

async fn create_feed(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<FeedBody>,
) -> ApiResult<Response> {
    if body.title.is_none() {
        return Err(ApiError::bad_request("title is required"));
    }
    let feed = state.store.create_feed(user.id(), body.input()?).await?;
    Ok((
        StatusCode::CREATED,
        Json(one_feed_json(&state, user.id(), feed.id).await?),
    )
        .into_response())
}

async fn update_feed(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
    Json(body): Json<FeedBody>,
) -> ApiResult<Json<FeedJson>> {
    state
        .store
        .update_feed(user.id(), id, body.input()?)
        .await?;
    Ok(Json(one_feed_json(&state, user.id(), id).await?))
}

/// Deletes a Feed; its channels stay. 409 for the user's last Feed.
async fn delete_feed(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    state.store.delete_feed(user.id(), id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A Feed's channels with their settings there, in order.
async fn feed_channels(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<serde_json::Value>> {
    let uid = user.id();
    let memberships = state.store.feed_memberships(uid, id).await?;
    let channels: HashMap<i64, Channel> = state
        .store
        .channels_in_feed(uid, id)
        .await?
        .into_iter()
        .map(|c| (c.id, c))
        .collect();
    let ctx = ChannelContext::load(&state, uid).await?;
    let list: Vec<serde_json::Value> = memberships
        .iter()
        .filter_map(|m| {
            let channel = channels.get(&m.channel_id)?;
            let mut v = serde_json::to_value(MembershipJson::from(m)).ok()?;
            v["channel"] = serde_json::to_value(ctx.json(channel)).ok()?;
            Some(v)
        })
        .collect();
    Ok(Json(serde_json::json!({ "channels": list })))
}

#[derive(Deserialize, Default)]
struct MembershipBody {
    weight: Option<f64>,
    /// off, flag or hide in this Feed; null follows the channel.
    #[serde(default, deserialize_with = "double_option")]
    ai_triage: Option<Option<String>>,
    position: Option<i64>,
}

/// Adds a channel to a Feed (201) or changes its settings there (200).
async fn put_membership(
    State(state): State<AppState>,
    user: NativeUser,
    Path((feed_id, channel_id)): Path<(i64, i64)>,
    body: Option<Json<MembershipBody>>,
) -> ApiResult<Response> {
    let body = body.map(|Json(b)| b).unwrap_or_default();
    if let Some(w) = body.weight
        && !(w.is_finite() && w > 0.0)
    {
        return Err(ApiError::bad_request("weight must be a number above 0"));
    }
    if let Some(Some(mode)) = &body.ai_triage
        && !sluice_store::TRIAGE_MODES.contains(&mode.as_str())
    {
        return Err(ApiError::bad_request("ai_triage must be off, flag or hide"));
    }
    let uid = user.id();
    let existed = state
        .store
        .membership(uid, feed_id, channel_id)
        .await
        .is_ok();
    let m = state
        .store
        .set_membership(
            uid,
            feed_id,
            channel_id,
            MembershipUpdate {
                weight: body.weight,
                ai_triage: body.ai_triage,
                position: body.position,
            },
        )
        .await?;
    let status = if existed {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((status, Json(MembershipJson::from(&m))).into_response())
}

/// Takes a channel out of a Feed; the channel stays.
async fn delete_membership(
    State(state): State<AppState>,
    user: NativeUser,
    Path((feed_id, channel_id)): Path<(i64, i64)>,
) -> ApiResult<StatusCode> {
    state
        .store
        .remove_from_feed(user.id(), feed_id, channel_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A channel icon. Needs no token: icons aren't private and web views load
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

/// Queues every channel for a check and returns immediately.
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
    /// One channel.
    channel_id: Option<i64>,
    /// The channels of one Feed (plain chronological for now).
    feed_id: Option<i64>,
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
        channel_id: q.channel_id,
        feed_id: q.feed_id,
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
    channel_id: Option<i64>,
    /// The channels of a Feed.
    feed_id: Option<i64>,
    /// Only entries first seen at or before this time (RFC 3339).
    before: Option<String>,
}

async fn mark_read(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<MarkReadBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let scope = match (body.channel_id, body.feed_id) {
        (Some(_), Some(_)) => {
            return Err(ApiError::bad_request(
                "give channel_id or feed_id, not both",
            ));
        }
        (Some(id), None) => {
            state.store.channel(user.id(), id).await?;
            MarkScope::Channel(id)
        }
        (None, Some(id)) => {
            state.store.feed(user.id(), id).await?;
            MarkScope::Feed(id)
        }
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
    channels: Vec<i64>,
    feeds: Vec<i64>,
    /// `[feed_id, channel_id]` pairs.
    memberships: Vec<[i64; 2]>,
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
    let mut latest: HashMap<(String, i64, Option<i64>), String> = HashMap::new();
    for c in &changes {
        latest.insert(
            (c.object_type.clone(), c.object_id, c.object_id2),
            c.op.clone(),
        );
    }
    let mut deleted = Deleted::default();
    let mut upsert: HashMap<&str, HashSet<i64>> = HashMap::new();
    let mut membership_upserts: HashSet<(i64, i64)> = HashSet::new();
    for ((kind, id, id2), op) in &latest {
        match (kind.as_str(), op.as_str()) {
            ("membership", op) => {
                let channel = id2.unwrap_or(0);
                if op == "delete" {
                    deleted.memberships.push([*id, channel]);
                } else {
                    membership_upserts.insert((*id, channel));
                }
                // A channel's feed_ids and a Feed's channel_count change with it.
                upsert.entry("channel").or_default().insert(channel);
                upsert.entry("feed").or_default().insert(*id);
            }
            ("channel", "delete") => deleted.channels.push(*id),
            ("feed", "delete") => deleted.feeds.push(*id),
            (_, "delete") => deleted.entries.push(*id),
            (kind, _) => {
                upsert.entry(kind).or_default().insert(*id);
            }
        }
    }
    // Objects deleted later in the same window are reported only as deletions.
    if let Some(ids) = upsert.get_mut("channel") {
        ids.retain(|id| !deleted.channels.contains(id));
    }
    if let Some(ids) = upsert.get_mut("feed") {
        ids.retain(|id| !deleted.feeds.contains(id));
    }

    let uid = user.id();
    let mut channels = Vec::new();
    if let Some(ids) = upsert.get("channel")
        && !ids.is_empty()
    {
        let ctx = ChannelContext::load(&state, uid).await?;
        channels = state
            .store
            .channels(uid)
            .await?
            .iter()
            .filter(|c| ids.contains(&c.id))
            .map(|c| ctx.json(c))
            .collect();
    }
    let mut feeds = Vec::new();
    if let Some(ids) = upsert.get("feed")
        && !ids.is_empty()
    {
        feeds = feeds_json(&state, uid)
            .await?
            .into_iter()
            .filter(|f| ids.contains(&f.id))
            .collect();
    }
    let mut memberships = Vec::new();
    if !membership_upserts.is_empty() {
        memberships = state
            .store
            .memberships(uid)
            .await?
            .iter()
            .filter(|m| membership_upserts.contains(&(m.feed_id, m.channel_id)))
            .map(MembershipJson::from)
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
        &mut deleted.channels,
        &mut deleted.feeds,
        &mut deleted.entries,
    ] {
        list.sort_unstable();
        list.dedup();
    }
    deleted.memberships.sort_unstable();

    Ok(Json(serde_json::json!({
        "reset": false,
        "cursor": cursor,
        "has_more": has_more,
        "channels": channels,
        "feeds": feeds,
        "memberships": memberships,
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
