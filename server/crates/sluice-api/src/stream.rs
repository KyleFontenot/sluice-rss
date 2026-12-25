//! A Feed's composed timeline (`GET /feeds/{id}/stream`) and the "what
//! would this Feed look like" preview behind its settings sliders
//! (`POST /feeds/{id}/preview`). Both run `sluice_compose::compose` over the
//! Feed's channels.
//!
//! # Scores
//!
//! The composer ranks a busy channel's posts by score to decide which to
//! keep when it trims the channel to its share. A post's score is
//!
//! ```text
//! score = entries.score + ENGAGEMENT_WEIGHT × ln(1 + engagement)
//! ```
//!
//! `entries.score` is the rules' boosts and demotions (±10 each);
//! `engagement` is the source's raw number (Reddit score, HN points,
//! likes...; none for feeds). With a weight of 3 the engagement term spans
//! 0 (no engagement) to ~21 (1 000) and ~28 (10 000), so within a channel
//! engagement differences dominate, while one boost still lifts a post about
//! as much as 28× the engagement would. Scores are only ever compared
//! within one channel.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use serde::Deserialize;
use sluice_compose::{
    ChannelInput, MemorySource, Order, Post, PostSource, Settings, State as ComposeState,
};
use sluice_store::{
    DigestHide, Direction, Entry, EntryFilter, EntryOrder, EntryStatus, Feed, Membership, Store,
    StreamFilter, StreamPost,
};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::native::{NativeUser, entries_json};

/// How much the engagement term weighs against rule boosts (see the module docs).
pub const ENGAGEMENT_WEIGHT: f64 = 3.0;
/// Cursor format version (the first byte). Bumped whenever the composer's
/// decisions change, so that older cursors restart (409 reset) instead of
/// continuing a different composition. 2: coverage and adaptive presence.
/// 3: front-page (prominent) posts.
const CURSOR_VERSION: u8 = 3;
const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 200;
/// Entries listed by a Feed preview.
const PREVIEW_ENTRIES: usize = 30;
/// The period a Feed preview composes.
const PREVIEW_DAYS: i64 = 7;
/// Shortest coverage a preview divides by, in days: a channel added a few
/// minutes ago with one post shouldn't show hundreds of posts a day.
const PREVIEW_MIN_COVERED_DAYS: f64 = 0.25;
/// Composed items `share_first_50` looks at.
const PREVIEW_FIRST: usize = 50;
const DAY: i64 = 86_400;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/feeds/{id}/stream", get(stream))
        .route("/feeds/{id}/preview", post(preview))
}

/// The composer's score for a stored post.
pub fn post_score(p: &StreamPost) -> f64 {
    let engagement = p
        .engagement
        .filter(|e| e.is_finite() && *e > 0.0)
        .unwrap_or(0.0);
    p.score as f64 + ENGAGEMENT_WEIGHT * engagement.ln_1p()
}

fn to_post(p: &StreamPost) -> Post {
    Post {
        id: p.id,
        published: p.published,
        score: post_score(p),
        prominence: u8::try_from(p.prominence.clamp(0, 3)).unwrap_or(0),
    }
}

fn parse_order(order: &str) -> Order {
    match order {
        "chronological" => Order::Chronological,
        "strictly_diverse" => Order::StrictlyDiverse,
        _ => Order::Diverse,
    }
}

/// Everything about a Feed that decides its composition.
struct Composition {
    settings: Settings,
    channels: Vec<ChannelInput>,
    filters: HashMap<i64, StreamFilter>,
    /// The Feed's card channels, in membership order.
    cards: Vec<i64>,
}

impl Composition {
    async fn load(state: &AppState, user_id: i64, feed: &Feed) -> ApiResult<Self> {
        let memberships = state.store.feed_memberships(user_id, feed.id).await?;
        let in_feed = state.store.channels_in_feed(user_id, feed.id).await?;
        // Dashboard cards aren't composed: the current ones head the first
        // page (`cards`), older ones aren't shown.
        let card_channels: std::collections::HashSet<i64> = in_feed
            .iter()
            .filter(|c| sluice_cards::is_card_type(&c.channel_type))
            .map(|c| c.id)
            .collect();
        let triage: HashMap<i64, Option<String>> =
            in_feed.into_iter().map(|c| (c.id, c.ai_triage)).collect();
        let (cards, memberships): (Vec<Membership>, Vec<Membership>) = memberships
            .into_iter()
            .partition(|m| card_channels.contains(&m.channel_id));
        let cards = cards.iter().map(|m| m.channel_id).collect();
        let ai = state.store.ai_settings(user_id).await?;
        // Channels in digest mode show their digests instead of their posts.
        let digests = state.store.channel_digests(user_id).await?;
        let mut inputs = Vec::with_capacity(memberships.len());
        for m in &memberships {
            inputs.push(ChannelInput {
                id: m.channel_id,
                weight: m.weight,
                covered_since: state.store.channel_covered_since(m.channel_id).await?,
            });
        }
        // Adaptive proportions (opt-in per Feed): weights nudged by engagement.
        crate::discover_api::adaptive_weights(state, user_id, feed.id, &mut inputs).await?;
        let channels = inputs;
        let filters = memberships
            .iter()
            .map(|m: &Membership| {
                // Membership, then channel, then the user's setting.
                let mode = m
                    .ai_triage
                    .clone()
                    .or_else(|| triage.get(&m.channel_id).cloned().flatten())
                    .unwrap_or_else(|| ai.triage_mode.clone());
                let filter = StreamFilter {
                    hide_confidence: (mode == "hide").then_some(ai.hide_confidence),
                    digest: digests
                        .get(&m.channel_id)
                        .filter(|d| d.enabled)
                        .and_then(|d| {
                            Some(DigestHide {
                                from: sluice_core::time::parse(&d.covers_from)?.timestamp(),
                                show_pending: d.fallback(),
                            })
                        }),
                };
                (m.channel_id, filter)
            })
            .collect();
        Ok(Self {
            settings: Settings {
                use_proportions: feed.use_proportions,
                order: parse_order(&feed.order),
                allow_quantity_overflow: feed.allow_quantity_overflow,
            },
            channels,
            filters,
            cards,
        })
    }

    /// FNV-1a over the settings, the channels with their weights and the
    /// hiding each applies: a cursor is only valid while this stays the same.
    /// (`covered_since` is left out: it moves when retention prunes a
    /// channel's oldest entries, which shouldn't reset everyone's scroll.)
    fn fingerprint(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut eat = |bytes: &[u8]| {
            for b in bytes {
                h ^= u64::from(*b);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        };
        let s = &self.settings;
        eat(&[
            u8::from(s.use_proportions),
            s.order as u8,
            u8::from(s.allow_quantity_overflow),
        ]);
        let mut channels = self.channels.clone();
        channels.sort_by_key(|c| c.id);
        for c in &channels {
            eat(&c.id.to_le_bytes());
            eat(&c.weight.to_bits().to_le_bytes());
            let hide = self
                .filters
                .get(&c.id)
                .and_then(|f| f.hide_confidence)
                .map_or(u64::MAX, f64::to_bits);
            eat(&hide.to_le_bytes());
            if let Some(d) = self.filters.get(&c.id).and_then(|f| f.digest) {
                eat(&d.from.to_le_bytes());
                eat(&[u8::from(d.show_pending)]);
            }
        }
        h
    }
}

fn encode_cursor(fingerprint: u64, state: &ComposeState) -> String {
    let mut bytes = vec![CURSOR_VERSION];
    bytes.extend_from_slice(&fingerprint.to_be_bytes());
    bytes.extend(serde_json::to_vec(state).unwrap_or_default());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

enum Cursor {
    Valid(u64, ComposeState),
    /// Made by an earlier version of the composer: start over.
    Stale,
}

fn decode_cursor(cursor: &str) -> Option<Cursor> {
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(cursor.trim())
        .ok()?;
    if bytes.len() < 9 {
        return None;
    }
    if bytes[0] != CURSOR_VERSION {
        return (bytes[0] < CURSOR_VERSION && bytes[0] > 0).then_some(Cursor::Stale);
    }
    let fingerprint = u64::from_be_bytes(bytes[1..9].try_into().ok()?);
    let state = serde_json::from_slice(&bytes[9..]).ok()?;
    Some(Cursor::Valid(fingerprint, state))
}

/// Reads posts from SQLite for the composer, which runs on a blocking
/// thread: each request is one short indexed query run with
/// `Handle::block_on`, so no connection is held across the composition.
struct DbSource {
    store: Store,
    handle: tokio::runtime::Handle,
    filters: HashMap<i64, StreamFilter>,
    error: Option<String>,
}

impl PostSource for DbSource {
    fn posts(&mut self, channel: i64, before: Option<(i64, i64)>, limit: usize) -> Vec<Post> {
        if self.error.is_some() {
            return Vec::new();
        }
        let filter = self.filters.get(&channel).copied().unwrap_or_default();
        match self
            .handle
            .block_on(self.store.channel_posts(channel, before, limit, filter))
        {
            Ok(posts) => posts.iter().map(to_post).collect(),
            Err(e) => {
                self.error = Some(e.to_string());
                Vec::new()
            }
        }
    }
}

/// The user's entries with these ids, in this order (missing ones skipped).
async fn entries_in_order(store: &Store, user_id: i64, ids: &[i64]) -> ApiResult<Vec<Entry>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let filter = EntryFilter {
        ids: Some(ids.to_vec()),
        statuses: vec![EntryStatus::Unread, EntryStatus::Read],
        order: EntryOrder::Id,
        direction: Direction::Asc,
        ..EntryFilter::default()
    };
    let (_, found) = store.entries(user_id, &filter).await?;
    let mut by_id: HashMap<i64, Entry> = found.into_iter().map(|e| (e.id, e)).collect();
    Ok(ids.iter().filter_map(|id| by_id.remove(id)).collect())
}

#[derive(Deserialize)]
struct StreamQuery {
    cursor: Option<String>,
    limit: Option<usize>,
}

/// One page of a Feed's composed timeline.
async fn stream(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
    Query(q): Query<StreamQuery>,
) -> ApiResult<Response> {
    let uid = user.id();
    let feed = state.store.feed(uid, id).await?;
    let composition = Composition::load(&state, uid, &feed).await?;
    let fingerprint = composition.fingerprint();
    let resume = match q.cursor.as_deref().filter(|c| !c.is_empty()) {
        None => None,
        Some(cursor) => {
            let reset = |error: &str| {
                (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({ "error": error, "reset": true })),
                )
                    .into_response()
            };
            match decode_cursor(cursor).ok_or_else(|| ApiError::bad_request("invalid cursor"))? {
                Cursor::Stale => return Ok(reset("cursor from an older version")),
                Cursor::Valid(fp, _) if fp != fingerprint => return Ok(reset("feed changed")),
                Cursor::Valid(_, saved) => Some(saved),
            }
        }
    };
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    // The first page carries the Feed's current cards.
    let cards = if resume.is_none() {
        let ids = state
            .store
            .current_cards(uid, &composition.cards, &sluice_core::time::now_string())
            .await?;
        let entries = entries_in_order(&state.store, uid, &ids).await?;
        entries_json(&state, &entries).await?
    } else {
        Vec::new()
    };
    if composition.channels.is_empty() {
        return Ok(Json(serde_json::json!({
            "entries": [], "skipped": 0, "cursor": null, "done": true, "cards": cards
        }))
        .into_response());
    }
    let mut source = DbSource {
        store: state.store.clone(),
        handle: tokio::runtime::Handle::current(),
        filters: composition.filters.clone(),
        error: None,
    };
    let (channels, settings) = (composition.channels, composition.settings);
    let (page, source) = tokio::task::spawn_blocking(move || {
        let page = sluice_compose::compose(&channels, &settings, &mut source, resume, limit);
        (page, source)
    })
    .await
    .map_err(ApiError::internal)?;
    if let Some(error) = source.error {
        return Err(ApiError::internal(error));
    }
    let ids: Vec<i64> = page.items.iter().map(|i| i.post_id).collect();
    let entries = entries_in_order(&state.store, uid, &ids).await?;
    let list = entries_json(&state, &entries).await?;
    let cursor = (!page.done).then(|| encode_cursor(fingerprint, &page.state));
    Ok(Json(serde_json::json!({
        "entries": list,
        "skipped": page.skipped.len(),
        "cursor": cursor,
        "done": page.done,
        "cards": cards,
    }))
    .into_response())
}

#[derive(Deserialize, Default)]
struct PreviewBody {
    use_proportions: Option<bool>,
    order: Option<String>,
    allow_quantity_overflow: Option<bool>,
    /// Hypothetical weights by channel id (JSON object keys are strings).
    #[serde(default)]
    weights: HashMap<String, f64>,
}

/// Composes the last 7 days with hypothetical settings, for the sliders.
///
/// Channels added recently have less than 7 days of posts (an API channel
/// may come with two days of history). Each channel's rates are therefore
/// taken over the part of the window Sluice covered it (`covered_days`, at
/// least six hours), and its `share` is its composed rate's share of the
/// total, i.e. what the Feed settles to rather than what happens to be in
/// the window. The composed rate counts the composer's expected kept posts
/// (`Page::expected_kept`), which moves smoothly with the sliders where the
/// actual count would jump between small integers.
async fn preview(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
    body: Option<Json<PreviewBody>>,
) -> ApiResult<Json<serde_json::Value>> {
    let body = body.map(|Json(b)| b).unwrap_or_default();
    let uid = user.id();
    let feed = state.store.feed(uid, id).await?;
    let mut composition = Composition::load(&state, uid, &feed).await?;
    if let Some(order) = &body.order {
        if !sluice_store::FEED_ORDERS.contains(&order.as_str()) {
            return Err(ApiError::bad_request(
                "order must be chronological, diverse or strictly_diverse",
            ));
        }
        composition.settings.order = parse_order(order);
    }
    if let Some(v) = body.use_proportions {
        composition.settings.use_proportions = v;
    }
    if let Some(v) = body.allow_quantity_overflow {
        composition.settings.allow_quantity_overflow = v;
    }
    for (key, weight) in &body.weights {
        let channel_id: i64 = key
            .parse()
            .map_err(|_| ApiError::bad_request(format!("weights: {key:?} is not a channel id")))?;
        if !(weight.is_finite() && *weight > 0.0) {
            return Err(ApiError::bad_request("weights must be numbers above 0"));
        }
        // Card channels aren't composed; their weight changes nothing.
        if composition.cards.contains(&channel_id) {
            continue;
        }
        let Some(c) = composition.channels.iter_mut().find(|c| c.id == channel_id) else {
            return Err(ApiError::bad_request(format!(
                "weights: channel {channel_id} is not in this feed"
            )));
        };
        c.weight = *weight;
    }

    let now = chrono::Utc::now().timestamp();
    let start = now - PREVIEW_DAYS * DAY;
    let since =
        sluice_core::time::format(chrono::DateTime::from_timestamp(start, 0).unwrap_or_default());
    // Each channel's posts of the window, read once for the request. The
    // composer only sees the window, so coverage starts at its start at the
    // earliest.
    let mut raw = HashMap::new();
    let mut covered_days = HashMap::new();
    let mut recent = Vec::new();
    for c in &mut composition.channels {
        let filter = composition.filters.get(&c.id).copied().unwrap_or_default();
        let posts = state
            .store
            .channel_posts_since(c.id, &since, filter)
            .await?;
        raw.insert(c.id, posts.len());
        let from = c.covered_since.unwrap_or(start).max(start);
        c.covered_since = Some(from);
        covered_days.insert(
            c.id,
            ((now - from) as f64 / DAY as f64).clamp(PREVIEW_MIN_COVERED_DAYS, PREVIEW_DAYS as f64),
        );
        recent.extend(posts.iter().map(|p| (c.id, to_post(p))));
    }
    let channels = composition.channels.clone();
    let settings = composition.settings;
    let page = tokio::task::spawn_blocking(move || {
        let mut source = MemorySource::new(recent);
        sluice_compose::compose(&channels, &settings, &mut source, None, usize::MAX)
    })
    .await
    .map_err(ApiError::internal)?;

    let mut composed: HashMap<i64, usize> = HashMap::new();
    for item in &page.items {
        *composed.entry(item.channel_id).or_default() += 1;
    }
    let first = &page.items[..page.items.len().min(PREVIEW_FIRST)];
    let mut in_first: HashMap<i64, usize> = HashMap::new();
    for item in first {
        *in_first.entry(item.channel_id).or_default() += 1;
    }
    let expected: HashMap<i64, f64> = page.expected_kept.iter().copied().collect();
    let ids: Vec<i64> = page
        .items
        .iter()
        .take(PREVIEW_ENTRIES)
        .map(|i| i.post_id)
        .collect();
    let entries: Vec<serde_json::Value> = entries_in_order(&state.store, uid, &ids)
        .await?
        .iter()
        .map(|e| {
            serde_json::json!({
                "id": e.id, "channel_id": e.channel_id, "title": sluice_sources::social::title_for_clients(&e.title, &e.content, &e.url),
                "is_social": e.social,
                "published_at": e.published_at,
            })
        })
        .collect();
    let round = |x: f64| (x * 100.0).round() / 100.0;
    let days = |c: i64| covered_days.get(&c).copied().unwrap_or(PREVIEW_DAYS as f64);
    let rate = |c: i64| expected.get(&c).copied().unwrap_or(0.0) / days(c);
    let total_rate: f64 = composition.channels.iter().map(|c| rate(c.id)).sum();
    let per_channel: Vec<serde_json::Value> = composition
        .channels
        .iter()
        .map(|c| {
            let share = if total_rate > 0.0 { rate(c.id) / total_rate } else { 0.0 };
            let first_share = if first.is_empty() {
                0.0
            } else {
                in_first.get(&c.id).copied().unwrap_or(0) as f64 / first.len() as f64
            };
            serde_json::json!({
                "channel_id": c.id,
                "weight": c.weight,
                "share": round(share),
                "share_first_50": round(first_share),
                "posts_per_day_raw": round(raw.get(&c.id).copied().unwrap_or(0) as f64 / days(c.id)),
                "posts_per_day_composed": round(rate(c.id)),
                "posts_composed": composed.get(&c.id).copied().unwrap_or(0),
                "covered_days": round(days(c.id)),
            })
        })
        .collect();
    let window_days = composition
        .channels
        .iter()
        .map(|c| days(c.id))
        .fold(PREVIEW_DAYS as f64, f64::min);
    Ok(Json(serde_json::json!({
        "entries": entries,
        "per_channel": per_channel,
        "total_per_day": round(total_rate),
        "skipped": page.skipped.len(),
        "window_days": round(window_days),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_round_trip_and_rejects_garbage() {
        let state = ComposeState::default();
        let c = encode_cursor(42, &state);
        let Some(Cursor::Valid(fp, back)) = decode_cursor(&c) else {
            panic!("not decoded");
        };
        assert_eq!((fp, back), (42, state));
        // a cursor of an earlier version is stale, a later one garbage
        let mut old = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(&c)
            .unwrap();
        old[0] = CURSOR_VERSION - 1;
        let old = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(old);
        assert!(matches!(decode_cursor(&old), Some(Cursor::Stale)));
        assert!(decode_cursor("not a cursor").is_none());
        assert!(decode_cursor("").is_none());
    }

    #[test]
    fn engagement_dominates_within_a_channel() {
        let p = |score, engagement| StreamPost {
            id: 1,
            published: 0,
            score,
            engagement,
            prominence: 0,
        };
        assert_eq!(post_score(&p(0, None)), 0.0);
        assert!(post_score(&p(0, Some(1000.0))) > post_score(&p(10, Some(10.0))));
        assert!(post_score(&p(10, Some(100.0))) > post_score(&p(0, Some(100.0))));
        assert_eq!(post_score(&p(0, Some(f64::NAN))), 0.0);
    }
}
