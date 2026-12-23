//! Property tests over random channels, weights, timestamps and scores, for
//! every settings combination.

use std::collections::{HashMap, HashSet};

use proptest::prelude::*;
use sluice_compose::{
    ChannelInput, Item, MemorySource, Order, Page, Post, Settings, State, Tuning, compose_tuned,
};

const DAY: i64 = 86_400;
const BASE: i64 = 1_800_000_000;

#[derive(Clone, Debug)]
struct Case {
    chans: Vec<ChannelInput>,
    posts: Vec<(i64, Post)>,
}

impl Case {
    fn source(&self) -> MemorySource {
        MemorySource::new(self.posts.iter().copied())
    }

    fn weight(&self, channel: i64) -> f64 {
        self.chans
            .iter()
            .find(|c| c.id == channel)
            .map_or(0.0, |c| c.weight)
    }
}

fn weight() -> impl Strategy<Value = f64> {
    prop_oneof![Just(1.0), Just(2.0), Just(3.0), 0.2f64..5.0]
}

fn score() -> impl Strategy<Value = f64> {
    prop_oneof![
        4 => 0.0f64..1000.0,
        2 => (0u8..5).prop_map(f64::from),
        1 => Just(f64::NAN),
    ]
}

/// Coverage start as an offset back from `BASE` (anywhere, including after
/// some of the channel's posts), or none.
fn covered() -> impl Strategy<Value = Option<i64>> {
    prop_oneof![2 => Just(None), 1 => (0i64..40 * DAY).prop_map(Some)]
}

/// One channel: weight, coverage, then `(offset into its span, score)` per post.
type Chan = ((f64, Option<i64>), Vec<(i64, f64)>);

fn channel(max_posts: usize) -> impl Strategy<Value = Chan> {
    (weight(), covered(), 60i64..30 * DAY, 0i64..5 * DAY).prop_flat_map(
        move |(w, cov, span, start)| {
            (
                Just((w, cov)),
                prop::collection::vec(
                    ((0..span).prop_map(move |x| start + x), score()),
                    0..max_posts,
                ),
            )
        },
    )
}

fn build(chans: Vec<Chan>) -> Case {
    let mut id = 0;
    let mut posts = Vec::new();
    let mut inputs = Vec::new();
    for (ci, ((w, cov), ps)) in chans.into_iter().enumerate() {
        let cid = ci as i64 + 1;
        inputs.push(ChannelInput {
            covered_since: cov.map(|c| BASE - c),
            ..ChannelInput::new(cid, w)
        });
        for (off, score) in ps {
            id += 1;
            posts.push((
                cid,
                Post {
                    id,
                    published: BASE - off,
                    score,
                    prominence: 0,
                },
            ));
        }
    }
    Case {
        chans: inputs,
        posts,
    }
}

fn case(max_channels: usize, max_posts: usize) -> impl Strategy<Value = Case> {
    prop::collection::vec(channel(max_posts), 1..=max_channels).prop_map(build)
}

fn all_settings() -> Vec<Settings> {
    let mut v = vec![Settings {
        use_proportions: false,
        order: Order::Diverse,
        allow_quantity_overflow: false,
    }];
    for order in [Order::Chronological, Order::Diverse, Order::StrictlyDiverse] {
        for overflow in [true, false] {
            v.push(Settings {
                use_proportions: true,
                order,
                allow_quantity_overflow: overflow,
            });
        }
    }
    v
}

/// Composes everything in pages of `page`, round-tripping the state
/// through JSON each time.
fn paged(case: &Case, s: &Settings, t: &Tuning, page: usize) -> (Vec<Item>, Vec<Item>, State) {
    let mut src = case.source();
    let (mut items, mut skipped, mut state) = (Vec::new(), Vec::new(), None);
    loop {
        let p = compose_tuned(&case.chans, s, t, &mut src, state, page);
        items.extend(p.items);
        skipped.extend(p.skipped);
        let json = serde_json::to_string(&p.state).unwrap();
        state = Some(serde_json::from_str(&json).unwrap());
        if p.done {
            return (items, skipped, state.unwrap());
        }
        assert!(items.len() + skipped.len() <= case.posts.len() + 1);
    }
}

fn once(case: &Case, s: &Settings, t: &Tuning, limit: usize) -> Page {
    compose_tuned(&case.chans, s, t, &mut case.source(), None, limit)
}

fn key(i: &Item) -> (i64, i64) {
    (i.published, i.post_id)
}

/// Basic invariants that hold for every setting.
fn check_basic(case: &Case, s: &Settings, t: &Tuning) -> Result<(), TestCaseError> {
    let whole = once(case, s, t, usize::MAX);
    prop_assert!(whole.done);
    let (items, skipped) = (&whole.items, &whole.skipped);

    // no post twice, items and skipped disjoint
    let mut seen = HashSet::new();
    for i in items.iter().chain(skipped) {
        prop_assert!(seen.insert(i.post_id), "post {} twice", i.post_id);
    }
    // within a channel, newest first
    let mut last: HashMap<i64, (i64, i64)> = HashMap::new();
    for i in items {
        if let Some(prev) = last.insert(i.channel_id, key(i)) {
            prop_assert!(prev > key(i), "channel {} out of order", i.channel_id);
        }
    }
    // items ∪ skipped == all posts of included channels
    let included: HashSet<i64> = case
        .chans
        .iter()
        .filter(|c| !s.use_proportions || c.weight > 0.0)
        .map(|c| c.id)
        .collect();
    let expected: HashSet<i64> = case
        .posts
        .iter()
        .filter(|(c, _)| included.contains(c))
        .map(|(_, p)| p.id)
        .collect();
    prop_assert_eq!(&seen, &expected);
    if !s.use_proportions || s.allow_quantity_overflow {
        prop_assert!(skipped.is_empty());
    }
    // expected_kept: one per post when nothing is trimmed, else between 0
    // and the channel's post count
    for &(c, e) in &whole.expected_kept {
        let n = items
            .iter()
            .chain(skipped)
            .filter(|i| i.channel_id == c)
            .count() as f64;
        prop_assert!(
            e.is_finite() && e > 0.0 && e <= n + 1e-6,
            "channel {c}: {e} of {n}"
        );
        if !s.use_proportions || s.allow_quantity_overflow {
            prop_assert!((e - n).abs() < 1e-6);
        }
    }
    if !s.use_proportions {
        let mut all: Vec<Item> = case
            .posts
            .iter()
            .map(|&(c, p)| Item {
                post_id: p.id,
                channel_id: c,
                published: p.published,
            })
            .collect();
        all.sort_by_key(|i| std::cmp::Reverse(key(i)));
        prop_assert_eq!(items, &all);
    }

    // pagination: 3 × 20 == 60, and pages of 7 == everything
    let mut src = case.source();
    let (mut it, mut sk, mut state) = (Vec::new(), Vec::new(), None);
    for _ in 0..3 {
        let p = compose_tuned(&case.chans, s, t, &mut src, state, 20);
        it.extend(p.items);
        sk.extend(p.skipped);
        state = Some(p.state);
    }
    let sixty = once(case, s, t, 60);
    prop_assert_eq!(&it, &sixty.items);
    prop_assert_eq!(&sk, &sixty.skipped);
    prop_assert_eq!(state.as_ref(), Some(&sixty.state));
    let (it, sk, _) = paged(case, s, t, 7);
    prop_assert_eq!(&it, items);
    prop_assert_eq!(&sk, skipped);
    Ok(())
}

/// Same-channel adjacency only when no other channel was eligible, or when
/// the repeating channel holds at least half of the eligible weight (in which
/// case repeats are unavoidable). Needs a fixed horizon for Diverse so the
/// test can recompute eligibility.
fn check_adjacency(case: &Case, s: &Settings, t: &Tuning) -> Result<(), TestCaseError> {
    let items = once(case, s, t, usize::MAX).items;
    for i in 1..items.len() {
        let c = items[i].channel_id;
        if items[i - 1].channel_id != c {
            continue;
        }
        let mut heads: HashMap<i64, &Item> = HashMap::new();
        for it in &items[i..] {
            heads.entry(it.channel_id).or_insert(it);
        }
        let frontier = heads.values().map(|h| h.published).max().unwrap_or(0);
        let eligible: Vec<i64> = heads
            .values()
            .filter(|h| match s.order {
                Order::Diverse => h.published >= frontier - t.horizon_fixed.unwrap(),
                _ => true,
            })
            .map(|h| h.channel_id)
            .collect();
        if eligible.len() <= 1 {
            continue;
        }
        let total: f64 = eligible.iter().map(|&e| case.weight(e)).sum();
        let share = case.weight(c) / total;
        prop_assert!(
            share >= 0.5 - 1e-9,
            "channel {c} repeated at {i} with share {share} among {eligible:?}"
        );
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 96, ..ProptestConfig::default() })]

    #[test]
    fn invariants(case in case(4, 50)) {
        for s in all_settings() {
            check_basic(&case, &s, &Tuning::default())?;
        }
    }

    #[test]
    fn invariants_small_windows(case in case(3, 40), h in 0i64..2 * DAY, w in 2i64..2 * DAY) {
        let t = Tuning { horizon_fixed: Some(h), quantity_window: w, score_slots: 1.5, ..Tuning::default() };
        for s in all_settings() {
            check_basic(&case, &s, &t)?;
        }
    }

    #[test]
    fn adjacency(case in case(4, 40), h in 0i64..3 * DAY) {
        let t = Tuning { horizon_fixed: Some(h), ..Tuning::default() };
        for order in [Order::Diverse, Order::StrictlyDiverse] {
            for overflow in [true, false] {
                let s = Settings { use_proportions: true, order, allow_quantity_overflow: overflow };
                check_adjacency(&case, &s, &t)?;
            }
        }
    }
}

/// Channels posting steadily (uniformly random times) over a common span.
fn steady_case() -> impl Strategy<Value = Case> {
    (2usize..=4, 2i64..20).prop_flat_map(|(n, days)| {
        prop::collection::vec(
            (
                weight().prop_map(|w| (w, None)),
                (5usize..150).prop_flat_map(move |count| {
                    prop::collection::vec((0..days * DAY, score()), count)
                }),
            ),
            n,
        )
        .prop_map(build)
    })
}

/// Worst over-representation over windows of `k` items in which every
/// channel present still has posts after the window (so nobody was over its
/// share merely because the others had run dry).
fn worst_excess(case: &Case, items: &[Item], k: usize) -> f64 {
    let mut worst: f64 = 0.0;
    if items.len() < k {
        return 0.0;
    }
    let mut last_pos: HashMap<i64, usize> = HashMap::new();
    for (i, it) in items.iter().enumerate() {
        last_pos.insert(it.channel_id, i);
    }
    for s in 0..=items.len() - k {
        let w = &items[s..s + k];
        let mut counts: HashMap<i64, usize> = HashMap::new();
        for it in w {
            *counts.entry(it.channel_id).or_default() += 1;
        }
        if counts.keys().any(|c| last_pos[c] < s + k) {
            continue;
        }
        let total: f64 = counts.keys().map(|&c| case.weight(c)).sum();
        for (&c, &n) in &counts {
            let excess = n as f64 / k as f64 - case.weight(c) / total;
            worst = worst.max(excess);
        }
    }
    worst
}

proptest! {
    // Statistical property: fixed seed so it can't flake.
    #![proptest_config(ProptestConfig {
        cases: 128,
        rng_seed: proptest::test_runner::RngSeed::Fixed(0x5eed),
        ..ProptestConfig::default()
    })]

    /// With quantity overflow off, no channel exceeds its proportion
    /// (renormalised over the channels in the stretch) by more than a
    /// tolerance. StrictlyDiverse places by proportion directly, so it is
    /// tight even on short stretches. Chronological and Diverse match
    /// *rates* in time; their output positions still carry the randomness
    /// of when posts arrived (a 24-item stretch of a 45% channel has a
    /// binomial σ of 0.1), so they are checked on longer stretches.
    #[test]
    fn quantity_share(case in steady_case()) {
        for (order, k, tol) in [
            (Order::StrictlyDiverse, 24, 0.10),
            (Order::Diverse, 96, 0.15),
            (Order::Chronological, 96, 0.15),
        ] {
            let s = Settings { use_proportions: true, order, allow_quantity_overflow: false };
            let items = once(&case, &s, &Tuning::default(), usize::MAX).items;
            let e = worst_excess(&case, &items, k);
            prop_assert!(e <= tol, "{:?}: excess {} over {}-item stretches", order, e, k);
        }
    }
}
