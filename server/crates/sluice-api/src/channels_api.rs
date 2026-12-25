//! Adding channels of every type: recognising what the user typed,
//! searching directories, previewing a channel before subscribing, and the
//! per-user integrations some types need.

use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use sluice_channels::{
    Candidate, ChannelConfig, ChannelKind, ChannelSpec, FetchedPost, RedditTarget, SearchResult,
};
use sluice_store::Channel;

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::native::{NativeUser, double_option};

/// Longest a preview may take, resolving and fetching included.
const PREVIEW_TIMEOUT: Duration = Duration::from_secs(20);
/// Longest a preview through a data provider may take.
const BROKER_PREVIEW_TIMEOUT: Duration = Duration::from_secs(150);
/// Longest the directory search may take during a lookup.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(8);
/// Posts shown in a preview.
const PREVIEW_POSTS: usize = 5;
/// A channel quiet for longer than this gets a warning.
const QUIET_DAYS: i64 = 182;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/channels/lookup", post(lookup))
        .route("/channels/preview", post(preview))
        .route("/integrations", get(get_integrations).put(put_integrations))
}

/// Which of the user's channels `spec` already is, if any. Offline: a
/// feed or page by its address, other kinds by their lookup keys, which
/// include those of what the user asked for when the channel was added (so
/// a YouTube `@handle` finds the channel it resolved to).
fn subscribed(channels: &[Channel], spec: &ChannelSpec) -> Option<i64> {
    let same_url = |a: &str, b: &str| a.trim_end_matches('/') == b.trim_end_matches('/');
    let wanted = sluice_channels::lookup_keys(&spec.config);
    channels
        .iter()
        .filter(|c| c.is_fetched())
        .find(|c| {
            let by_url = match &spec.config {
                ChannelConfig::Rss(rss) => {
                    c.is_rss()
                        && (same_url(&c.feed_url, &rss.url)
                            || spec
                                .fetch_url
                                .as_deref()
                                .is_some_and(|u| same_url(&c.feed_url, u)))
                }
                ChannelConfig::Website(w) => {
                    c.channel_type == ChannelKind::Website.as_str() && same_url(&c.feed_url, &w.url)
                }
                _ => false,
            };
            by_url || channel_keys(c).iter().any(|k| wanted.contains(k))
        })
        .map(|c| c.id)
}

/// Every lookup key of a stored channel: its config's and the extra ones.
fn channel_keys(c: &Channel) -> Vec<String> {
    let mut keys = c.extra_lookup_keys();
    if let Ok(spec) = sluice_sources::typed::spec_of(c) {
        keys.extend(sluice_channels::lookup_keys(&spec.config));
    }
    keys
}

#[derive(Deserialize)]
struct LookupBody {
    input: String,
}

#[derive(Serialize)]
struct CandidateJson {
    label: String,
    kind: ChannelKind,
    /// guess, low, medium or high.
    confidence: sluice_channels::Confidence,
    spec: ChannelSpec,
    subscribed_channel_id: Option<i64>,
    /// Kinds read through a data provider (Instagram, TikTok, Reddit):
    /// `{platform, available, broker, broker_name, billing, est_cost_usd,
    /// settings_path}`. A preview of these makes one paid call.
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<serde_json::Value>,
}

#[derive(Serialize)]
struct ResultJson {
    title: String,
    description: Option<String>,
    site_url: Option<String>,
    icon_url: Option<String>,
    followers: Option<u64>,
    /// The directory that found it: bluesky, mastodon, lemmy, itunes, or guess (offline).
    source: String,
    kind: ChannelKind,
    label: String,
    spec: ChannelSpec,
    subscribed_channel_id: Option<i64>,
}

fn result_json(channels: &[Channel], r: SearchResult) -> ResultJson {
    ResultJson {
        subscribed_channel_id: subscribed(channels, &r.candidate.spec),
        kind: r.candidate.spec.kind(),
        label: r.candidate.label,
        spec: r.candidate.spec,
        title: r.title,
        description: r.description,
        site_url: r.site_url,
        icon_url: r.icon_url,
        followers: r.followers,
        source: r.source,
    }
}

fn candidate_json(channels: &[Channel], c: Candidate) -> CandidateJson {
    CandidateJson {
        subscribed_channel_id: subscribed(channels, &c.spec),
        kind: c.spec.kind(),
        label: c.label,
        confidence: c.confidence,
        spec: c.spec,
        provider: None,
    }
}

/// Recognises the input right away (no network); for a bare name also
/// searches public directories (only the query leaves the server).
/// Readings of a kind Sluice no longer follows (Reddit) are left out of
/// `candidates` and explained in `notice`; for a subreddit, Lemmy
/// communities of the same name are searched for and suggested instead.
async fn lookup(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<LookupBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let input = body.input.trim();
    if input.is_empty() {
        return Err(ApiError::bad_request("input is required"));
    }
    let channels = state.store.channels(user.id()).await?;
    let mut unsupported: Option<RedditTarget> = None;
    // Other kinds set aside (Goodreads): their reason is the notice.
    let mut other_notice: Option<&'static str> = None;
    // Subreddits are read through the user's data provider, when they have one.
    let reddit_provider = state
        .engine
        .has_broker_for(user.id(), sluice_brokers::Platform::Reddit)
        .await;
    let recognized: Vec<Candidate> = sluice_channels::recognize(input)
        .into_iter()
        .map(|mut c| {
            if reddit_provider
                && let ChannelConfig::Reddit(r) = &mut c.spec.config
                && sluice_channels::brokered::subreddit(r).is_some()
                && r.broker.is_none()
            {
                r.broker = Some(sluice_channels::brokered::AUTO.into());
            }
            c
        })
        .filter(|c| {
            let Some(reason) = c.spec.kind().unsupported() else {
                return true;
            };
            if c.spec.config.broker().is_some() {
                return true;
            }
            if let ChannelConfig::Reddit(r) = &c.spec.config {
                unsupported.get_or_insert_with(|| r.target.clone());
            } else {
                other_notice.get_or_insert(reason);
            }
            false
        })
        .collect();
    let mut candidates: Vec<CandidateJson> = Vec::with_capacity(recognized.len());
    // Broker-read kinds without a provider: say where to add one.
    let mut provider_notice: Option<String> = None;
    for c in recognized {
        let provider = crate::brokers_api::provider_for(&state, user.id(), &c.spec).await?;
        if let Some(p) = &provider
            && p["available"] == false
        {
            provider_notice.get_or_insert_with(|| {
                format!(
                    "{} is read through a data provider. Add your own key (AnyAPI or another) in Settings → Data providers; you pay the provider directly.",
                    c.spec.kind().broker_platform().and_then(sluice_brokers::Platform::parse).map_or("This", |p| p.name())
                )
            });
        }
        let mut json = candidate_json(&channels, c);
        json.provider = provider;
        candidates.push(json);
    }
    let http = state.engine.http().clone();
    let mut results = Vec::new();
    let mut notice = None;
    if let Some(target) = &unsupported {
        let mut suggestion = None;
        if let RedditTarget::Subreddit { name } = target {
            let name = name.split('+').next().unwrap_or(name).to_lowercase();
            let mut found = tokio::time::timeout(
                SEARCH_TIMEOUT,
                sluice_channels::lemmy_communities(&name, &http),
            )
            .await
            .unwrap_or_default();
            found.sort_by_key(|r| std::cmp::Reverse(r.followers));
            // The biggest community with exactly that name.
            suggestion = found.iter().find_map(|r| match &r.candidate.spec.config {
                ChannelConfig::Lemmy(l) if l.target.name() == name => {
                    Some(format!("!{name}@{}", l.instance))
                }
                _ => None,
            });
            results = found
                .into_iter()
                .map(|r| result_json(&channels, r))
                .collect();
        }
        notice = Some(format!(
            "{} Or add a data provider for Reddit in Settings → Data providers.",
            sluice_channels::reddit_unsupported_notice(target, suggestion.as_deref())
        ));
    } else if let Some(reason) = other_notice {
        notice = Some(format!("{reason}."));
    } else if sluice_channels::is_name_query(input) {
        let found = tokio::time::timeout(SEARCH_TIMEOUT, sluice_channels::search(input, &http))
            .await
            .unwrap_or_default();
        results = found
            .into_iter()
            .map(|r| result_json(&channels, r))
            .collect();
    }
    let notice_link =
        (unsupported.is_some() || provider_notice.is_some()).then_some("/settings/providers");
    if notice.is_none() {
        notice = provider_notice;
    }
    Ok(Json(serde_json::json!({
        "candidates": candidates,
        "results": results,
        "notice": notice,
        "notice_link": notice_link,
    })))
}

#[derive(Deserialize)]
struct PreviewBody {
    #[serde(default)]
    spec: Option<ChannelSpec>,
    #[serde(default)]
    input: Option<String>,
}

#[derive(Serialize)]
struct PreviewPostJson {
    /// Social posts have none: the start of their text stands in.
    title: Option<String>,
    author: Option<String>,
    author_avatar: Option<String>,
    author_handle: Option<String>,
    url: String,
    published: Option<String>,
    image: Option<String>,
    engagement: Option<f64>,
    comments: Option<u64>,
    /// Kind-specific structured data, as entries carry it (`extra`).
    #[serde(skip_serializing_if = "Option::is_none")]
    extra: Option<serde_json::Value>,
}

/// Posts per week from post dates: `(n − 1)` gaps over the span between
/// the newest and the oldest. `None` with fewer than two dated posts.
fn posts_per_week(posts: &[FetchedPost]) -> Option<f64> {
    let dates: Vec<i64> = posts
        .iter()
        .filter_map(|p| p.published.map(|d| d.timestamp()))
        .collect();
    let (min, max) = (dates.iter().min()?, dates.iter().max()?);
    if dates.len() < 2 || max <= min {
        return None;
    }
    let weeks = (max - min) as f64 / (7.0 * 86_400.0);
    let rate = (dates.len() - 1) as f64 / weeks;
    Some((rate * 10.0).round() / 10.0)
}

/// Resolves and fetches a channel without storing it.
async fn preview(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<PreviewBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let uid = user.id();
    let specs: Vec<ChannelSpec> = match (body.spec, body.input) {
        (Some(spec), None) => vec![spec],
        (None, Some(input)) => {
            let candidates = sluice_channels::recognize(&input);
            if candidates.is_empty() {
                return Err(ApiError::bad_request(format!(
                    "could not recognise {:?} as a channel",
                    input.trim()
                )));
            }
            candidates.into_iter().map(|c| c.spec).collect()
        }
        _ => return Err(ApiError::bad_request("give spec or input")),
    };
    // A data provider may take minutes (an asynchronous scrape).
    let timeout = if specs.iter().any(|s| s.kind().broker_platform().is_some()) {
        BROKER_PREVIEW_TIMEOUT
    } else {
        PREVIEW_TIMEOUT
    };
    let engine = state.engine.clone();
    let work = async move {
        let mut first_error = None;
        for spec in &specs {
            match engine.preview(uid, spec).await {
                Ok(p) => return Ok(p),
                // `r/rust` says why rather than previewing the Lemmy guess.
                Err(e @ sluice_channels::ChannelError::Unsupported(_)) => return Err(e),
                Err(e) => {
                    first_error.get_or_insert(e);
                }
            }
        }
        Err(first_error.expect("at least one spec"))
    };
    let preview = tokio::time::timeout(timeout, work)
        .await
        .map_err(|_| ApiError::new(StatusCode::GATEWAY_TIMEOUT, "the preview took too long"))??;

    let mut warnings = Vec::new();
    if let Some(blocked) = &preview.blocked {
        warnings.push(blocked.clone());
    }
    let last_post = preview.posts.iter().filter_map(|p| p.published).max();
    let now = chrono::Utc::now();
    if preview.blocked.is_none() {
        if preview.posts.is_empty() {
            warnings.push("No posts right now".to_owned());
        } else if let Some(last) = last_post
            && now - last > chrono::Duration::days(QUIET_DAYS)
        {
            warnings.push("No posts in 6 months".to_owned());
        }
    }
    match preview.spec.kind() {
        ChannelKind::Youtube => {
            warnings.push("Only the last 15 videos are available".to_owned());
        }
        ChannelKind::Apod if preview.note.is_none() => warnings.push(
            "Uses NASA's shared DEMO_KEY (or NASA's APOD feed when the API is busy); a free api.nasa.gov key of your own can be added in the channel's settings"
                .to_owned(),
        ),
        ChannelKind::Website => warnings.push(
            "This page has no feed: Sluice watches it for new links and fetches each article"
                .to_owned(),
        ),
        _ => {}
    }
    if let Some(note) = &preview.note {
        warnings.push(note.clone());
    }
    let posts: Vec<PreviewPostJson> = preview
        .posts
        .iter()
        .take(PREVIEW_POSTS)
        .map(|p| PreviewPostJson {
            title: p.title.clone().or_else(|| {
                p.content_html.as_deref().and_then(|html| {
                    sluice_sources::social::excerpt(html, sluice_sources::social::EXCERPT_CHARS)
                })
            }),
            author: p.author.clone(),
            author_avatar: p.author_avatar.clone(),
            author_handle: p.author_handle.clone(),
            url: p.url.clone(),
            published: p.published.map(sluice_core::time::format),
            image: p.image.clone(),
            engagement: p.engagement,
            comments: p.comments,
            extra: p.extra.clone(),
        })
        .collect();
    let channels = state.store.channels(uid).await?;
    Ok(Json(serde_json::json!({
        "spec": preview.spec,
        "kind": preview.spec.kind(),
        "title": preview.spec.title.clone().or_else(|| preview.title.clone()),
        "site_url": preview.spec.site_url,
        "icon_url": preview.spec.icon_url,
        "posts": posts,
        "posts_per_week": posts_per_week(&preview.posts),
        "last_post_at": last_post.map(sluice_core::time::format),
        "warnings": warnings,
        "subscribed_channel_id": subscribed(&channels, &preview.spec),
    })))
}

// ---- integrations --------------------------------------------------------------

async fn integrations_json(state: &AppState, user_id: i64) -> ApiResult<serde_json::Value> {
    let reddit = state
        .store
        .integration(user_id, sluice_store::REDDIT_CLIENT_ID)
        .await?;
    let nasa = state
        .store
        .integration(user_id, sluice_store::NASA_API_KEY)
        .await?;
    Ok(serde_json::json!({
        "reddit_client_id_set": reddit.is_some(),
        "nasa_api_key_set": nasa.is_some(),
    }))
}

async fn get_integrations(
    State(state): State<AppState>,
    user: NativeUser,
) -> ApiResult<Json<serde_json::Value>> {
    Ok(Json(integrations_json(&state, user.id()).await?))
}

#[derive(Deserialize)]
struct IntegrationsBody {
    /// A Reddit "installed app" client id; null removes it.
    #[serde(default, deserialize_with = "double_option")]
    reddit_client_id: Option<Option<String>>,
    /// An api.nasa.gov key for APOD channels; null removes it.
    #[serde(default, deserialize_with = "double_option")]
    nasa_api_key: Option<Option<String>>,
}

async fn put_integrations(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<IntegrationsBody>,
) -> ApiResult<Json<serde_json::Value>> {
    if let Some(value) = body.reddit_client_id {
        let value = value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
        if let Some(id) = &value
            && (!(8..=64).contains(&id.len())
                || !id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        {
            return Err(ApiError::bad_request(
                "reddit_client_id must be the client id of an installed app (letters, digits, - and _)",
            ));
        }
        state
            .store
            .set_integration(user.id(), sluice_store::REDDIT_CLIENT_ID, value.as_deref())
            .await?;
    }
    if let Some(value) = body.nasa_api_key {
        let value = value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
        if let Some(key) = &value
            && (!(8..=80).contains(&key.len()) || !key.chars().all(|c| c.is_ascii_alphanumeric()))
        {
            return Err(ApiError::bad_request(
                "nasa_api_key must be the key api.nasa.gov sent you (letters and digits)",
            ));
        }
        state
            .store
            .set_integration(user.id(), sluice_store::NASA_API_KEY, value.as_deref())
            .await?;
    }
    Ok(Json(integrations_json(&state, user.id()).await?))
}
