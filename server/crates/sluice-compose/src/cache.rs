//! Per-call cache of channel posts, fetched lazily from a [`PostSource`].
//!
//! The composer looks at each channel in two ways:
//!
//! * sequentially, from the channel's cursor downwards (its own stream), and
//! * by random access around an arbitrary instant (the quantity filter needs
//!   to know how many posts *every* channel has near the post being decided).
//!
//! Both are served by "segments": contiguous, newest-first runs of a channel's
//! posts. A segment knows its exclusive upper bound and, once a fetch came back
//! empty, that nothing exists below its last post. Every question the composer
//! asks has the shape "posts strictly older than `before`", which a segment can
//! answer as soon as it covers the start of that range; it is then extended
//! downwards in batches as far as needed. A handful of segments per channel are
//! kept (least recently used is evicted) so that a sequential sweep near "now"
//! and probes around an old post of another channel don't refetch each other's
//! data on every step.
//!
//! Nothing here influences *results*: answers depend only on the data in the
//! source, never on batch boundaries or on which segment served them. That is
//! what makes the composer's output independent of how it is paginated.

use crate::{Key, Post, PostSource};

/// Posts requested from the source per fetch.
const BATCH: usize = 128;
/// Segments kept per channel.
const MAX_SEGMENTS: usize = 6;

struct Segment {
    /// Exclusive upper bound of the covered key range; `None` = unbounded.
    upper: Option<Key>,
    /// Strictly decreasing keys, all below `upper`.
    posts: Vec<Post>,
    /// `prefix[i]` = sum of `published` over `posts[..i]`.
    prefix: Vec<i128>,
    /// No posts exist below the last one.
    bottom: bool,
    used: u64,
}

impl Segment {
    fn new(upper: Option<Key>, posts: Vec<Post>, used: u64) -> Self {
        let mut s = Self {
            upper,
            posts: Vec::new(),
            prefix: vec![0],
            bottom: posts.is_empty(),
            used,
        };
        s.append(posts);
        s
    }

    fn append(&mut self, posts: Vec<Post>) {
        let mut acc = self.prefix.last().copied().unwrap_or(0);
        for p in posts {
            acc += i128::from(p.published);
            self.prefix.push(acc);
            self.posts.push(p);
        }
    }

    /// Whether this segment holds every post just below `before`.
    fn covers_start(&self, before: Option<Key>) -> bool {
        let upper_ok = match (self.upper, before) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(u), Some(b)) => u >= b,
        };
        if !upper_ok {
            return false;
        }
        if self.bottom {
            return true;
        }
        match (self.posts.last(), before) {
            (Some(last), Some(b)) => last.key() < b,
            (Some(_), None) => true,
            (None, _) => false,
        }
    }

    fn start_index(&self, before: Option<Key>) -> usize {
        match before {
            None => 0,
            Some(b) => self.posts.partition_point(|p| p.key() >= b),
        }
    }
}

pub(crate) struct Cache<'a, S: PostSource> {
    source: &'a mut S,
    ids: Vec<i64>,
    segs: Vec<Vec<Segment>>,
    clock: u64,
}

impl<'a, S: PostSource> Cache<'a, S> {
    pub(crate) fn new(source: &'a mut S, ids: Vec<i64>) -> Self {
        let segs = ids.iter().map(|_| Vec::new()).collect();
        Self {
            source,
            ids,
            segs,
            clock: 0,
        }
    }

    /// Fetches one batch strictly below `before`, sanitised: wrong-range
    /// posts dropped, sorted newest first, duplicate keys removed.
    fn fetch(&mut self, ci: usize, before: Option<Key>) -> Vec<Post> {
        let mut v = self.source.posts(self.ids[ci], before, BATCH);
        if let Some(b) = before {
            v.retain(|p| p.key() < b);
        }
        v.sort_by_key(|p| std::cmp::Reverse(p.key()));
        v.dedup_by_key(|p| p.key());
        v
    }

    fn segment_for(&mut self, ci: usize, before: Option<Key>) -> usize {
        self.clock += 1;
        let clock = self.clock;
        if let Some(i) = self.segs[ci].iter().position(|s| s.covers_start(before)) {
            self.segs[ci][i].used = clock;
            return i;
        }
        let posts = self.fetch(ci, before);
        let segs = &mut self.segs[ci];
        if segs.len() >= MAX_SEGMENTS {
            if let Some((lru, _)) = segs.iter().enumerate().min_by_key(|(_, s)| s.used) {
                segs.swap_remove(lru);
            }
        }
        segs.push(Segment::new(before, posts, clock));
        segs.len() - 1
    }

    /// Extends a segment downwards by one batch. Returns false at the bottom.
    fn extend(&mut self, ci: usize, si: usize) -> bool {
        let seg = &self.segs[ci][si];
        if seg.bottom {
            return false;
        }
        let Some(last) = seg.posts.last().map(Post::key) else {
            return false;
        };
        let more = self.fetch(ci, Some(last));
        let seg = &mut self.segs[ci][si];
        if more.is_empty() {
            seg.bottom = true;
            return false;
        }
        seg.append(more);
        true
    }

    /// Up to `n` posts of channel `ci` strictly older than `before`, newest
    /// first, stopping at the first post published before `min_published`.
    pub(crate) fn below(
        &mut self,
        ci: usize,
        before: Option<Key>,
        n: usize,
        min_published: i64,
    ) -> Vec<Post> {
        let mut out = Vec::new();
        if n == 0 {
            return out;
        }
        let si = self.segment_for(ci, before);
        let mut i = self.segs[ci][si].start_index(before);
        loop {
            let seg = &self.segs[ci][si];
            while let Some(p) = seg.posts.get(i) {
                if p.published < min_published || out.len() >= n {
                    return out;
                }
                out.push(*p);
                i += 1;
            }
            if out.len() >= n || !self.extend(ci, si) {
                return out;
            }
        }
    }

    /// Publication time of the channel's newest post.
    pub(crate) fn newest(&mut self, ci: usize) -> Option<i64> {
        self.next(ci, None).map(|p| p.published)
    }

    /// The channel's next post strictly older than `before`.
    pub(crate) fn next(&mut self, ci: usize, before: Option<Key>) -> Option<Post> {
        self.below(ci, before, 1, i64::MIN).into_iter().next()
    }

    /// Distance (seconds) from `t` to the `k`-th nearest post of channel
    /// `ci` on either side (a post at `t` itself is at distance 0), looking
    /// no further than `reach`; `None` if fewer than `k` posts are that
    /// close. The posts are read from a segment starting `top_reach ≥
    /// reach` above `t`, so that probes with the same `top_reach` share it.
    pub(crate) fn kth_distance(
        &mut self,
        ci: usize,
        t: i64,
        k: usize,
        reach: i64,
        top_reach: i64,
    ) -> Option<i64> {
        if k == 0 {
            return Some(0);
        }
        let top = t.saturating_add(top_reach.max(reach));
        let lo = t.saturating_sub(reach);
        let si = self.segment_for(ci, Some((top, i64::MIN)));
        loop {
            let seg = &self.segs[ci][si];
            let mid = seg.posts.partition_point(|p| p.published > t);
            if seg.bottom
                || seg.posts.len() - mid >= k
                || seg.posts.last().is_some_and(|p| p.published < lo)
            {
                break;
            }
            if !self.extend(ci, si) {
                break;
            }
        }
        let seg = &self.segs[ci][si];
        let mid = seg.posts.partition_point(|p| p.published > t);
        // Newer side nearest first (walking up from `mid`), older side
        // nearest first (walking down from `mid`); merge the two.
        let mut newer = seg.posts[..mid]
            .iter()
            .rev()
            .map(|p| p.published.saturating_sub(t));
        let mut older = seg.posts[mid..]
            .iter()
            .map(|p| t.saturating_sub(p.published));
        let (mut a, mut b) = (newer.next(), older.next());
        let mut found = 0;
        loop {
            let d = match (a, b) {
                (Some(x), Some(y)) if x <= y => {
                    a = newer.next();
                    x
                }
                (_, Some(y)) => {
                    b = older.next();
                    y
                }
                (Some(x), None) => {
                    a = newer.next();
                    x
                }
                (None, None) => return None,
            };
            if d > reach {
                return None;
            }
            found += 1;
            if found == k {
                return Some(d);
            }
        }
    }

    /// Triangular-kernel mass of channel `ci` around instant `t`: every post
    /// published within `half` seconds of `t` counts `1 - |Δt| / half`.
    /// Computed with prefix sums, so it costs two binary searches once the
    /// range is loaded. Reads from a segment starting `top_reach ≥ half`
    /// above `t` (see [`Cache::kth_distance`]).
    pub(crate) fn mass(&mut self, ci: usize, t: i64, half: i64, top_reach: i64) -> f64 {
        if half <= 0 {
            return 0.0;
        }
        let top = t.saturating_add(half);
        let lo = t.saturating_sub(half);
        let before = Some((t.saturating_add(top_reach.max(half)), i64::MIN));
        let si = self.segment_for(ci, before);
        loop {
            let seg = &self.segs[ci][si];
            if seg.bottom || seg.posts.last().is_some_and(|p| p.published <= lo) {
                break;
            }
            if !self.extend(ci, si) {
                break;
            }
        }
        let seg = &self.segs[ci][si];
        let a = seg.posts.partition_point(|p| p.published >= top);
        let mid = seg.posts.partition_point(|p| p.published > t);
        let b = seg.posts.partition_point(|p| p.published > lo);
        let (mid, b) = (mid.max(a), b.max(mid.max(a)));
        let t = i128::from(t);
        let h = half as f64;
        let n1 = (mid - a) as i128;
        let s1 = seg.prefix[mid] - seg.prefix[a];
        let n2 = (b - mid) as i128;
        let s2 = seg.prefix[b] - seg.prefix[mid];
        // newer side: Σ 1 - (ti - t)/h ; older side: Σ 1 - (t - ti)/h
        let newer = n1 as f64 - (s1 - n1 * t) as f64 / h;
        let older = n2 as f64 - (n2 * t - s2) as f64 / h;
        (newer + older).max(0.0)
    }
}
