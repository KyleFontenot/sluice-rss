//! What Feed composition reads: each channel's entries, newest first, as
//! small `(id, published, score, engagement)` rows.

use sluice_core::time;

use crate::{Result, Store};

/// One entry as the Feed composer sees it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StreamPost {
    pub id: i64,
    /// Publication time, unix seconds.
    pub published: i64,
    /// Rule boosts and demotions (`entries.score`).
    pub score: i64,
    /// Raw engagement from the source, if any.
    pub engagement: Option<f64>,
    /// `entries.prominence` (0–3).
    pub prominence: i64,
}

/// Which of a channel's entries a Feed shows.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct StreamFilter {
    /// `Some(c)`: leave out entries the AI judged an ad or low value with
    /// confidence ≥ `c` (AI triage `hide` within this Feed).
    pub hide_confidence: Option<f64>,
    /// The channel is in digest mode: its posts give way to its digests.
    pub digest: Option<DigestHide>,
}

/// How a channel in digest mode hides its posts: those first seen at or
/// after `from` (unix seconds) that are in a digest, and, unless
/// `show_pending` (fallback after a failed digest), those still waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DigestHide {
    pub from: i64,
    pub show_pending: bool,
}

impl StreamFilter {
    /// The `created_at` from which posts may be hidden (far future: none)
    /// and whether waiting posts are shown.
    fn digest_binds(&self) -> (String, i64) {
        match self.digest {
            Some(d) => (secs_string(d.from), i64::from(d.show_pending)),
            None => ("9999".to_owned(), 1),
        }
    }
}

// Removed entries (filtered, duplicates, pruned) are never shown.
macro_rules! posts_sql {
    ($hide:literal, $range:literal, $limit:literal) => {
        concat!(
            "SELECT id, published_at, score, engagement, prominence FROM entries
             WHERE channel_id = ? AND status != 'removed' AND published_at IS NOT NULL
               AND NOT (digest_meta IS NULL AND created_at >= ?
                        AND (in_digest IS NOT NULL OR ? = 0))",
            $hide,
            $range,
            " ORDER BY published_at DESC, id DESC",
            $limit
        )
    };
}

const NO_HIDE_SQL: &str = posts_sql!("", "", " LIMIT ?");
const HIDE_SQL: &str = posts_sql!(
    " AND NOT (ai_verdict IS NOT NULL AND ai_verdict != 'keep' AND COALESCE(ai_confidence, 0) >= ?)",
    "",
    " LIMIT ?"
);
const NO_HIDE_BEFORE_SQL: &str = posts_sql!("", " AND published_at < ?", " LIMIT ?");
const HIDE_BEFORE_SQL: &str = posts_sql!(
    " AND NOT (ai_verdict IS NOT NULL AND ai_verdict != 'keep' AND COALESCE(ai_confidence, 0) >= ?)",
    " AND published_at < ?",
    " LIMIT ?"
);
const NO_HIDE_SECOND_SQL: &str = posts_sql!("", " AND published_at >= ? AND published_at < ?", "");
const HIDE_SECOND_SQL: &str = posts_sql!(
    " AND NOT (ai_verdict IS NOT NULL AND ai_verdict != 'keep' AND COALESCE(ai_confidence, 0) >= ?)",
    " AND published_at >= ? AND published_at < ?",
    ""
);

type Row = (i64, String, i64, Option<f64>, i64);

fn secs_string(secs: i64) -> String {
    chrono::DateTime::from_timestamp(secs, 0).map_or_else(
        || {
            if secs < 0 {
                "0000".to_owned()
            } else {
                "9999".to_owned()
            }
        },
        time::format,
    )
}

fn convert(rows: Vec<Row>) -> Vec<StreamPost> {
    rows.into_iter()
        .filter_map(|(id, published, score, engagement, prominence)| {
            Some(StreamPost {
                id,
                published: time::parse(&published)?.timestamp(),
                score,
                engagement,
                prominence,
            })
        })
        .collect()
}

impl Store {
    /// A channel's entries with key `(published, id)` strictly below
    /// `before` (all when `None`), newest first by that key. Returns at
    /// least the `limit` newest such entries when there are that many
    /// (possibly a few more: entries sharing the last second all come
    /// together), so consecutive calls never skip one.
    ///
    /// Stored times have milliseconds while the key has seconds, so SQL
    /// order and key order can differ within one second; the rows of the
    /// oldest second in a full batch are therefore completed with a second
    /// query, and everything is sorted by key here.
    pub async fn channel_posts(
        &self,
        channel_id: i64,
        before: Option<(i64, i64)>,
        limit: usize,
        filter: StreamFilter,
    ) -> Result<Vec<StreamPost>> {
        let limit = limit.max(1);
        let n = i64::try_from(limit).unwrap_or(i64::MAX);
        // Everything in the second of `before` or older.
        let mut upper = before.map(|(secs, _)| secs_string(secs.saturating_add(1)));
        loop {
            let sql = match (filter.hide_confidence.is_some(), upper.is_some()) {
                (false, false) => NO_HIDE_SQL,
                (true, false) => HIDE_SQL,
                (false, true) => NO_HIDE_BEFORE_SQL,
                (true, true) => HIDE_BEFORE_SQL,
            };
            let (from, show) = filter.digest_binds();
            let mut q = sqlx::query_as::<_, Row>(sql)
                .bind(channel_id)
                .bind(from)
                .bind(show);
            if let Some(c) = filter.hide_confidence {
                q = q.bind(c);
            }
            if let Some(u) = &upper {
                q = q.bind(u.clone());
            }
            let rows = q.bind(n).fetch_all(&self.pool).await?;
            let full = rows.len() >= limit;
            let mut posts = convert(rows);
            let oldest = posts.iter().map(|p| p.published).min();
            if full && let Some(oldest) = oldest {
                // Complete the oldest second: some of its rows may be missing.
                let mut q = sqlx::query_as::<_, Row>(if filter.hide_confidence.is_some() {
                    HIDE_SECOND_SQL
                } else {
                    NO_HIDE_SECOND_SQL
                })
                .bind(channel_id)
                .bind(filter.digest_binds().0)
                .bind(filter.digest_binds().1);
                if let Some(c) = filter.hide_confidence {
                    q = q.bind(c);
                }
                let more = q
                    .bind(secs_string(oldest))
                    .bind(secs_string(oldest.saturating_add(1)))
                    .fetch_all(&self.pool)
                    .await?;
                posts.retain(|p| p.published != oldest);
                posts.extend(convert(more));
            }
            if let Some(b) = before {
                posts.retain(|p| (p.published, p.id) < b);
            }
            match oldest {
                // Everything fetched was at or above `before` (same second):
                // look further down.
                Some(oldest) if full && posts.is_empty() => {
                    upper = Some(secs_string(oldest));
                }
                _ => {
                    posts.sort_unstable_by_key(|p| std::cmp::Reverse((p.published, p.id)));
                    posts.dedup_by_key(|p| p.id);
                    return Ok(posts);
                }
            }
        }
    }

    /// A channel's entries published at or after `since` (stored format),
    /// newest first by `(published, id)`.
    pub async fn channel_posts_since(
        &self,
        channel_id: i64,
        since: &str,
        filter: StreamFilter,
    ) -> Result<Vec<StreamPost>> {
        let far_future = "9999-12-31T23:59:59.999Z";
        let mut q = sqlx::query_as::<_, Row>(if filter.hide_confidence.is_some() {
            HIDE_SECOND_SQL
        } else {
            NO_HIDE_SECOND_SQL
        })
        .bind(channel_id)
        .bind(filter.digest_binds().0)
        .bind(filter.digest_binds().1);
        if let Some(c) = filter.hide_confidence {
            q = q.bind(c);
        }
        let rows = q.bind(since).bind(far_future).fetch_all(&self.pool).await?;
        let mut posts = convert(rows);
        posts.sort_unstable_by_key(|p| std::cmp::Reverse((p.published, p.id)));
        Ok(posts)
    }

    /// Since when Sluice has a channel's posts (unix seconds): the earlier
    /// of when the channel was added and its oldest entry (whatever its
    /// status: a filtered or pruned entry still shows the channel was
    /// covered then). `None` for an unknown channel.
    pub async fn channel_covered_since(&self, channel_id: i64) -> Result<Option<i64>> {
        let row: Option<(String, Option<String>)> = sqlx::query_as(
            "SELECT created_at,
                    (SELECT min(published_at) FROM entries WHERE channel_id = channels.id)
             FROM channels WHERE id = ?",
        )
        .bind(channel_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.and_then(|(created, oldest)| {
            let created = time::parse(&created).map(|t| t.timestamp());
            let oldest = oldest
                .as_deref()
                .and_then(time::parse)
                .map(|t| t.timestamp());
            match (created, oldest) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            }
        }))
    }
}
