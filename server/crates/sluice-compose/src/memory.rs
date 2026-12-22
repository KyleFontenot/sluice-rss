//! An in-memory [`PostSource`], used by tests, the simulator, and callers
//! that already hold a Feed's posts in memory.

use std::collections::BTreeMap;

use crate::{Key, Post, PostSource};

/// Posts held in memory, keyed by channel.
#[derive(Clone, Debug, Default)]
pub struct MemorySource {
    channels: BTreeMap<i64, Vec<Post>>,
    calls: usize,
}

impl MemorySource {
    /// Builds a source from `(channel_id, post)` pairs in any order.
    pub fn new(posts: impl IntoIterator<Item = (i64, Post)>) -> Self {
        let mut channels: BTreeMap<i64, Vec<Post>> = BTreeMap::new();
        for (ch, p) in posts {
            channels.entry(ch).or_default().push(p);
        }
        for v in channels.values_mut() {
            v.sort_by_key(|p| std::cmp::Reverse(p.key()));
        }
        Self { channels, calls: 0 }
    }

    /// Number of [`PostSource::posts`] calls served so far.
    pub fn calls(&self) -> usize {
        self.calls
    }

    /// All posts of a channel, newest first.
    pub fn channel(&self, channel: i64) -> &[Post] {
        self.channels.get(&channel).map_or(&[], Vec::as_slice)
    }
}

impl PostSource for MemorySource {
    fn posts(&mut self, channel: i64, before: Option<Key>, limit: usize) -> Vec<Post> {
        self.calls += 1;
        let Some(v) = self.channels.get(&channel) else {
            return Vec::new();
        };
        let start = before.map_or(0, |b| v.partition_point(|p| p.key() >= b));
        v[start..].iter().take(limit).copied().collect()
    }
}
