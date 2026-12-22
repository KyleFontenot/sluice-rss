//! Hand-built cases for each mode.

use super::*;

const MIN: i64 = 60;
const DAY: i64 = 24 * HOUR;
const NOW: i64 = 1_800_000_000;

fn ch(id: i64, weight: f64) -> ChannelInput {
    ChannelInput { id, weight }
}

fn settings(order: Order, overflow: bool) -> Settings {
    Settings {
        use_proportions: true,
        order,
        allow_quantity_overflow: overflow,
    }
}

/// Posts given as `(channel, published, score)`; ids are assigned in order.
fn source(posts: &[(i64, i64, f64)]) -> MemorySource {
    MemorySource::new(posts.iter().enumerate().map(|(i, &(c, t, s))| {
        (
            c,
            Post {
                id: i as i64 + 1,
                published: t,
                score: s,
            },
        )
    }))
}

/// Composes everything, in pages of `page`.
fn all(
    chans: &[ChannelInput],
    s: Settings,
    tuning: &Tuning,
    src: &mut MemorySource,
    page: usize,
) -> (Vec<Item>, Vec<Item>) {
    let (mut items, mut skipped, mut state) = (Vec::new(), Vec::new(), None);
    for _ in 0..100_000 {
        let p = compose_tuned(chans, &s, tuning, src, state, page);
        items.extend(p.items);
        skipped.extend(p.skipped);
        state = Some(p.state);
        if p.done {
            return (items, skipped);
        }
    }
    panic!("did not finish");
}

fn letters(items: &[Item]) -> String {
    items
        .iter()
        .map(|i| char::from(b'A' + (i.channel_id - 1) as u8))
        .collect()
}

fn run(chans: &[ChannelInput], s: Settings, posts: &[(i64, i64, f64)]) -> (String, Vec<Item>) {
    let (items, _) = all(chans, s, &Tuning::default(), &mut source(posts), 1000);
    (letters(&items), items)
}

/// `n` posts of channel `c`, `gap` apart, newest at `start`.
fn series(c: i64, start: i64, gap: i64, n: usize) -> Vec<(i64, i64, f64)> {
    (0..n as i64).map(|i| (c, start - i * gap, 1.0)).collect()
}

#[test]
fn proportions_off_is_reverse_chronological() {
    let posts = [
        (1, 100, 0.0),
        (2, 300, 0.0),
        (1, 300, 0.0),
        (2, 50, 0.0),
        (3, 200, f64::NAN),
    ];
    let s = Settings {
        use_proportions: false,
        order: Order::StrictlyDiverse,
        allow_quantity_overflow: false,
    };
    // weights are ignored, even invalid ones
    let chans = [ch(1, 1.0), ch(2, 0.0), ch(3, f64::NAN)];
    let (items, skipped) = all(&chans, s, &Tuning::default(), &mut source(&posts), 2);
    let ids: Vec<i64> = items.iter().map(|i| i.post_id).collect();
    assert_eq!(ids, vec![3, 2, 5, 1, 4]);
    assert!(skipped.is_empty());
}

#[test]
fn chronological_is_chronological() {
    let mut posts = series(1, NOW, 10 * MIN, 10);
    posts.extend(series(2, NOW - 100 * MIN, 10 * MIN, 10));
    let (l, items) = run(
        &[ch(1, 1.0), ch(2, 1.0)],
        settings(Order::Chronological, true),
        &posts,
    );
    assert_eq!(l, "AAAAAAAAAABBBBBBBBBB");
    assert!(items.windows(2).all(|w| w[0].published >= w[1].published));
}

#[test]
fn equal_weights_alternate() {
    // A's ten posts are all newer than B's, but all within an hour or so.
    let mut posts = series(1, NOW, 3 * MIN, 10);
    posts.extend(series(2, NOW - 30 * MIN, 3 * MIN, 10));
    for order in [Order::Diverse, Order::StrictlyDiverse] {
        let (l, _) = run(&[ch(1, 1.0), ch(2, 1.0)], settings(order, true), &posts);
        assert_eq!(l, "ABABABABABABABABABAB", "{order:?}");
    }
}

#[test]
fn three_to_one() {
    let mut posts = series(1, NOW, MIN, 60);
    posts.extend(series(2, NOW - 30, MIN, 60));
    for order in [Order::Diverse, Order::StrictlyDiverse] {
        let (l, _) = run(&[ch(1, 3.0), ch(2, 1.0)], settings(order, true), &posts);
        let head = &l[..40];
        assert_eq!(head.matches('A').count(), 30, "{order:?} {head}");
        assert!(!head.contains("BB"), "{order:?} {head}");
        assert!(!head.contains("AAAA"), "{order:?} {head}");
    }
}

#[test]
fn burst_within_horizon() {
    // ten A releases within an hour; one B post in the middle of them
    let mut posts = series(1, NOW, 6 * MIN, 10);
    posts.push((2, NOW - 30 * MIN, 1.0));
    let chans = [ch(1, 1.0), ch(2, 1.0)];
    let (l, _) = run(&chans, settings(Order::Chronological, true), &posts);
    assert_eq!(l, "AAAAABAAAAA");
    let (l, _) = run(&chans, settings(Order::Diverse, true), &posts);
    assert_eq!(l, "ABAAAAAAAAA");
    let (l, _) = run(&chans, settings(Order::StrictlyDiverse, true), &posts);
    assert_eq!(l, "ABAAAAAAAAA");
}

#[test]
fn burst_beyond_horizon() {
    // the B post is three days older than the burst (beyond the 48h cap):
    // Diverse keeps the burst together, StrictlyDiverse pulls B in anyway.
    let mut posts = series(1, NOW, 6 * MIN, 10);
    posts.push((2, NOW - 3 * DAY, 1.0));
    let chans = [ch(1, 1.0), ch(2, 1.0)];
    let (l, _) = run(&chans, settings(Order::Diverse, true), &posts);
    assert_eq!(l, "AAAAAAAAAAB");
    let (l, _) = run(&chans, settings(Order::StrictlyDiverse, true), &posts);
    assert_eq!(l, "ABAAAAAAAAA");
}

#[test]
fn strictly_diverse_spreads_across_time() {
    // B posts once a day, A every ten minutes
    let mut posts = series(1, NOW, 10 * MIN, 30);
    posts.extend(series(2, NOW - 5 * MIN, DAY, 5));
    let chans = [ch(1, 1.0), ch(2, 1.0)];
    let (l, _) = run(&chans, settings(Order::StrictlyDiverse, true), &posts);
    assert!(l.starts_with("ABABABABAB"), "{l}");
    let (l, _) = run(&chans, settings(Order::Diverse, true), &posts);
    // only B's newest post is near A's run
    assert!(l.starts_with("ABAAAAAA"), "{l}");
}

#[test]
fn quantity_trims_busy_channel_to_its_share() {
    // A: 100/day, B: 10/day, equal weights, one week
    let mut posts = Vec::new();
    for i in 0..700 {
        posts.push((1, NOW - i * (DAY / 100), ((i * 37) % 101) as f64));
    }
    for i in 0..70 {
        posts.push((2, NOW - 300 - i * (DAY / 10), 1.0));
    }
    let chans = [ch(1, 1.0), ch(2, 1.0)];
    for order in [Order::Chronological, Order::Diverse, Order::StrictlyDiverse] {
        let mut src = source(&posts);
        let (items, skipped) = all(
            &chans,
            settings(order, false),
            &Tuning::default(),
            &mut src,
            25,
        );
        let a = items.iter().filter(|i| i.channel_id == 1).count();
        let b = items.iter().filter(|i| i.channel_id == 2).count();
        assert_eq!(b, 70, "{order:?}: B is never trimmed");
        assert!((60..=85).contains(&a), "{order:?}: a={a} b={b}");
        assert_eq!(items.len() + skipped.len(), 770);
        // the kept A posts are the better ones
        let score = |id: i64| posts[(id - 1) as usize].2;
        let mean = |v: &mut dyn Iterator<Item = f64>| {
            let (s, n) = v.fold((0.0, 0), |(s, n), x| (s + x, n + 1));
            s / f64::from(n)
        };
        let kept = mean(
            &mut items
                .iter()
                .filter(|i| i.channel_id == 1)
                .map(|i| score(i.post_id)),
        );
        let dropped = mean(&mut skipped.iter().map(|i| score(i.post_id)));
        assert!(
            kept > dropped + 20.0,
            "{order:?}: kept {kept} dropped {dropped}"
        );
        // and the share holds locally, not just in total
        for w in items.windows(20) {
            let a = w.iter().filter(|i| i.channel_id == 1).count();
            assert!((5..=15).contains(&a), "{order:?}: {}", letters(w));
        }
    }
}

#[test]
fn quantity_equal_scores_keeps_evenly() {
    let mut posts = series(1, NOW, DAY / 40, 280);
    posts.extend(series(2, NOW - 100, DAY / 4, 28));
    let chans = [ch(1, 3.0), ch(2, 1.0)];
    let (l, items) = run(&chans, settings(Order::Chronological, false), &posts);
    let a = l.matches('A').count();
    assert!((70..=95).contains(&a), "{a} {l}");
    // kept A posts are spread out, not clumped: no gap between consecutive
    // kept A posts is more than three times the average
    let ts: Vec<i64> = items
        .iter()
        .filter(|i| i.channel_id == 1)
        .map(|i| i.published)
        .collect();
    let avg = (ts[0] - ts[ts.len() - 1]) / (ts.len() as i64 - 1);
    assert!(ts.windows(2).all(|w| w[0] - w[1] <= 3 * avg), "{ts:?}");
}

#[test]
fn single_active_channel_is_not_trimmed() {
    let posts = series(1, NOW, MIN, 500);
    let (items, skipped) = all(
        &[ch(1, 1.0), ch(2, 5.0)],
        settings(Order::Diverse, false),
        &Tuning::default(),
        &mut source(&posts),
        50,
    );
    assert_eq!(items.len(), 500);
    assert!(skipped.is_empty());
}

#[test]
fn dormant_channel_does_not_trim() {
    // B last posted a month before A's recent activity
    let mut posts = series(1, NOW, HOUR, 24 * 7);
    posts.extend(series(2, NOW - 40 * DAY, DAY, 5));
    let (l, _) = run(
        &[ch(1, 1.0), ch(2, 1.0)],
        settings(Order::Chronological, false),
        &posts,
    );
    assert!(l.starts_with(&"A".repeat(24 * 5)), "{l}");
    assert!(l.ends_with("BBBBB"));
}

#[test]
fn overflow_fills_where_others_run_dry() {
    let mut posts = series(1, NOW, MIN, 50);
    posts.extend(series(2, NOW - 30, MIN, 5));
    let (l, _) = run(
        &[ch(1, 1.0), ch(2, 1.0)],
        settings(Order::StrictlyDiverse, true),
        &posts,
    );
    assert_eq!(&l[..10], "ABABABABAB");
    assert_eq!(l.len(), 55);
}

#[test]
fn invalid_weights_are_excluded() {
    let posts = [(1, 10, 0.0), (2, 20, 0.0), (3, 30, 0.0), (4, 40, 0.0)];
    let chans = [
        ch(1, 1.0),
        ch(2, 0.0),
        ch(3, f64::NAN),
        ch(4, f64::INFINITY),
        ch(1, 9.0),
    ];
    for order in [Order::Chronological, Order::Diverse, Order::StrictlyDiverse] {
        for overflow in [true, false] {
            let (l, _) = run(&chans, settings(order, overflow), &posts);
            assert_eq!(l, "A");
        }
    }
    let p = compose(
        &[ch(1, -1.0)],
        &settings(Order::Diverse, false),
        &mut source(&posts),
        None,
        10,
    );
    assert!(p.items.is_empty() && p.done);
    let p = compose(
        &[],
        &settings(Order::Diverse, false),
        &mut source(&posts),
        None,
        10,
    );
    assert!(p.items.is_empty() && p.done);
}

/// A source that misbehaves: ignores `before`, returns posts unsorted and
/// duplicated.
struct Sloppy(Vec<Post>);

impl PostSource for Sloppy {
    fn posts(&mut self, _channel: i64, _before: Option<Key>, _limit: usize) -> Vec<Post> {
        let mut v = self.0.clone();
        v.extend(self.0.iter().rev().copied());
        v
    }
}

#[test]
fn sloppy_source_is_sanitised() {
    let posts: Vec<Post> = (0..300)
        .map(|i| Post {
            id: i,
            published: (i * 7919) % 1000,
            score: if i % 3 == 0 { f64::NAN } else { i as f64 },
        })
        .collect();
    for s in [
        settings(Order::Diverse, false),
        settings(Order::StrictlyDiverse, true),
    ] {
        let mut src = Sloppy(posts.clone());
        let p = compose(&[ch(1, 1.0), ch(2, 1.0)], &s, &mut src, None, 10_000);
        assert!(p.done);
        // each channel yields each post once (both channels see the same posts)
        assert_eq!(p.items.len() + p.skipped.len(), 600);
        let mut seen = HashSet::new();
        assert!(
            p.items
                .iter()
                .all(|i| seen.insert((i.channel_id, i.post_id)))
        );
    }
}

#[test]
fn state_is_compact_and_round_trips() {
    let mut posts = Vec::new();
    for c in 1..=5 {
        posts.extend(series(c, NOW - c * 77, 13 * MIN + c, 200));
    }
    let chans: Vec<ChannelInput> = (1..=5).map(|c| ch(c, c as f64)).collect();
    let s = settings(Order::Diverse, false);
    let mut src = source(&posts);
    let whole = compose(&chans, &s, &mut src, None, 60);
    let mut items = Vec::new();
    let mut skipped = Vec::new();
    let mut state = None;
    for _ in 0..3 {
        let p = compose(&chans, &s, &mut src, state, 20);
        items.extend(p.items);
        skipped.extend(p.skipped);
        let json = serde_json::to_string(&p.state).unwrap();
        assert!(json.len() < 400, "{json}");
        state = Some(serde_json::from_str(&json).unwrap());
    }
    assert_eq!(items, whole.items);
    assert_eq!(skipped, whole.skipped);
    assert_eq!(state.unwrap(), whole.state);
}

#[test]
fn garbage_state_does_not_panic() {
    let posts = series(1, NOW, MIN, 10);
    let state: State =
        serde_json::from_str(r#"{"c":[{"i":1,"k":[5,5],"h":true,"q":-99999999999999,"r":9223372036854775807},{"i":9}],"l":42}"#)
            .unwrap();
    let p = compose(
        &[ch(1, 1.0)],
        &settings(Order::Diverse, false),
        &mut source(&posts),
        Some(state),
        10,
    );
    assert!(p.items.is_empty() && p.done);
}

#[test]
fn channel_added_mid_scroll_starts_at_frontier() {
    let a = series(1, NOW, MIN, 100);
    let mut both = a.clone();
    both.extend(series(2, NOW, MIN, 100));
    let s = settings(Order::Chronological, true);
    let first = compose(&[ch(1, 1.0)], &s, &mut source(&a), None, 50);
    let next = compose(
        &[ch(1, 1.0), ch(2, 1.0)],
        &s,
        &mut source(&both),
        Some(first.state),
        10,
    );
    let newest_b = next
        .items
        .iter()
        .filter(|i| i.channel_id == 2)
        .map(|i| i.published)
        .max();
    assert!(newest_b.unwrap() <= first.items.last().unwrap().published);
}

#[test]
fn deterministic() {
    let mut posts = Vec::new();
    for c in 1..=4 {
        posts.extend((0..150).map(|i| (c, NOW - i * (c * 997 % 3001 + 60), ((i * c) % 17) as f64)));
    }
    let chans: Vec<ChannelInput> = (1..=4).map(|c| ch(c, 1.0 + c as f64)).collect();
    for order in [Order::Chronological, Order::Diverse, Order::StrictlyDiverse] {
        let a = run(&chans, settings(order, false), &posts);
        let b = run(&chans, settings(order, false), &posts);
        assert_eq!(a, b);
    }
}

#[test]
fn large_channels_are_read_lazily() {
    // 50k HN-like posts plus a weekly blog going back four years
    let mut posts = series(1, NOW, DAY / 100, 50_000);
    posts.extend(series(2, NOW - 3 * HOUR, 7 * DAY, 200));
    let chans = [ch(1, 3.0), ch(2, 1.0)];
    for order in [Order::Chronological, Order::Diverse, Order::StrictlyDiverse] {
        for overflow in [true, false] {
            let mut src = source(&posts);
            let mut state = None;
            for _ in 0..3 {
                let p = compose(&chans, &settings(order, overflow), &mut src, state, 20);
                assert_eq!(p.items.len(), 20);
                state = Some(p.state);
            }
            // a few thousand posts at most, never whole channels
            assert!(
                src.calls() < 120,
                "{order:?} {overflow}: {} calls",
                src.calls()
            );
        }
    }
}
