//! # Feed composer
//!
//! A **Channel** is one input stream of posts (an RSS feed, a subreddit, HN…).
//! A **Feed** is a user-made set of channels, each with a relative **weight**;
//! a channel's *proportion* is `weight / Σ weights`. The reader scrolls a Feed
//! as one endless list, newest first. This crate decides which posts appear
//! and in what order. It is pure: no I/O besides the [`PostSource`] it is
//! handed, no clock, no randomness — the same input always gives the same
//! output.
//!
//! ## Overview
//!
//! [`compose`] produces one page at a time. Internally it runs two stages:
//!
//! 1. **Quantity filter** (only with `use_proportions && !allow_quantity_overflow`):
//!    walks each channel newest-first and decides, post by post, whether the
//!    post is *kept* or *skipped*. This turns every channel into a stream of
//!    kept posts. Skipped posts are reported in [`Page::skipped`].
//! 2. **Ordering**: repeatedly picks which channel's next kept post (its
//!    *head*) fills the next slot. Within a channel, posts always come out
//!    newest first; only the interleaving between channels is decided here.
//!
//! Throughout, posts are ordered by their key `(published, id)`; a greater
//! key is newer. Ties between channels are broken by channel id (ascending).
//!
//! ## Settings
//!
//! * `use_proportions = false`: plain reverse-chronological merge of every
//!   post of every channel. Weights, `order` and `allow_quantity_overflow` are
//!   ignored, and channels with invalid weights are still included.
//! * `use_proportions = true`: channels with a weight that is not a finite,
//!   positive number are excluded; the others are clamped to `[1e-6, 1e6]`
//!   and normalised to proportions `p_c`.
//!
//! ### Order
//!
//! * [`Order::Chronological`]: always emit the newest head. Weights only
//!   matter through the quantity filter, so `Chronological` with
//!   `allow_quantity_overflow = true` is identical to `use_proportions =
//!   false` (all posts, newest first) except that invalid-weight channels are
//!   excluded.
//! * [`Order::StrictlyDiverse`]: every channel that still has a head is
//!   eligible for every slot, however old its head is ("pattern overflow not
//!   allowed"). A quiet blog's week-old post can sit next to this morning's
//!   posts.
//! * [`Order::Diverse`]: like `StrictlyDiverse`, but a head is only eligible
//!   if it is within the **horizon** `H` of the *frontier* (the newest head
//!   overall, i.e. what `Chronological` would emit next). A quiet channel's
//!   post can break up a busy channel's run, but a month-old post is not
//!   pulled to the top. If nothing within `H` can break up a burst, the burst
//!   stays together ("pattern overflow allowed"). The frontier channel is
//!   always eligible, so the stream always makes progress.
//!
//! **Slot assignment** among eligible channels `E` (Diverse/StrictlyDiverse)
//! is smooth weighted round robin: every eligible channel's credit grows by
//! `p_c`, the channel with the largest credit is picked (ties: newer head,
//! then lower channel id) and its credit drops by `Σ_{e∈E} p_e`. A 50%
//! channel therefore takes every other slot and a 75% one about three of
//! every four. Credits of ineligible channels are frozen (not reset), so a
//! channel that sat out keeps its claim. Credits are clamped to `±4` so that
//! no channel can bank an unbounded claim.
//!
//! **No back-to-back**: if the pick equals the channel of the previous slot
//! and another channel is eligible, the best other channel is taken instead
//! when either it is *owed* a turn (credit > 0 after the increment) or the
//! repeating channel's share among `E` is below ½. Consequently a channel is
//! only ever placed twice in a row when no other channel was eligible or when
//! it holds at least half of the eligible weight (with 75/25, `A A` pairs are
//! unavoidable; `B B` never happens while `A` is eligible).
//!
//! **Diverse horizon** (adaptive, see [`Tuning`]):
//!
//! ```text
//! H = clamp(horizon_gap_multiple × median_gap / kept_fraction, horizon_min, horizon_max)
//! ```
//!
//! `median_gap` is the median gap between consecutive posts among the
//! `horizon_sample` newest not-yet-consumed posts of all channels (the posting
//! density at the frontier; the median makes one burst or one long silence
//! irrelevant). `kept_fraction` is the share of those posts the quantity
//! filter is expected to keep at the frontier (1 when overflow is allowed), so
//! the horizon tracks the density of the *composed* stream. Defaults:
//! multiple 6, clamp 1h..48h, sample 32. With HN-level density (~10 min
//! gaps) that is the 1h floor; a trimmed or slow feed with gaps of a few
//! hours gets most of a day, capped at two days.
//!
//! ### Quantity (`allow_quantity_overflow`)
//!
//! * `true`: nothing is ever skipped. When a channel runs dry (or, in
//!   Diverse, has nothing within the horizon), the others fill its slots.
//! * `false`: a channel that posts faster than its share is trimmed so that
//!   locally every channel's share of the stream is close to its proportion
//!   renormalised over the channels that actually have posts nearby.
//!
//! The filter works in time, around each post `x` of channel `c` being
//! decided (`t = x.published`):
//!
//! 1. For every channel `j`, a *neighbourhood half-width* `h_j`: twice the
//!    distance from `t` to `j`'s `quantity_neighbors`-th nearest post (3 by
//!    default; `x` itself counts for `c`), clamped to
//!    `[quantity_window / 2, quantity_window_max / 2]` (±1.5 to ±14 days).
//!    Busy channels are measured over ±1.5 days, quiet ones over as long as
//!    it takes to see a few of their posts: a channel posting twice a week is
//!    as present as one posting hourly.
//! 2. Its *nearby mass* `n_j` is the number of its posts within `±h_j` of
//!    `t`, each weighted by a triangular kernel `1 - |Δt| / h_j` (so channels
//!    fade in and out smoothly), divided by the share of the kernel that
//!    lies within the source's *coverage* (see below): `m_j = n_j / cover_j`.
//!    Its *density per unit weight* is `d_j = max(m_j, 1/m_j) / (h_j × p_j)`
//!    (`∞` if `n_j = 0`). The `1/m_j` branch is **soft presence**: a channel
//!    with less than one post's worth of mass even at the widest
//!    neighbourhood is only partially present, and one with nothing within
//!    ±14 days not at all — so a dormant channel never makes the busy ones
//!    get trimmed to zero.
//! 3. The scarcest channel sets the pace: `c` keeps a fraction
//!    `f_c = min(1, min_j d_j / d_c)`. Every channel thus ends up at
//!    `p_j × (pace)` posts per unit of time, i.e. at its proportion among the
//!    present channels. A Feed with a single active channel gets `f = 1`.
//!    The volume of a trimmed Feed is therefore set by its quietest present
//!    channel (relative to its weight): a twice-weekly blog at the same
//!    weight as Hacker News limits HN to about two posts a week. Lowering the
//!    quiet channel's weight raises everyone else's allowance.
//!
//! **Coverage.** A source only has a channel's posts since some instant —
//! when the channel was added, or the oldest post it still has (an API
//! channel may come with two days of history, a blog with weeks).
//! [`ChannelInput::covered_since`] gives that instant; the end of coverage
//! is the newest post of any channel. The kernel's share outside
//! `[covered_since, end]` is not counted (`cover_j ∈ (0, 1]` is the share
//! inside), so a channel isn't diluted near the edges, and at an instant
//! *before* its coverage starts a channel is measured at its coverage start
//! instead: it is assumed to have posted then as it does at first. Without
//! this, a channel added yesterday would be absent from the older part of
//! the stream and leave a blog with weeks of back catalogue alone, hence
//! untrimmed, there. The channel being decided is always measured at `t`.
//!
//! Which posts fill the kept fraction is decided by score. Each channel has a
//! *keep credit* `k` (carried between pages). With `m = clamp(⌈score_slots /
//! f_c⌉, 1, score_window_max)` (the next `m` posts of the channel compete for
//! about `score_slots` = 4 kept slots; at most 64 posts), the head `x` is kept
//! iff its rank among those `m` posts (by score descending, newer first on
//! ties; `NaN` scores rank last) is below `k + f_c·m` (rounded). Afterwards
//! `k += f_c − kept`. The credit makes the long-run kept fraction exactly
//! `f_c` (keeping too much drives `k` down until posts are skipped, skipping
//! raises it), while the rank condition makes the kept ones the
//! highest-scoring of their neighbourhood. When `f_c = 1` everything is kept
//! and `k` resets to 0. Kept posts are still emitted newest first.
//!
//! [`Page::expected_kept`] adds up `f_c` over the decided posts: the
//! expected number kept, which previews use as a smooth measure.
//!
//! The filter's decisions depend only on the channel's own sequence and on
//! the data around each post, never on the ordering stage, so all three
//! orders apply the same trimming.
//!
//! ## Prominence
//!
//! A post with [`Post::prominence`] ≥ [`PROMINENT`] (a world news top
//! story) is **front page**:
//!
//! * the quantity filter always keeps it, whatever the channel's weight and
//!   share, without charging the channel's keep credit (it is extra, so the
//!   channel's other posts are trimmed as if it weren't there);
//! * within the page it appears in, it is moved to the top (most prominent
//!   first, then in composed order); the rest of the page keeps its order.
//!
//! Which posts a page holds is decided exactly as without prominence; only
//! their order within the page changes, and [`State`] (cursors, credits,
//! frontier) is computed from the composed order. Pagination therefore stays
//! deterministic: continuing from a page's state gives the same pages as
//! before, and the pages' items as *sets* concatenate to what one longer
//! call composes. Only the order inside each page differs from one longer
//! call (a longer page floats its front-page posts further up). With no
//! prominent posts the output is unchanged.
//!
//! ## Pagination and [`State`]
//!
//! Every decision is a deterministic function of the data and of a small
//! per-channel state: the *cursor* (key of the last consumed — emitted or
//! skipped — post), whether the next post was already decided *kept*, the
//! keep credit and the round-robin credit; plus the channel of the last
//! emitted item. That is all [`State`] holds (≈40 bytes of JSON per channel),
//! so continuing from a page's state yields exactly what one longer call would
//! have produced, including the `skipped` lists (their concatenation is the
//! same; a skip is reported in the page during which the composer looked past
//! it). Credits are kept on a 2⁻³² fixed-point grid and serialised as
//! integers, so a JSON round trip is lossless.
//!
//! Channels in the Feed but missing from the state (added mid-scroll) start
//! at the state's frontier, so their recent posts don't appear deep in the
//! scroll-back. Channels in the state but not in the Feed are ignored.
//!
//! A state only continues the composition it came from: decisions also
//! depend on the data (new posts, a moved `covered_since`) and on this
//! crate's version. A state from another version still decodes and never
//! makes [`compose`] fail, but the continuation may repeat or miss posts;
//! callers should version their cursors and restart on a mismatch.
//!
//! ## Fetching
//!
//! [`PostSource`] is synchronous and pull-based. The composer asks for posts
//! "strictly older than `(published, id)`" in batches of 128, both from each
//! channel's cursor and — for the quantity filter — around arbitrary instants
//! of other channels. A per-call cache serves repeated questions. Because the
//! filter needs random access into other channels, a "caller pushes
//! per-channel batches" design would have to prefetch generously around every
//! candidate instant or bounce back and forth; a sync trait keeps the
//! algorithm simple. With an async database, call [`compose`] from
//! `spawn_blocking` and implement `PostSource` with
//! `Handle::block_on(query)` (a single indexed range query per call:
//! `WHERE channel = ? AND (published, id) < (?, ?) ORDER BY published DESC,
//! id DESC LIMIT ?`), or load the Feed's recent posts into a
//! [`MemorySource`] up front.
//!
//! ## Robustness
//!
//! No input makes [`compose`] panic. Duplicate channel ids: the first entry
//! wins. Posts a source returns out of range, out of order or duplicated
//! (same key) are sanitised. Post ids are assumed unique across channels;
//! if two channels contain the same post id it is shown once per channel.
//! `limit = 0` returns an empty page (it may still report skips needed to
//! determine `done`).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod cache;
mod memory;

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use cache::Cache;
pub use memory::MemorySource;

/// `(published, id)`: the total order of posts; greater is newer.
pub type Key = (i64, i64);

/// One post of a channel.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Post {
    /// Post id (unique).
    pub id: i64,
    /// Publication time, unix seconds.
    pub published: i64,
    /// Ranking score (e.g. HN points); higher is better. `NaN` ranks last.
    pub score: f64,
    /// How prominent the post is, 0–3 (see *Prominence* in the crate docs);
    /// [`PROMINENT`] or more is a "front page" post.
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub prominence: u8,
}

/// Prominence from which a post is front page: never trimmed, and placed
/// at the top of the page it appears in.
pub const PROMINENT: u8 = 2;

fn is_zero_u8(v: &u8) -> bool {
    *v == 0
}

impl Post {
    /// A post with prominence 0.
    pub fn new(id: i64, published: i64, score: f64) -> Self {
        Self {
            id,
            published,
            score,
            prominence: 0,
        }
    }

    /// The post's sort key.
    pub fn key(&self) -> Key {
        (self.published, self.id)
    }

    /// Prominence [`PROMINENT`] or more.
    pub fn is_prominent(&self) -> bool {
        self.prominence >= PROMINENT
    }

    fn rank_score(&self) -> f64 {
        if self.score.is_nan() {
            f64::NEG_INFINITY
        } else {
            self.score
        }
    }
}

/// A channel of a Feed with its relative weight (should be `> 0`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChannelInput {
    /// Channel id.
    pub id: i64,
    /// Relative weight.
    pub weight: f64,
    /// Since when (unix seconds) the source has this channel's posts: e.g.
    /// the earlier of when it was added and its oldest stored post. Before
    /// that instant the channel is assumed to have posted at the rate it
    /// shows at the start of its coverage, instead of not at all (see
    /// *Coverage* in the crate docs). `None`: covered forever.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub covered_since: Option<i64>,
}

impl ChannelInput {
    /// A channel covered forever (`covered_since = None`).
    pub fn new(id: i64, weight: f64) -> Self {
        Self {
            id,
            weight,
            covered_since: None,
        }
    }
}

/// How kept posts are interleaved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    /// Newest first.
    #[default]
    Chronological,
    /// Weighted rotation, pulling posts forward only within the horizon.
    Diverse,
    /// Weighted rotation regardless of time distance.
    StrictlyDiverse,
}

/// A Feed's composition settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Settings {
    /// Off: every post, newest first; everything else is ignored.
    pub use_proportions: bool,
    /// Interleaving of channels.
    pub order: Order,
    /// On: never skip posts; off: trim channels that exceed their share.
    pub allow_quantity_overflow: bool,
}

/// Tunable constants. [`Tuning::default`] holds the values tuned with the
/// `simulate` example; see the crate docs for how each is used.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tuning {
    /// Diverse horizon = this × median gap at the frontier (before clamping).
    pub horizon_gap_multiple: f64,
    /// Lower clamp of the Diverse horizon, seconds.
    pub horizon_min: i64,
    /// Upper clamp of the Diverse horizon, seconds.
    pub horizon_max: i64,
    /// Number of upcoming posts whose gaps define the density at the frontier.
    pub horizon_sample: usize,
    /// Use this horizon (seconds) instead of the adaptive one.
    pub horizon_fixed: Option<i64>,
    /// Smallest full width of the quantity filter's neighbourhood, seconds.
    pub quantity_window: i64,
    /// Largest full width of the quantity filter's neighbourhood, seconds:
    /// a channel with fewer than `quantity_neighbors` posts within half of
    /// this of an instant is only partially present there.
    pub quantity_window_max: i64,
    /// How many of a channel's nearest posts its neighbourhood must reach.
    pub quantity_neighbors: usize,
    /// About how many kept slots a channel's competing posts are ranked for.
    pub score_slots: f64,
    /// Cap on the number of a channel's posts competing in one ranking.
    pub score_window_max: usize,
}

const HOUR: i64 = 3600;

impl Default for Tuning {
    fn default() -> Self {
        Self {
            // Simulator (`examples/simulate.rs`, HN/Reddit/YouTube/GitHub/blog
            // week): with overflow allowed the raw median gap is ~10 min, so
            // any multiple ≤ 6 sits on the 1h floor; a 2h–3h horizon only
            // shortened the longest HN run from ~16 to ~11–14 while pulling
            // Reddit posts 2–3h ahead, not worth it. With overflow off the
            // composed stream has ~3h gaps: multiple 2 barely reorders
            // (longest run 3), 6 gives runs of ≤2–4 with posts pulled a median
            // ~7h / max ~1 day (≈2–3 composed items), 10–16 pulled up to
            // ~1.5 days for no better mixing. The 1h floor keeps bursts
            // (median gap ≈ 0) breakable by anything from the same hour; the
            // 48h cap stops sparse feeds from degenerating into
            // StrictlyDiverse.
            horizon_gap_multiple: 6.0,
            horizon_min: HOUR,
            horizon_max: 48 * HOUR,
            horizon_sample: 32,
            horizon_fixed: None,
            // Busy channels are measured over ±1.5 days, which matches the
            // time a composed stretch of ~20–25 items spans, i.e. what
            // "nearby" means for the reader.
            quantity_window: 3 * 24 * HOUR,
            // A quiet channel's neighbourhood widens until it holds its 3
            // nearest posts, up to ±14 days, so a weekly channel is fully
            // present and paces the Feed at its rate. With a fixed ±1.5-day
            // window (the earlier design), 3/day, 6/day, 0.3/day and
            // 0.15/day channels at equal weights composed to 43% / 45% / 7%
            // / 4%: anything quieter than one post per ±1.5 days counted as
            // barely present and never set the pace (now ≈25% each, see the
            // `quiet_channels_set_the_pace` test). The price is volume: in
            // the simulator's week (weights H3 R2 Y1 G1 B1) the twice-weekly
            // blog now paces everything and the week composes to ~10 items
            // instead of ~50. Beyond ±14 days a channel counts as dormant.
            quantity_window_max: 28 * 24 * HOUR,
            quantity_neighbors: 3,
            score_slots: 4.0,
            score_window_max: 64,
        }
    }
}

/// One composed (or skipped) post.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Item {
    /// The post.
    pub post_id: i64,
    /// Its channel.
    pub channel_id: i64,
    /// Its publication time (unix seconds), for convenience.
    pub published: i64,
}

/// One page of a composed Feed.
#[derive(Clone, Debug, PartialEq)]
pub struct Page {
    /// Posts to show, in order.
    pub items: Vec<Item>,
    /// Posts trimmed by the quantity filter while composing this page.
    pub skipped: Vec<Item>,
    /// Pass to the next [`compose`] call to continue.
    pub state: State,
    /// No posts remain after this page.
    pub done: bool,
    /// Per channel id, the sum over the posts decided while composing this
    /// page (kept or skipped) of the fraction the quantity filter aimed to
    /// keep around each (1 per post when nothing is trimmed). It is the
    /// expected number of kept posts: a smooth measure of a channel's
    /// contribution where the actual count is a small integer (previews).
    /// Channels with nothing decided are left out.
    pub expected_kept: Vec<(i64, f64)>,
}

/// Opaque continuation state; serialise it into an API cursor.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    #[serde(rename = "c", default)]
    channels: Vec<ChannelState>,
    #[serde(rename = "l", default, skip_serializing_if = "Option::is_none")]
    last: Option<i64>,
    #[serde(rename = "f", default, skip_serializing_if = "Option::is_none")]
    frontier: Option<Key>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct ChannelState {
    #[serde(rename = "i")]
    id: i64,
    #[serde(rename = "k", default, skip_serializing_if = "Option::is_none")]
    cursor: Option<Key>,
    #[serde(rename = "h", default, skip_serializing_if = "is_false")]
    head_kept: bool,
    /// Keep credit, fixed point (2⁻³²).
    #[serde(rename = "q", default, skip_serializing_if = "is_zero")]
    keep: i64,
    /// Round-robin credit, fixed point (2⁻³²).
    #[serde(rename = "r", default, skip_serializing_if = "is_zero")]
    rr: i64,
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero(v: &i64) -> bool {
    *v == 0
}

/// Source of channel posts.
pub trait PostSource {
    /// Posts of `channel` with key strictly below `before` (all if `None`),
    /// newest first, at most `limit`. An empty result means there are no
    /// more. A short (non-empty) result is fine. Out-of-range, unsorted or
    /// duplicate posts are tolerated.
    fn posts(&mut self, channel: i64, before: Option<Key>, limit: usize) -> Vec<Post>;
}

impl<S: PostSource + ?Sized> PostSource for &mut S {
    fn posts(&mut self, channel: i64, before: Option<Key>, limit: usize) -> Vec<Post> {
        (**self).posts(channel, before, limit)
    }
}

/// Composes up to `limit` items, continuing from `state` (or from the top
/// when `None`), with the default [`Tuning`].
pub fn compose(
    channels: &[ChannelInput],
    settings: &Settings,
    source: &mut impl PostSource,
    state: Option<State>,
    limit: usize,
) -> Page {
    compose_tuned(channels, settings, &Tuning::default(), source, state, limit)
}

/// [`compose`] with explicit tuning constants.
pub fn compose_tuned(
    channels: &[ChannelInput],
    settings: &Settings,
    tuning: &Tuning,
    source: &mut impl PostSource,
    state: Option<State>,
    limit: usize,
) -> Page {
    let mut run = Run::new(channels, settings, tuning, source, state);
    run.run(limit)
}

/// Moves front-page items (prominence ≥ [`PROMINENT`]) to the top of the
/// page, most prominent first; everything else keeps its order.
fn float_prominent(items: Vec<Item>, prominence: &[u8]) -> Vec<Item> {
    if !prominence.iter().any(|p| *p >= PROMINENT) {
        return items;
    }
    let mut indexed: Vec<(usize, Item)> = items.into_iter().enumerate().collect();
    indexed.sort_by_key(|(i, _)| {
        let p = prominence.get(*i).copied().unwrap_or(0);
        (std::cmp::Reverse(if p >= PROMINENT { p } else { 0 }), *i)
    });
    indexed.into_iter().map(|(_, item)| item).collect()
}

// ---------------------------------------------------------------------------

const FIXED: f64 = 4_294_967_296.0; // 2^32
const RR_CLAMP: f64 = 4.0;
const EPS: f64 = 1e-9;

fn to_fixed(x: f64) -> i64 {
    if x.is_finite() {
        (x * FIXED).round() as i64
    } else {
        0
    }
}

fn from_fixed(v: i64) -> f64 {
    v as f64 / FIXED
}

struct Chan {
    id: i64,
    /// Normalised proportion (1/n when proportions are off).
    p: f64,
    covered_since: Option<i64>,
}

/// A channel's posting density around an instant (posts per second).
#[derive(Clone, Copy)]
struct Density {
    /// The estimate itself (0 if the channel has nothing nearby).
    rate: f64,
    /// With soft presence applied: what the channel counts as when the
    /// scarcest channel is looked for (`∞` if absent).
    pace: f64,
}

/// Smallest share of the kernel a coverage interval is credited with, so
/// that a channel covered for an instant doesn't divide by zero.
const MIN_COVER: f64 = 0.05;

/// Area of one half of the unit triangular kernel within `u` (a fraction
/// of the half-width, clamped to `[0, 1]`) of its centre: `0.5` for all of it.
fn half_kernel_area(u: f64) -> f64 {
    let u = u.clamp(0.0, 1.0);
    u - u * u / 2.0
}

struct Run<'a, S: PostSource> {
    chans: Vec<Chan>,
    cs: Vec<ChannelState>,
    heads: Vec<Option<Post>>,
    last: Option<usize>,
    cache: Cache<'a, S>,
    settings: Settings,
    tuning: Tuning,
    filtering: bool,
    skipped: Vec<Item>,
    /// Frontier of the incoming state.
    frontier: Option<Key>,
    /// Newest post of all channels (computed on first use): where the
    /// source's coverage ends.
    end: Option<Option<i64>>,
    /// Per channel, Σ keep fraction over the posts decided in this call.
    expected: Vec<f64>,
}

fn normalize_channels(channels: &[ChannelInput], use_proportions: bool) -> Vec<Chan> {
    let mut seen = HashSet::new();
    let mut out: Vec<Chan> = Vec::new();
    for c in channels {
        if !seen.insert(c.id) {
            continue;
        }
        let w = if use_proportions {
            if !(c.weight.is_finite() && c.weight > 0.0) {
                continue;
            }
            c.weight.clamp(1e-6, 1e6)
        } else {
            1.0
        };
        out.push(Chan {
            id: c.id,
            p: w,
            covered_since: c.covered_since,
        });
    }
    out.sort_by_key(|c| c.id);
    let total: f64 = out.iter().map(|c| c.p).sum();
    for c in &mut out {
        c.p /= total;
    }
    out
}

impl<'a, S: PostSource> Run<'a, S> {
    fn new(
        channels: &[ChannelInput],
        settings: &Settings,
        tuning: &Tuning,
        source: &'a mut S,
        state: Option<State>,
    ) -> Self {
        let chans = normalize_channels(channels, settings.use_proportions);
        let state = state.unwrap_or_default();
        let cs: Vec<ChannelState> = chans
            .iter()
            .map(|c| {
                state
                    .channels
                    .iter()
                    .find(|s| s.id == c.id)
                    .cloned()
                    .unwrap_or(ChannelState {
                        id: c.id,
                        cursor: state.frontier,
                        head_kept: false,
                        keep: 0,
                        rr: 0,
                    })
            })
            .collect();
        let last = state
            .last
            .and_then(|id| chans.iter().position(|c| c.id == id));
        let ids = chans.iter().map(|c| c.id).collect();
        let n = chans.len();
        let mut tuning = *tuning;
        tuning.quantity_window = tuning.quantity_window.max(2);
        tuning.quantity_window_max = tuning.quantity_window_max.max(tuning.quantity_window);
        tuning.horizon_min = tuning.horizon_min.max(0);
        tuning.horizon_max = tuning.horizon_max.max(tuning.horizon_min);
        tuning.horizon_sample = tuning.horizon_sample.max(2);
        tuning.score_window_max = tuning.score_window_max.max(1);
        if !(tuning.score_slots.is_finite() && tuning.score_slots > 0.0) {
            tuning.score_slots = Tuning::default().score_slots;
        }
        if !(tuning.horizon_gap_multiple.is_finite() && tuning.horizon_gap_multiple >= 0.0) {
            tuning.horizon_gap_multiple = Tuning::default().horizon_gap_multiple;
        }
        Self {
            heads: vec![None; chans.len()],
            chans,
            cs,
            last,
            cache: Cache::new(source, ids),
            settings: *settings,
            tuning,
            filtering: settings.use_proportions && !settings.allow_quantity_overflow,
            skipped: Vec::new(),
            frontier: state.frontier,
            end: None,
            expected: vec![0.0; n],
        }
    }

    fn run(&mut self, limit: usize) -> Page {
        let mut items = Vec::new();
        let mut prominence: Vec<u8> = Vec::new();
        let done = loop {
            for ci in 0..self.chans.len() {
                if self.heads[ci].is_none() {
                    self.heads[ci] = self.resolve(ci);
                }
            }
            if self.heads.iter().all(Option::is_none) {
                break true;
            }
            if items.len() >= limit {
                break false;
            }
            let Some(ci) = self.pick() else {
                break true;
            };
            let Some(post) = self.heads[ci].take() else {
                break true;
            };
            let cs = &mut self.cs[ci];
            cs.cursor = Some(post.key());
            cs.head_kept = false;
            self.last = Some(ci);
            items.push(Item {
                post_id: post.id,
                channel_id: self.chans[ci].id,
                published: post.published,
            });
            prominence.push(post.prominence);
        };
        // The frontier is computed from the composition order, before the
        // front-page float below, so continuation doesn't depend on it.
        let ordered_last = items.last().copied();
        let frontier = self
            .heads
            .iter()
            .flatten()
            .map(Post::key)
            .max()
            .or_else(|| ordered_last.map(|i: Item| (i.published, i.post_id)))
            .or(self.frontier);
        let items = float_prominent(items, &prominence);
        let expected_kept = self
            .chans
            .iter()
            .zip(&self.expected)
            .filter(|(_, e)| **e > 0.0)
            .map(|(c, e)| (c.id, *e))
            .collect();
        Page {
            items,
            skipped: std::mem::take(&mut self.skipped),
            expected_kept,
            state: State {
                channels: self.cs.clone(),
                last: self.last.map(|ci| self.chans[ci].id),
                frontier,
            },
            done,
        }
    }

    /// Finds channel `ci`'s next kept post, consuming (and reporting) the
    /// skipped ones before it.
    fn resolve(&mut self, ci: usize) -> Option<Post> {
        loop {
            let next = self.cache.next(ci, self.cs[ci].cursor)?;
            if self.cs[ci].head_kept {
                return Some(next);
            }
            // Front-page posts are never trimmed, and don't use up the
            // channel's share (its keep credit is left alone).
            let keep = if next.is_prominent() {
                self.expected[ci] += 1.0;
                true
            } else if self.filtering {
                self.decide(ci, &next)
            } else {
                self.expected[ci] += 1.0;
                true
            };
            if keep {
                self.cs[ci].head_kept = true;
                return Some(next);
            }
            self.cs[ci].cursor = Some(next.key());
            self.skipped.push(Item {
                post_id: next.id,
                channel_id: self.chans[ci].id,
                published: next.published,
            });
        }
    }

    /// Where the source's coverage ends: the newest post of any channel.
    fn end(&mut self) -> Option<i64> {
        if let Some(end) = self.end {
            return end;
        }
        let end = (0..self.chans.len())
            .filter_map(|ci| self.cache.newest(ci))
            .max();
        self.end = Some(end);
        end
    }

    /// Channel `j`'s posting density around instant `t` (see *Quantity* in
    /// the crate docs). `own`: `t` is one of `j`'s posts.
    fn density(&mut self, j: usize, t: i64, own: bool) -> Density {
        let w_min = (self.tuning.quantity_window / 2).max(1);
        let w_max = (self.tuning.quantity_window_max / 2).max(w_min);
        let k = self.tuning.quantity_neighbors.max(1);
        let end = self.end();
        // Before its coverage starts a channel is measured at the start.
        let (t, lo) = match self.chans[j].covered_since {
            Some(cs) if own => (t, Some(cs.min(t))),
            Some(cs) => (t.max(cs), Some(cs)),
            None => (t, None),
        };
        let hi = end.map(|e| e.max(t));
        // Neighbourhood half-width: twice the distance to the k-th nearest
        // post, within [w_min, w_max]. Dense channels are settled by a
        // short probe; only sparse ones read up to w_max away.
        let half = match self.cache.kth_distance(j, t, k, w_min / 2, w_min) {
            Some(_) => w_min,
            None => match self.cache.kth_distance(j, t, k, w_max / 2, w_max) {
                Some(d) => d.saturating_mul(2).clamp(w_min, w_max),
                None => w_max,
            },
        };
        let top_reach = if half == w_min { w_min } else { w_max };
        let n = self.cache.mass(j, t, half, top_reach);
        if n <= EPS {
            return Density {
                rate: 0.0,
                pace: f64::INFINITY,
            };
        }
        let h = half as f64;
        let side = |len: Option<i64>| len.map_or(0.5, |l| half_kernel_area(l as f64 / h));
        let cover =
            (side(lo.map(|lo| t.saturating_sub(lo))) + side(hi.map(|hi| hi - t))).max(MIN_COVER);
        let m = n / cover;
        Density {
            rate: m / h,
            pace: m.max(1.0 / m) / h,
        }
    }

    fn densities(&mut self, t: i64, own: Option<usize>) -> Vec<Density> {
        (0..self.chans.len())
            .map(|j| self.density(j, t, own == Some(j)))
            .collect()
    }

    /// Keep fraction `f_j` of every channel given their densities.
    fn fractions(&self, densities: &[Density]) -> Vec<f64> {
        let d: Vec<f64> = densities
            .iter()
            .zip(&self.chans)
            .map(|(x, c)| x.pace / c.p)
            .collect();
        let pace = d.iter().copied().fold(f64::INFINITY, f64::min);
        d.iter()
            .map(|&dj| {
                if dj.is_finite() && dj > 0.0 {
                    (pace / dj).min(1.0)
                } else {
                    1.0
                }
            })
            .collect()
    }

    /// Quantity filter: keep or skip channel `ci`'s next post `x`.
    fn decide(&mut self, ci: usize, x: &Post) -> bool {
        let densities = self.densities(x.published, Some(ci));
        let f = self.fractions(&densities)[ci];
        self.expected[ci] += f;
        if f >= 1.0 - EPS {
            self.cs[ci].keep = 0;
            return true;
        }
        let max_m = self.tuning.score_window_max;
        let m = ((self.tuning.score_slots / f).ceil() as usize).clamp(1, max_m);
        let rest = self.cache.below(ci, Some(x.key()), m - 1, i64::MIN);
        let xs = x.rank_score();
        let rank = rest.iter().filter(|p| p.rank_score() > xs).count();
        let k = from_fixed(self.cs[ci].keep);
        let budget = k + f * (rest.len() + 1) as f64;
        let keep = rank as f64 + 0.5 <= budget;
        let bound = max_m as f64 + 2.0;
        let k = (k + f - if keep { 1.0 } else { 0.0 }).clamp(-bound, bound);
        self.cs[ci].keep = to_fixed(k);
        keep
    }

    fn pick(&mut self) -> Option<usize> {
        let newest = (0..self.chans.len())
            .filter_map(|ci| self.heads[ci].map(|p| (p.key(), ci)))
            .max_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)))?;
        if !self.settings.use_proportions || self.settings.order == Order::Chronological {
            return Some(newest.1);
        }
        let eligible: Vec<usize> = match self.settings.order {
            Order::Diverse => {
                let h = self.horizon(newest.0.0);
                let cutoff = newest.0.0.saturating_sub(h);
                (0..self.chans.len())
                    .filter(|&ci| self.heads[ci].is_some_and(|p| p.published >= cutoff))
                    .collect()
            }
            _ => (0..self.chans.len())
                .filter(|&ci| self.heads[ci].is_some())
                .collect(),
        };
        Some(self.round_robin(&eligible))
    }

    fn round_robin(&mut self, eligible: &[usize]) -> usize {
        let total: f64 = eligible.iter().map(|&ci| self.chans[ci].p).sum();
        let mut credit: Vec<(usize, f64)> = eligible
            .iter()
            .map(|&ci| (ci, from_fixed(self.cs[ci].rr) + self.chans[ci].p))
            .collect();
        let better = |heads: &[Option<Post>], a: (usize, f64), b: (usize, f64)| {
            // true if a beats b
            if (a.1 - b.1).abs() > EPS {
                return a.1 > b.1;
            }
            let ka = heads[a.0].map(|p| p.key());
            let kb = heads[b.0].map(|p| p.key());
            if ka != kb {
                return ka > kb;
            }
            a.0 < b.0
        };
        let best_of = |heads: &[Option<Post>], skip: Option<usize>| {
            credit
                .iter()
                .copied()
                .filter(|c| Some(c.0) != skip)
                .reduce(|a, b| if better(heads, b, a) { b } else { a })
        };
        let Some(mut best) = best_of(&self.heads, None) else {
            return eligible.first().copied().unwrap_or(0);
        };
        if Some(best.0) == self.last && eligible.len() > 1 {
            if let Some(alt) = best_of(&self.heads, Some(best.0)) {
                let share = self.chans[best.0].p / total;
                if alt.1 > EPS || share < 0.5 - EPS {
                    best = alt;
                }
            }
        }
        for c in &mut credit {
            if c.0 == best.0 {
                c.1 -= total;
            }
            self.cs[c.0].rr = to_fixed(c.1.clamp(-RR_CLAMP, RR_CLAMP));
        }
        best.0
    }

    /// Diverse horizon at the frontier `frontier` (seconds).
    fn horizon(&mut self, frontier: i64) -> i64 {
        if let Some(h) = self.tuning.horizon_fixed {
            return h.max(0);
        }
        let n = self.tuning.horizon_sample;
        let mut times = Vec::new();
        for ci in 0..self.chans.len() {
            if self.heads[ci].is_some() {
                let cursor = self.cs[ci].cursor;
                times.extend(
                    self.cache
                        .below(ci, cursor, n, i64::MIN)
                        .iter()
                        .map(|p| p.published),
                );
            }
        }
        times.sort_unstable_by(|a, b| b.cmp(a));
        times.truncate(n);
        if times.len() < 2 {
            return self.tuning.horizon_max;
        }
        let mut gaps: Vec<i64> = times
            .windows(2)
            .map(|w| w[0].saturating_sub(w[1]))
            .collect();
        gaps.sort_unstable();
        let median = gaps[(gaps.len() - 1) / 2] as f64;
        let kept = if self.filtering {
            let densities = self.densities(frontier, None);
            let f = self.fractions(&densities);
            let total: f64 = densities.iter().map(|d| d.rate).sum();
            if total > 0.0 {
                densities
                    .iter()
                    .zip(&f)
                    .map(|(d, f)| d.rate * f)
                    .sum::<f64>()
                    / total
            } else {
                1.0
            }
        } else {
            1.0
        };
        let h = self.tuning.horizon_gap_multiple * median / kept.max(1e-6);
        let (lo, hi) = (self.tuning.horizon_min, self.tuning.horizon_max);
        if h.is_finite() {
            (h as i64).clamp(lo, hi)
        } else {
            hi
        }
    }
}

#[cfg(test)]
mod tests;
