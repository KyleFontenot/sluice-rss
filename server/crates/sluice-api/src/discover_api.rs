//! Discover (`/discover/...`): the daily edition of posts from sources the
//! user doesn't follow, reactions, the interest profile, suggested
//! channels and following from Discover; plus adaptive proportions for
//! Feeds (`/feeds/{id}/adaptive`). The model is in `sluice-discover`, the
//! pool in the engine, the tables in migration 0024. See docs/API.md
//! ("Discover").

use std::collections::{HashMap, HashSet};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sluice_core::time;
use sluice_discover::catalog::{self, kind_label};
use sluice_discover::features::{self, Features, Idf, KEYWORD, KIND, SOURCE, TOPIC};
use sluice_discover::recommend::{self, SourceInfo, Why};
use sluice_discover::{
    Candidate, EditAction, Options, Profile, Reason, Signal, SignalKind, compose, explore_share,
    signal_value,
};
use sluice_sources::SubscribeError;
use sluice_store::{Channel, DiscoverPost, DiscoverSource, Edition, NewEditionItem, NewSignal};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::native::{NativeUser, channel_json};

/// A new edition comes when the last is this old.
pub const EDITION_HOURS: i64 = 18;
/// Stories in an edition.
pub const EDITION_SIZE: usize = 24;
/// An edition with fewer stories than this is remade when the pool has
/// grown (the first one, made while the pool warms up).
const THIN_EDITION: usize = 12;
/// Below this many checked sources the pool is warmed up.
const WARM_SOURCES: i64 = 40;
/// Candidate posts are at most this old.
const CANDIDATE_DAYS: i64 = 21;
/// Posts of the last few editions aren't shown again.
const RECENT_EDITIONS: i64 = 4;
/// Most signals in one request.
const MAX_SIGNALS: usize = 200;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/discover/edition", get(current_edition))
        .route("/discover/editions", get(list_editions).post(new_edition))
        .route("/discover/editions/{id}", get(get_edition))
        .route("/discover/posts/{id}", get(get_post))
        .route("/discover/posts/{id}/article", post(post_article))
        .route("/discover/signals", post(add_signals))
        .route("/discover/interests", get(get_interests).put(edit_interest))
        .route("/discover/suggestions", get(get_suggestions))
        .route("/discover/sources", get(list_sources))
        .route("/discover/sources/{id}", get(get_source))
        .route("/discover/sources/{id}/follow", post(follow_source))
        .route(
            "/discover/sources/{id}/hide",
            post(hide_source).delete(unhide_source),
        )
        .route("/discover/sources/{id}/dismiss", post(dismiss_source))
        .route("/discover/profile", axum::routing::delete(forget_profile))
        .route("/feeds/{id}/adaptive", put(set_adaptive).get(get_adaptive))
}

// ---- labels and wire types ----------------------------------------------------

fn label(id: &str) -> String {
    catalog::bundled().label(id)
}

fn feature_label(feature: &str) -> String {
    let bare = features::bare(feature);
    match features::family(feature) {
        TOPIC => label(bare),
        KIND => kind_label(bare),
        _ => bare.to_owned(),
    }
}

fn feature_kind(feature: &str) -> &'static str {
    match features::family(feature) {
        TOPIC => "interest",
        KEYWORD => "keyword",
        KIND => "type",
        SOURCE => "source",
        _ => "other",
    }
}

#[derive(Serialize, Clone)]
struct InterestRef {
    id: String,
    title: String,
}

#[derive(Serialize, Clone)]
struct SourceJson {
    id: i64,
    key: String,
    title: String,
    kind: String,
    brand: &'static str,
    site_url: String,
    description: String,
    icon_url: Option<String>,
    interests: Vec<InterestRef>,
    tags: Vec<String>,
    posts_per_week: f64,
    /// `catalog`, or `linked` for a source found through your channels.
    origin: String,
    /// For a linked source: which of your channels links to it, how often.
    linked_from: Option<Value>,
    /// `followed`, `hidden`, `dismissed` (its follow prompt) or null.
    state: Option<String>,
    /// The channel it became, when followed.
    channel_id: Option<i64>,
}

/// The user's view of the pool's sources: states and links.
struct UserView {
    states: HashMap<i64, (String, Option<i64>)>,
    links: HashMap<i64, (String, i64)>,
}

impl UserView {
    async fn load(state: &AppState, user_id: i64) -> ApiResult<Self> {
        let states = state
            .store
            .user_sources(user_id)
            .await?
            .into_iter()
            .map(|u| (u.source_id, (u.state, u.channel_id)))
            .collect();
        let links = state
            .store
            .source_links(user_id)
            .await?
            .into_iter()
            .map(|l| (l.source_id, (l.from_title, l.mentions)))
            .collect();
        Ok(Self { states, links })
    }

    fn state(&self, id: i64) -> Option<&str> {
        self.states.get(&id).map(|(s, _)| s.as_str())
    }

    fn source_json(&self, s: &DiscoverSource) -> SourceJson {
        source_json(
            s.id,
            &s.key,
            &s.title,
            &s.kind,
            &s.input,
            &s.site_url,
            &s.description,
            s.icon_url.clone(),
            &s.interests(),
            s.tags(),
            s.posts_per_week,
            &s.origin,
            self,
        )
    }

    fn post_source_json(&self, p: &DiscoverPost) -> SourceJson {
        source_json(
            p.source_id,
            &p.source_key,
            &p.source_title,
            &p.source_kind,
            &p.url,
            &p.source_site_url,
            "",
            p.source_icon_url.clone(),
            &p.interests(),
            vec![],
            0.0,
            &p.source_origin,
            self,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn source_json(
    id: i64,
    key: &str,
    title: &str,
    kind: &str,
    address: &str,
    site_url: &str,
    description: &str,
    icon_url: Option<String>,
    interests: &[String],
    tags: Vec<String>,
    posts_per_week: f64,
    origin: &str,
    view: &UserView,
) -> SourceJson {
    let (state, channel_id) = view
        .states
        .get(&id)
        .map_or((None, None), |(s, c)| (Some(s.clone()), *c));
    SourceJson {
        id,
        key: key.to_owned(),
        title: title.to_owned(),
        kind: kind.to_owned(),
        brand: sluice_channels::brand(kind, address, Some(site_url).filter(|s| !s.is_empty())),
        site_url: site_url.to_owned(),
        description: description.to_owned(),
        icon_url,
        interests: interests
            .iter()
            .map(|i| InterestRef {
                id: i.clone(),
                title: label(i),
            })
            .collect(),
        tags,
        posts_per_week,
        origin: origin.to_owned(),
        linked_from: view
            .links
            .get(&id)
            .map(|(from, n)| json!({ "from": from, "mentions": n })),
        state,
        channel_id,
    }
}

/// A candidate post in the shape of an entry (so clients can reuse their
/// entry views), plus its source. `channel_id` is the source id negated: it
/// never names one of the user's channels.
#[derive(Serialize)]
struct PostJson {
    id: i64,
    channel_id: i64,
    source_id: i64,
    url: String,
    title: String,
    author: Option<String>,
    content: String,
    published_at: String,
    created_at: String,
    changed_at: String,
    status: &'static str,
    starred: bool,
    comments_url: Option<String>,
    enclosures: Value,
    reading_time: i64,
    filtered_reason: Option<String>,
    score: i64,
    full_text: bool,
    thin: bool,
    also_in: Vec<i64>,
    saved_at: Option<String>,
    ai: Option<Value>,
    summary: Option<String>,
    engagement: Option<f64>,
    comment_count: Option<i64>,
    is_social: bool,
    author_avatar: Option<String>,
    author_handle: Option<String>,
    video_id: Option<String>,
    video_kind: Option<String>,
    duration_seconds: Option<i64>,
    prominence: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    extra: Option<Value>,
    image: Option<String>,
    words: i64,
}

/// A post's headline: its title, or for an untitled (social) post the
/// start of its text.
fn headline(p: &DiscoverPost) -> String {
    let t = p.title.trim();
    if !t.is_empty() && t != p.url {
        return t.to_owned();
    }
    let text = sluice_sources::parse::plain_text(&p.content);
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= 90 {
        return text;
    }
    let cut: String = text.chars().take(90).collect();
    let cut = cut.rsplit_once(' ').map_or(cut.as_str(), |(a, _)| a);
    format!("{cut}…")
}

fn post_json(p: &DiscoverPost, opened: bool, full: bool) -> PostJson {
    let extra: Option<Value> = p
        .extra
        .as_deref()
        .and_then(|x| serde_json::from_str(x).ok());
    let duration = extra
        .as_ref()
        .and_then(|x| x.get("duration"))
        .and_then(Value::as_i64);
    let content = if full {
        p.full_content.clone().unwrap_or_else(|| p.content.clone())
    } else {
        p.content.clone()
    };
    PostJson {
        id: p.id,
        channel_id: -p.source_id,
        source_id: p.source_id,
        url: p.url.clone(),
        title: headline(p),
        author: p.author.clone(),
        content,
        published_at: p.published_at.clone(),
        created_at: p.fetched_at.clone(),
        changed_at: p.fetched_at.clone(),
        status: if opened { "read" } else { "unread" },
        starred: false,
        comments_url: p.comments_url.clone(),
        enclosures: serde_json::from_str(&p.enclosures).unwrap_or_else(|_| json!([])),
        reading_time: (p.words + 229) / 230,
        filtered_reason: None,
        score: 0,
        full_text: full && p.full_content.is_some(),
        thin: !p.social && p.words < 50 && p.full_content.is_none(),
        also_in: vec![],
        saved_at: None,
        ai: None,
        summary: None,
        engagement: p.engagement,
        comment_count: p.comment_count,
        is_social: p.social,
        author_avatar: p.author_avatar.clone(),
        author_handle: p.author_handle.clone(),
        video_id: sluice_channels::video::video_id(&p.url),
        video_kind: None,
        duration_seconds: duration,
        prominence: 0,
        extra,
        image: p.image.clone(),
        words: p.words,
    }
}

fn reason_json(r: &Reason) -> Value {
    let mut v = serde_json::to_value(r).unwrap_or_else(|_| json!({}));
    v["text"] = json!(r.text(&label, &kind_label));
    v
}

fn why_json(w: &Why) -> Value {
    let mut v = serde_json::to_value(w).unwrap_or_else(|_| json!({}));
    v["text"] = json!(w.text(&label, &kind_label));
    v
}

// ---- the profile ----------------------------------------------------------------

/// Interests of the user's own channels, where Sluice knows them: a channel
/// that is a Discover source (or a feed of the feed catalog whose topic is
/// also a Discover interest) carries that source's interests.
async fn channel_interests(
    state: &AppState,
    channels: &[Channel],
) -> ApiResult<HashMap<i64, Vec<String>>> {
    let mut by_key: HashMap<String, Vec<String>> = HashMap::new();
    let known: HashSet<&str> = catalog::bundled()
        .interests
        .iter()
        .map(|i| i.id.as_str())
        .collect();
    for f in &sluice_sources::catalog::bundled().feeds {
        if known.contains(f.topic.as_str()) {
            by_key.insert(
                sluice_sources::catalog::url_key(&f.feed_url),
                vec![f.topic.clone()],
            );
        }
    }
    for s in state.store.discover_sources().await? {
        by_key.insert(sluice_sources::catalog::url_key(&s.input), s.interests());
    }
    Ok(channels
        .iter()
        .filter_map(|c| {
            by_key
                .get(&sluice_sources::catalog::url_key(&c.feed_url))
                .map(|i| (c.id, i.clone()))
        })
        .collect())
}

/// Features of one of the user's own entries.
fn entry_features(title: &str, html: &str, interests: &[String], channel_type: &str) -> Features {
    let text = sluice_sources::parse::plain_text(html);
    let kws = features::keywords(title, &text);
    let mut f = features::post_features(interests, channel_type, "", &kws, &Idf::default());
    // Own channels aren't Discover sources.
    f.retain(|(n, _)| !n.starts_with(SOURCE));
    f
}

fn unix(ts: &str) -> i64 {
    time::parse(ts).map_or(0, |t| t.timestamp())
}

/// Everything the model needs, built from the stored signals, the user's
/// starred and saved entries, and their edits.
async fn load_profile(state: &AppState, user_id: i64) -> ApiResult<Profile> {
    let since = time::format(time::now() - chrono::Duration::days(sluice_store::KEEP_SIGNALS_DAYS));
    let rows = state.store.discover_signals(user_id, &since).await?;
    let mut signals: Vec<Signal> = rows
        .into_iter()
        .filter_map(|r| {
            Some(Signal {
                kind: SignalKind::parse(&r.kind)?,
                value: r.value,
                at: unix(&r.created_at),
                features: serde_json::from_str(&r.features).unwrap_or_default(),
                title: r.title,
                source: r.source_key,
            })
        })
        .collect();
    let channels = state.store.channels(user_id).await?;
    let interests = channel_interests(state, &channels).await?;
    let types: HashMap<i64, String> = channels
        .iter()
        .map(|c| (c.id, c.channel_type.clone()))
        .collect();
    let since_fav = time::format(time::now() - chrono::Duration::days(120));
    for (_, channel_id, title, content, starred, saved, at) in state
        .store
        .favourite_entries(user_id, &since_fav, 200)
        .await?
    {
        let kind = if starred {
            SignalKind::Star
        } else if saved {
            SignalKind::Save
        } else {
            continue;
        };
        let f = entry_features(
            &title,
            &content,
            interests.get(&channel_id).map_or(&[][..], Vec::as_slice),
            types.get(&channel_id).map_or("rss", String::as_str),
        );
        signals.push(Signal {
            kind,
            value: signal_value(kind, 0.0, 0),
            at: unix(&at),
            features: f,
            title,
            source: None,
        });
    }
    let edits: Vec<(String, EditAction)> = state
        .store
        .interest_edits(user_id)
        .await?
        .into_iter()
        .filter_map(|(f, a)| {
            let a = match a.as_str() {
                "mute" => EditAction::Mute,
                "boost" => EditAction::Boost,
                _ => return None,
            };
            Some((f, a))
        })
        .collect();
    Ok(Profile::build(&signals, &edits, time::now().timestamp()))
}

/// Marks pool sources the user already has as channels (however they were
/// added) as followed, so they leave the pool.
async fn sync_followed(state: &AppState, user_id: i64, view: &mut UserView) -> ApiResult<()> {
    let channels = state.store.channels(user_id).await?;
    let mut by_url: HashMap<String, i64> = HashMap::new();
    let mut by_config: HashMap<(String, String), i64> = HashMap::new();
    for c in &channels {
        by_url.insert(sluice_sources::catalog::url_key(&c.feed_url), c.id);
        if let Some(cfg) = c
            .config
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
        {
            by_config.insert((c.channel_type.clone(), cfg.to_string()), c.id);
        }
    }
    for s in state.store.discover_sources().await? {
        if view.state(s.id) == Some("followed") {
            continue;
        }
        let mut found = by_url
            .get(&sluice_sources::catalog::url_key(&s.input))
            .copied();
        if found.is_none()
            && let Some(spec) = s
                .spec
                .as_deref()
                .and_then(|j| serde_json::from_str::<sluice_channels::ChannelSpec>(j).ok())
        {
            found = by_config
                .get(&(
                    spec.kind().to_string(),
                    spec.config.config_json().to_string(),
                ))
                .copied()
                .or_else(|| {
                    spec.fetch_url
                        .as_deref()
                        .and_then(|u| by_url.get(&sluice_sources::catalog::url_key(u)).copied())
                });
        }
        if let Some(channel_id) = found {
            state
                .store
                .set_user_source(user_id, s.id, "followed", Some(channel_id))
                .await?;
            view.states
                .insert(s.id, ("followed".into(), Some(channel_id)));
        }
    }
    Ok(())
}

fn source_infos(
    sources: &[DiscoverSource],
    view: &UserView,
    profile_only_linked: bool,
) -> Vec<SourceInfo> {
    sources
        .iter()
        .filter(|s| s.origin == "catalog" || view.links.contains_key(&s.id) || !profile_only_linked)
        .map(|s| SourceInfo {
            key: s.key.clone(),
            title: s.title.clone(),
            kind: s.kind.clone(),
            topics: s.interests(),
            excluded: view.state(s.id).is_some(),
            linked_from: view
                .links
                .get(&s.id)
                .map(|(from, n)| (from.clone(), usize::try_from(*n).unwrap_or(0))),
        })
        .collect()
}

// ---- editions ---------------------------------------------------------------------

/// Quality of each candidate: its engagement against its source's usual
/// (the median of the source's candidates), squashed into 0..1; 0.5 when
/// the source reports none.
fn qualities(posts: &[DiscoverPost]) -> HashMap<i64, f64> {
    let mut by_source: HashMap<i64, Vec<f64>> = HashMap::new();
    for p in posts {
        if let Some(e) = p.engagement {
            by_source.entry(p.source_id).or_default().push(e);
        }
    }
    let medians: HashMap<i64, f64> = by_source
        .into_iter()
        .map(|(s, mut v)| {
            v.sort_by(f64::total_cmp);
            (s, v[v.len() / 2])
        })
        .collect();
    posts
        .iter()
        .map(|p| {
            let q = match (p.engagement, medians.get(&p.source_id)) {
                (Some(e), Some(m)) => {
                    let r = (e + 1.0) / (m + 1.0);
                    r / (1.0 + r)
                }
                _ => 0.5,
            };
            (p.id, q)
        })
        .collect()
}

/// Builds and stores a new edition. `None` when the pool has nothing yet.
async fn make_edition(state: &AppState, user_id: i64) -> ApiResult<Option<Edition>> {
    let since = time::format(time::now() - chrono::Duration::days(CANDIDATE_DAYS));
    let posts = state
        .store
        .discover_candidates(user_id, &since, RECENT_EDITIONS, 4)
        .await?;
    if posts.is_empty() {
        return Ok(None);
    }
    let profile = load_profile(state, user_id).await?;
    let docs: Vec<Vec<String>> = posts.iter().map(DiscoverPost::keywords).collect();
    let idf = Idf::from_docs(docs.iter().map(Vec::as_slice));
    let quality = qualities(&posts);
    let candidates: Vec<Candidate> = posts
        .iter()
        .zip(&docs)
        .map(|(p, kws)| {
            let topics = p.interests();
            Candidate {
                post_id: p.id,
                source_key: p.source_key.clone(),
                source_title: p.source_title.clone(),
                kind: p.source_kind.clone(),
                features: features::post_features(
                    &topics,
                    &p.source_kind,
                    &p.source_key,
                    kws,
                    &idf,
                ),
                topics,
                published: unix(&p.published_at),
                quality: quality.get(&p.id).copied().unwrap_or(0.5),
                title: headline(p),
            }
        })
        .collect();
    let now = time::now();
    let seed = u64::from(now.timestamp_subsec_nanos())
        ^ (now.timestamp().unsigned_abs() << 20)
        ^ user_id.unsigned_abs();
    let share = explore_share(&profile);
    let picks = compose(
        &candidates,
        &profile,
        &Options {
            size: EDITION_SIZE,
            seed,
            now: now.timestamp(),
            explore: Some(share),
            ..Options::default()
        },
    );
    // The front page leads with a headline story, not a short social post.
    let mut picks = picks;
    if let Some(i) = picks.iter().position(|p| {
        posts
            .iter()
            .find(|x| x.id == p.post_id)
            .is_some_and(|x| !x.social && !x.title.trim().is_empty())
    }) {
        let lead = picks.remove(i);
        picks.insert(0, lead);
    }
    let items: Vec<NewEditionItem> = picks
        .iter()
        .map(|p| NewEditionItem {
            post_id: p.post_id,
            mode: p.mode.as_str().to_owned(),
            reason: serde_json::to_string(&p.reason).unwrap_or_default(),
            score: p.score,
        })
        .collect();
    let edition = state
        .store
        .create_edition(
            user_id,
            share,
            i64::from_ne_bytes(seed.to_ne_bytes()),
            &items,
        )
        .await?;
    Ok(Some(edition))
}

#[derive(Serialize)]
struct EditionJson {
    id: i64,
    number: i64,
    created_at: String,
    /// The share of stories that test something new.
    explore_share: f64,
}

/// An edition with its stories, follow prompts and the pool's state.
async fn edition_json(
    state: &AppState,
    user_id: i64,
    edition: Option<&Edition>,
    view: &UserView,
) -> ApiResult<Value> {
    let pool = state.store.discover_pool_stats().await?;
    let warming = pool.fetched < WARM_SOURCES.min(pool.sources);
    let Some(edition) = edition else {
        return Ok(json!({
            "edition": null, "items": [], "follow_prompts": [], "pool": pool, "warming": true,
        }));
    };
    let items = state.store.edition_items(edition.id).await?;
    let ids: Vec<i64> = items.iter().map(|i| i.post.id).collect();
    let mut reactions: HashMap<i64, HashSet<String>> = HashMap::new();
    for (post_id, kind) in state.store.discover_reactions(user_id, &ids).await? {
        reactions.entry(post_id).or_default().insert(kind);
    }
    let items: Vec<Value> = items
        .iter()
        .map(|i| {
            let r = reactions.get(&i.post.id);
            let has = |k: &str| r.is_some_and(|r| r.contains(k));
            let reason: Option<Reason> = serde_json::from_str(&i.reason).ok();
            json!({
                "position": i.position,
                "mode": i.mode,
                "reason": reason.as_ref().map(reason_json),
                "reaction": if has("more") { Some("more") } else if has("less") { Some("less") } else { None },
                "opened": has("open") || has("dwell"),
                "saved": has("save"),
                "post": post_json(&i.post, has("open") || has("dwell"), false),
                "source": view.post_source_json(&i.post),
            })
        })
        .collect();
    let prompts = follow_prompts_json(state, user_id, view, None).await?;
    Ok(json!({
        "edition": EditionJson {
            id: edition.id,
            number: edition.number,
            created_at: edition.created_at.clone(),
            explore_share: (edition.explore * 100.0).round() / 100.0,
        },
        "items": items,
        "follow_prompts": prompts,
        "pool": pool,
        "warming": warming,
    }))
}

async fn follow_prompts_json(
    state: &AppState,
    user_id: i64,
    view: &UserView,
    only: Option<&str>,
) -> ApiResult<Vec<Value>> {
    let profile = load_profile(state, user_id).await?;
    let sources = state.store.discover_sources().await?;
    let infos = source_infos(&sources, view, true);
    let by_key: HashMap<&str, &DiscoverSource> =
        sources.iter().map(|s| (s.key.as_str(), s)).collect();
    Ok(recommend::follow_prompts(&profile, &infos)
        .into_iter()
        .filter(|s| only.is_none_or(|k| k == s.key))
        .take(3)
        .filter_map(|s| {
            let src = by_key.get(s.key.as_str())?;
            Some(json!({
                "source": view.source_json(src),
                "reasons": s.reasons.iter().map(why_json).collect::<Vec<_>>(),
            }))
        })
        .collect())
}

/// Starts warming the pool when it is thin.
async fn warm_if_needed(state: &AppState) -> ApiResult<()> {
    state.engine.sync_discover_catalog().await?;
    let pool = state.store.discover_pool_stats().await?;
    if pool.fetched < WARM_SOURCES.min(pool.sources) {
        state.engine.spawn_discover_warmup();
    }
    Ok(())
}

/// Today's edition: the latest, or a new one when it is older than
/// [`EDITION_HOURS`] (or thin while the pool was warming up).
async fn current_edition(
    State(state): State<AppState>,
    user: NativeUser,
) -> ApiResult<Json<Value>> {
    let uid = user.id();
    warm_if_needed(&state).await?;
    let mut view = UserView::load(&state, uid).await?;
    sync_followed(&state, uid, &mut view).await?;
    let latest = state.store.latest_edition(uid).await?;
    let stale = match &latest {
        None => true,
        Some(e) => {
            let age = time::now().timestamp() - unix(&e.created_at);
            let thin = age < EDITION_HOURS * 3600
                && state.store.edition_items(e.id).await?.len() < THIN_EDITION
                && age > 60;
            age > EDITION_HOURS * 3600 || thin
        }
    };
    let edition = if stale {
        match make_edition(&state, uid).await? {
            Some(e) => Some(e),
            None => latest,
        }
    } else {
        latest
    };
    Ok(Json(
        edition_json(&state, uid, edition.as_ref(), &view).await?,
    ))
}

/// A new edition now ("New edition").
async fn new_edition(State(state): State<AppState>, user: NativeUser) -> ApiResult<Response> {
    let uid = user.id();
    warm_if_needed(&state).await?;
    let mut view = UserView::load(&state, uid).await?;
    sync_followed(&state, uid, &mut view).await?;
    let edition = make_edition(&state, uid).await?;
    let status = if edition.is_some() {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    let body = edition_json(&state, uid, edition.as_ref(), &view).await?;
    Ok((status, Json(body)).into_response())
}

async fn list_editions(State(state): State<AppState>, user: NativeUser) -> ApiResult<Json<Value>> {
    let editions: Vec<EditionJson> = state
        .store
        .editions(user.id(), 30)
        .await?
        .into_iter()
        .map(|e| EditionJson {
            id: e.id,
            number: e.number,
            created_at: e.created_at,
            explore_share: (e.explore * 100.0).round() / 100.0,
        })
        .collect();
    Ok(Json(json!({ "editions": editions })))
}

async fn get_edition(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let edition = state.store.edition(user.id(), id).await?;
    let view = UserView::load(&state, user.id()).await?;
    Ok(Json(
        edition_json(&state, user.id(), Some(&edition), &view).await?,
    ))
}

// ---- posts ---------------------------------------------------------------------------

/// A candidate post is readable by any signed-in user while it is in the
/// pool (the pool is shared); linked sources' posts only by users they were
/// found for.
async fn readable_post(state: &AppState, user_id: i64, id: i64) -> ApiResult<DiscoverPost> {
    let post = state.store.discover_post(id).await?;
    if post.source_origin != "catalog" {
        let view = UserView::load(state, user_id).await?;
        if !view.links.contains_key(&post.source_id) {
            return Err(ApiError::not_found());
        }
    }
    Ok(post)
}

async fn get_post(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let post = readable_post(&state, user.id(), id).await?;
    let view = UserView::load(&state, user.id()).await?;
    let reactions = state.store.discover_reactions(user.id(), &[id]).await?;
    let has = |k: &str| reactions.iter().any(|(_, r)| r == k);
    Ok(Json(json!({
        "post": post_json(&post, has("open") || has("dwell"), true),
        "source": view.post_source_json(&post),
        "reaction": if has("more") { Some("more") } else if has("less") { Some("less") } else { None },
        "saved": has("save"),
    })))
}

/// Fetches the article behind a post (Readability), kept for next time.
async fn post_article(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    readable_post(&state, user.id(), id).await?;
    let article = state.engine.discover_article(id).await?;
    let post = state.store.discover_post(id).await?;
    if article.is_none() {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "no readable article on that page",
        ));
    }
    Ok(Json(json!({ "post": post_json(&post, true, true) })))
}

// ---- signals ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct SignalIn {
    /// A Discover post…
    post_id: Option<i64>,
    /// …or one of the user's own entries.
    entry_id: Option<i64>,
    kind: String,
    /// Dwell: seconds spent reading.
    seconds: Option<f64>,
    /// Take back a thumb (`more`/`less`) or a save.
    #[serde(default)]
    undo: bool,
    /// When it happened (RFC 3339), for signals queued offline; defaults to now.
    at: Option<String>,
}

/// The user's channels' interests and types, by channel id.
type ChannelFacts = (HashMap<i64, Vec<String>>, HashMap<i64, String>);

#[derive(Deserialize)]
struct SignalsBody {
    signals: Vec<SignalIn>,
}

fn features_json(f: &Features) -> String {
    serde_json::to_string(f).unwrap_or_else(|_| "[]".into())
}

/// When a signal happened: as the client says (offline queues), never in
/// the future nor more than a week back.
fn signal_time(at: Option<&str>) -> Option<String> {
    let t = time::parse(at?)?;
    let now = time::now();
    (t <= now && t > now - chrono::Duration::days(7)).then(|| time::format(t))
}

/// Records reactions, batched: thumbs and saves on Discover posts (`undo`
/// takes one back; a thumb replaces the opposite one), opens, reading time
/// and quick skips; the same on the user's own entries (`entry_id`), which
/// teach the interest model and adaptive proportions. Answers with the
/// follow prompt a like just earned, if any.
async fn add_signals(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<SignalsBody>,
) -> ApiResult<Json<Value>> {
    let uid = user.id();
    if body.signals.len() > MAX_SIGNALS {
        return Err(ApiError::bad_request(format!(
            "at most {MAX_SIGNALS} signals at once"
        )));
    }
    let mut out: Vec<NewSignal> = Vec::new();
    let mut liked_source: Option<String> = None;
    let mut channels: Option<ChannelFacts> = None;
    for s in &body.signals {
        let kind = SignalKind::parse(&s.kind)
            .ok_or_else(|| ApiError::bad_request(format!("unknown signal kind {:?}", s.kind)))?;
        if matches!(kind, SignalKind::Follow | SignalKind::Hide) {
            return Err(ApiError::bad_request(
                "follow and hide have their own routes (/discover/sources/{id}/follow, /hide)",
            ));
        }
        let seconds = s.seconds.unwrap_or(0.0);
        if !(0.0..=36_000.0).contains(&seconds) {
            return Err(ApiError::bad_request("seconds must be between 0 and 36000"));
        }
        let created_at = signal_time(s.at.as_deref());
        match (s.post_id, s.entry_id) {
            (Some(post_id), None) => {
                let post = readable_post(&state, uid, post_id).await?;
                if s.undo || matches!(kind, SignalKind::More | SignalKind::Less) {
                    let undo: &[&str] = match kind {
                        SignalKind::More | SignalKind::Less => &["more", "less"],
                        SignalKind::Save => &["save"],
                        _ => &[],
                    };
                    state
                        .store
                        .remove_discover_signals(uid, post_id, undo)
                        .await?;
                    if s.undo {
                        continue;
                    }
                }
                let kws = post.keywords();
                let f = features::post_features(
                    &post.interests(),
                    &post.source_kind,
                    &post.source_key,
                    &kws,
                    &Idf::default(),
                );
                let words = usize::try_from(post.words).unwrap_or(0);
                let value = signal_value(kind, seconds, words);
                if value >= sluice_discover::model::LIKED {
                    liked_source = Some(post.source_key.clone());
                }
                if kind == SignalKind::Save {
                    // Saving also puts the page on the reading list.
                    let engine = std::sync::Arc::clone(&state.engine);
                    let url = post.url.clone();
                    tokio::spawn(async move {
                        if let Err(e) = engine.save_url(uid, &url).await {
                            tracing::debug!(error = %e, "could not save a Discover post");
                        }
                    });
                }
                out.push(NewSignal {
                    kind: kind.as_str().into(),
                    value,
                    post_id: Some(post_id),
                    source_id: Some(post.source_id),
                    source_key: Some(post.source_key.clone()),
                    title: headline(&post),
                    features: features_json(&f),
                    created_at,
                    ..NewSignal::default()
                });
            }
            (None, Some(entry_id)) => {
                if s.undo {
                    continue;
                }
                let entry = state.store.entry(uid, entry_id).await?;
                if channels.is_none() {
                    let list = state.store.channels(uid).await?;
                    let interests = channel_interests(&state, &list).await?;
                    let types = list
                        .iter()
                        .map(|c| (c.id, c.channel_type.clone()))
                        .collect();
                    channels = Some((interests, types));
                }
                let (interests, types) = channels.as_ref().expect("loaded above");
                let f = entry_features(
                    &entry.title,
                    &entry.content,
                    interests
                        .get(&entry.channel_id)
                        .map_or(&[][..], Vec::as_slice),
                    types.get(&entry.channel_id).map_or("rss", String::as_str),
                );
                let words = sluice_sources::extract::word_count(&entry.content);
                out.push(NewSignal {
                    kind: kind.as_str().into(),
                    value: signal_value(kind, seconds, words),
                    entry_id: Some(entry_id),
                    channel_id: Some(entry.channel_id),
                    title: entry.title.clone(),
                    features: features_json(&f),
                    created_at,
                    ..NewSignal::default()
                });
            }
            _ => {
                return Err(ApiError::bad_request(
                    "each signal needs exactly one of post_id and entry_id",
                ));
            }
        }
    }
    state.store.add_discover_signals(uid, &out).await?;
    let follow_prompt = match liked_source {
        Some(key) => {
            let view = UserView::load(&state, uid).await?;
            follow_prompts_json(&state, uid, &view, Some(&key))
                .await?
                .into_iter()
                .next()
        }
        None => None,
    };
    Ok(Json(
        json!({ "accepted": out.len(), "follow_prompt": follow_prompt }),
    ))
}

// ---- interests -------------------------------------------------------------------------

/// "You seem into: woodworking, space and F1".
fn summary(labels: &[String]) -> Option<String> {
    match labels {
        [] => None,
        [a] => Some(format!("You seem into {a}.")),
        [rest @ .., last] => Some(format!("You seem into {} and {last}.", rest.join(", "))),
    }
}

async fn get_interests(State(state): State<AppState>, user: NativeUser) -> ApiResult<Json<Value>> {
    let profile = load_profile(&state, user.id()).await?;
    let list = profile.interests(0.4);
    let item = |(f, affinity, confidence): &(String, f64, f64)| {
        let edit = profile.edit(f).map(|e| match e {
            EditAction::Mute => "mute",
            EditAction::Boost => "boost",
        });
        json!({
            "feature": f,
            "kind": feature_kind(f),
            "id": features::bare(f),
            "label": feature_label(f),
            "affinity": (affinity * 100.0).round() / 100.0,
            "confidence": (confidence * 10.0).round() / 10.0,
            "edit": edit,
            "liked": profile.stat(f).map(|s| s.liked.clone()).unwrap_or_default(),
        })
    };
    let liked: Vec<Value> = list
        .iter()
        .filter(|(f, a, _)| *a > 0.1 && profile.edit(f) != Some(EditAction::Mute))
        .take(30)
        .map(item)
        .collect();
    let disliked: Vec<Value> = list
        .iter()
        .rev()
        .filter(|(f, a, _)| *a < -0.1 && profile.edit(f) != Some(EditAction::Mute))
        .take(15)
        .map(item)
        .collect();
    let muted: Vec<Value> = list
        .iter()
        .filter(|(f, _, _)| profile.edit(f) == Some(EditAction::Mute))
        .map(item)
        .collect();
    // The summary names interests first, then strong keywords.
    let mut top: Vec<String> = list
        .iter()
        .filter(|(f, a, _)| {
            *a > 0.2 && f.starts_with(TOPIC) && profile.edit(f) != Some(EditAction::Mute)
        })
        .take(4)
        .map(|(f, _, _)| feature_label(f))
        .collect();
    let named: Vec<String> = top.iter().map(|t| t.to_lowercase()).collect();
    top.extend(
        list.iter()
            .filter(|(f, a, _)| *a > 0.3 && f.starts_with(KEYWORD))
            // Not a keyword the interests already say ("design" after Design).
            .filter(|(f, _, _)| {
                let k = features::bare(f).to_lowercase();
                !named.iter().any(|n| n.contains(&k))
            })
            .take(5usize.saturating_sub(top.len()).min(2))
            .map(|(f, _, _)| feature_label(f)),
    );
    let c = catalog::bundled();
    Ok(Json(json!({
        "summary": summary(&top),
        "liked": liked,
        "disliked": disliked,
        "muted": muted,
        "available": c.interests,
        "stats": {
            "signals": profile.signals,
            "explicit": profile.explicit,
            "explore_share": (explore_share(&profile) * 100.0).round() / 100.0,
        },
    })))
}

#[derive(Deserialize)]
struct EditBody {
    /// `t:<interest>`, `k:<keyword>` or `y:<type>`.
    feature: String,
    /// `mute`, `boost`, or null to clear.
    action: Option<String>,
}

async fn edit_interest(
    State(state): State<AppState>,
    user: NativeUser,
    Json(body): Json<EditBody>,
) -> ApiResult<StatusCode> {
    let fam = features::family(&body.feature);
    let bare = features::bare(&body.feature);
    if !matches!(fam, TOPIC | KEYWORD | KIND) || bare.trim().is_empty() || body.feature.len() > 120
    {
        return Err(ApiError::bad_request(
            "feature must be t:<interest>, k:<keyword> or y:<type>",
        ));
    }
    if fam == TOPIC
        && bare != catalog::LINKED_INTEREST
        && catalog::bundled().interest(bare).is_none()
    {
        return Err(ApiError::bad_request(format!("unknown interest {bare:?}")));
    }
    let action = match body.action.as_deref() {
        None => None,
        Some(a @ ("mute" | "boost")) => Some(a),
        Some(other) => return Err(ApiError::bad_request(format!("unknown action {other:?}"))),
    };
    state
        .store
        .set_interest_edit(user.id(), &body.feature, action)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn forget_profile(State(state): State<AppState>, user: NativeUser) -> ApiResult<StatusCode> {
    state.store.forget_discover(user.id()).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- sources and suggestions --------------------------------------------------------------

#[derive(Deserialize, Default)]
struct LimitQuery {
    limit: Option<usize>,
}

async fn get_suggestions(
    State(state): State<AppState>,
    user: NativeUser,
    Query(q): Query<LimitQuery>,
) -> ApiResult<Json<Value>> {
    let uid = user.id();
    let mut view = UserView::load(&state, uid).await?;
    sync_followed(&state, uid, &mut view).await?;
    let profile = load_profile(&state, uid).await?;
    let sources = state.store.discover_sources().await?;
    let infos = source_infos(&sources, &view, true);
    let by_key: HashMap<&str, &DiscoverSource> =
        sources.iter().map(|s| (s.key.as_str(), s)).collect();
    let mut list = Vec::new();
    for s in recommend::suggestions(&profile, &infos, q.limit.unwrap_or(20).clamp(1, 100)) {
        let Some(src) = by_key.get(s.key.as_str()) else {
            continue;
        };
        let recent: Vec<Value> = state
            .store
            .discover_source_posts(src.id, 3)
            .await?
            .iter()
            .map(|p| json!({ "id": p.id, "title": headline(p), "url": p.url, "published_at": p.published_at }))
            .collect();
        list.push(json!({
            "source": view.source_json(src),
            "score": (s.score * 100.0).round() / 100.0,
            "reasons": s.reasons.iter().map(why_json).collect::<Vec<_>>(),
            "recent": recent,
        }));
    }
    Ok(Json(json!({ "suggestions": list })))
}

#[derive(Deserialize, Default)]
struct SourcesQuery {
    /// `followed`, `hidden` or `dismissed`; all when absent.
    state: Option<String>,
    interest: Option<String>,
}

async fn list_sources(
    State(state): State<AppState>,
    user: NativeUser,
    Query(q): Query<SourcesQuery>,
) -> ApiResult<Json<Value>> {
    let view = UserView::load(&state, user.id()).await?;
    let list: Vec<SourceJson> = state
        .store
        .discover_sources()
        .await?
        .iter()
        .filter(|s| s.origin == "catalog" || view.links.contains_key(&s.id))
        .filter(|s| {
            q.state
                .as_deref()
                .is_none_or(|st| view.state(s.id) == Some(st))
        })
        .filter(|s| {
            q.interest
                .as_deref()
                .is_none_or(|i| s.interests().iter().any(|x| x == i))
        })
        .map(|s| view.source_json(s))
        .collect();
    Ok(Json(json!({ "sources": list })))
}

async fn visible_source(
    state: &AppState,
    user_id: i64,
    id: i64,
) -> ApiResult<(DiscoverSource, UserView)> {
    let source = state.store.discover_source(id).await?;
    let view = UserView::load(state, user_id).await?;
    if source.origin != "catalog" && !view.links.contains_key(&id) {
        return Err(ApiError::not_found());
    }
    Ok((source, view))
}

async fn get_source(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let (source, view) = visible_source(&state, user.id(), id).await?;
    let posts: Vec<PostJson> = state
        .store
        .discover_source_posts(id, 10)
        .await?
        .iter()
        .map(|p| post_json(p, false, false))
        .collect();
    Ok(Json(
        json!({ "source": view.source_json(&source), "posts": posts }),
    ))
}

#[derive(Deserialize, Default)]
struct FollowBody {
    #[serde(default)]
    feed_ids: Vec<i64>,
    weight: Option<f64>,
}

fn source_features(s: &DiscoverSource) -> Features {
    features::post_features(&s.interests(), &s.kind, &s.key, &[], &Idf::default())
}

/// Follows a source: it becomes one of the user's channels (in the Feeds
/// given), leaves the pool, and counts as a strong like.
async fn follow_source(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
    body: axum::body::Bytes,
) -> ApiResult<Response> {
    let uid = user.id();
    let (source, _) = visible_source(&state, uid, id).await?;
    // The body is optional (an empty body or `null` follows into no Feed).
    let body: FollowBody = match serde_json::from_slice::<Option<FollowBody>>(&body) {
        Ok(b) => b.unwrap_or_default(),
        Err(_) if body.iter().all(u8::is_ascii_whitespace) => FollowBody::default(),
        Err(e) => return Err(ApiError::bad_request(format!("invalid body: {e}"))),
    };
    let mut feed_ids = body.feed_ids;
    feed_ids.sort_unstable();
    feed_ids.dedup();
    let spec = source
        .spec
        .as_deref()
        .and_then(|j| serde_json::from_str::<sluice_channels::ChannelSpec>(j).ok());
    let title = Some(source.title.as_str());
    let subscribed = match spec {
        Some(spec) if source.kind != "rss" => {
            state
                .engine
                .subscribe_spec(uid, &spec, &feed_ids, title, body.weight)
                .await
        }
        _ => {
            state
                .engine
                .subscribe_input(uid, &source.input, &feed_ids, title, body.weight)
                .await
        }
    };
    let (channel, status) = match subscribed {
        Ok(c) => (c, StatusCode::CREATED),
        Err(SubscribeError::AlreadySubscribed(existing)) if existing > 0 => {
            (state.store.channel(uid, existing).await?, StatusCode::OK)
        }
        Err(e) => return Err(e.into()),
    };
    state
        .store
        .set_user_source(uid, id, "followed", Some(channel.id))
        .await?;
    state
        .store
        .add_discover_signals(
            uid,
            &[NewSignal {
                kind: "follow".into(),
                value: signal_value(SignalKind::Follow, 0.0, 0),
                source_id: Some(id),
                source_key: Some(source.key.clone()),
                title: source.title.clone(),
                features: features_json(&source_features(&source)),
                ..NewSignal::default()
            }],
        )
        .await?;
    let view = UserView::load(&state, uid).await?;
    let body = json!({
        "channel": channel_json(&state, uid, &channel).await?,
        "source": view.source_json(&source),
    });
    Ok((status, Json(body)).into_response())
}

/// Hides a source: none of its posts again, and a strong dislike.
async fn hide_source(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    let uid = user.id();
    let (source, view) = visible_source(&state, uid, id).await?;
    if view.state(id) == Some("followed") {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "you follow this source",
        ));
    }
    state.store.set_user_source(uid, id, "hidden", None).await?;
    state
        .store
        .add_discover_signals(
            uid,
            &[NewSignal {
                kind: "hide".into(),
                value: signal_value(SignalKind::Hide, 0.0, 0),
                source_id: Some(id),
                source_key: Some(source.key.clone()),
                title: source.title.clone(),
                // Only the source and its type: hiding one source says little
                // about its interests.
                features: features_json(
                    &source_features(&source)
                        .into_iter()
                        .filter(|(f, _)| !f.starts_with(TOPIC))
                        .collect(),
                ),
                ..NewSignal::default()
            }],
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn unhide_source(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    let uid = user.id();
    let (source, view) = visible_source(&state, uid, id).await?;
    if view.state(id) == Some("hidden") {
        state.store.clear_user_source(uid, id).await?;
        // The dislike that came with hiding goes too.
        state
            .store
            .remove_source_signals(uid, source.id, &["hide"])
            .await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Dismisses a source's follow prompt (it stays in the pool).
async fn dismiss_source(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    let uid = user.id();
    let (_, view) = visible_source(&state, uid, id).await?;
    if view.state(id).is_none() {
        state
            .store
            .set_user_source(uid, id, "dismissed", None)
            .await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

// ---- adaptive proportions -------------------------------------------------------------------

/// Nudge factors are rounded to this step, so a Feed's composition (and
/// its readers' scroll positions) only changes when engagement really moved.
const NUDGE_STEP: f64 = 0.1;

async fn nudges(
    state: &AppState,
    user_id: i64,
    channel_ids: &[i64],
) -> ApiResult<Vec<sluice_discover::adaptive::Nudge>> {
    let since = time::format(time::now() - chrono::Duration::days(120));
    let signals: Vec<sluice_discover::adaptive::Engagement> = state
        .store
        .channel_engagement(user_id, &since)
        .await?
        .into_iter()
        .map(
            |(channel_id, value, at)| sluice_discover::adaptive::Engagement {
                channel_id,
                value,
                at: unix(&at),
            },
        )
        .collect();
    let mut list =
        sluice_discover::adaptive::nudges(channel_ids, &signals, time::now().timestamp());
    for n in &mut list {
        n.factor = (n.factor / NUDGE_STEP).round() * NUDGE_STEP;
    }
    Ok(list)
}

/// For the composer: multiplies the Feed's channel weights by their nudge
/// when the Feed has adaptive proportions on.
pub(crate) async fn adaptive_weights(
    state: &AppState,
    user_id: i64,
    feed_id: i64,
    channels: &mut [sluice_compose::ChannelInput],
) -> ApiResult<()> {
    if !state
        .store
        .adaptive_feeds(user_id)
        .await?
        .contains(&feed_id)
    {
        return Ok(());
    }
    let ids: Vec<i64> = channels.iter().map(|c| c.id).collect();
    let factors: HashMap<i64, f64> = nudges(state, user_id, &ids)
        .await?
        .into_iter()
        .map(|n| (n.channel_id, n.factor))
        .collect();
    for c in channels {
        if let Some(f) = factors.get(&c.id) {
            c.weight *= f;
        }
    }
    Ok(())
}

async fn get_adaptive(
    State(state): State<AppState>,
    user: NativeUser,
    Path(feed_id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let uid = user.id();
    state.store.feed(uid, feed_id).await?;
    let enabled = state.store.adaptive_feeds(uid).await?.contains(&feed_id);
    let memberships = state.store.feed_memberships(uid, feed_id).await?;
    let ids: Vec<i64> = memberships.iter().map(|m| m.channel_id).collect();
    let weights: HashMap<i64, f64> = memberships
        .iter()
        .map(|m| (m.channel_id, m.weight))
        .collect();
    let list: Vec<Value> = nudges(&state, uid, &ids)
        .await?
        .into_iter()
        .map(|n| {
            let w = weights.get(&n.channel_id).copied().unwrap_or(1.0);
            json!({
                "channel_id": n.channel_id,
                "weight": w,
                "factor": (n.factor * 100.0).round() / 100.0,
                "effective_weight": ((w * n.factor) * 100.0).round() / 100.0,
                "engagement": { "for": (n.pos * 10.0).round() / 10.0, "against": (n.neg * 10.0).round() / 10.0 },
            })
        })
        .collect();
    Ok(Json(json!({
        "enabled": enabled,
        "max_nudge": sluice_discover::adaptive::MAX_NUDGE,
        "channels": list,
    })))
}

#[derive(Deserialize)]
struct AdaptiveBody {
    enabled: bool,
}

async fn set_adaptive(
    State(state): State<AppState>,
    user: NativeUser,
    Path(feed_id): Path<i64>,
    Json(body): Json<AdaptiveBody>,
) -> ApiResult<Json<Value>> {
    state
        .store
        .set_adaptive_feed(user.id(), feed_id, body.enabled)
        .await?;
    get_adaptive(State(state), user, Path(feed_id)).await
}
