//! YouTube videos: what Sluice learned about an entry's video (kind,
//! duration), and Shorts in the Filtered bin of channels that hide them.

use sluice_core::time;
use sqlx::{QueryBuilder, Sqlite};

use crate::{Result, Store};

/// The Filtered-bin reason of a Short hidden by its channel's settings.
pub const SHORT_REASON: &str = "short";

/// An entry whose video is to be looked up.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct VideoCandidate {
    pub id: i64,
    pub user_id: i64,
    pub channel_id: i64,
    pub url: String,
    /// What an earlier lookup found (`live`, `upcoming` are looked at again).
    pub video_kind: Option<String>,
}

/// Which entries of a channel [`Store::filter_shorts`] looks at.
#[derive(Debug, Clone, Copy)]
pub enum ShortsScope<'a> {
    /// Every Short (the channel's setting was just turned off).
    All,
    /// Entries not looked up yet: just stored. A Short the user took out of
    /// the Filtered bin has been looked up, and stays out.
    New,
    /// These entries (just looked up).
    Ids(&'a [i64]),
}

/// Addresses that may be YouTube videos (`LIKE` patterns).
const YOUTUBE_URLS: [&str; 5] = [
    "https://www.youtube.com/%",
    "https://youtube.com/%",
    "https://m.youtube.com/%",
    "https://youtu.be/%",
    "http://%youtu%",
];

impl Store {
    /// Entries to look up: links to YouTube created after `since` that were
    /// never looked at (fewer than `max_attempts` failures), then streams and
    /// premieres last looked at before `recheck_before`. Newest first.
    pub async fn video_backlog(
        &self,
        since: &str,
        max_attempts: i64,
        recheck_before: &str,
        limit: i64,
    ) -> Result<Vec<VideoCandidate>> {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "SELECT id, user_id, channel_id, url, video_kind FROM entries
              WHERE video_checked_at IS NULL AND pruned_at IS NULL AND created_at > ",
        );
        qb.push_bind(since)
            .push(" AND video_attempts < ")
            .push_bind(max_attempts)
            .push(" AND (");
        for (i, pattern) in YOUTUBE_URLS.iter().enumerate() {
            if i > 0 {
                qb.push(" OR ");
            }
            qb.push("url LIKE ").push_bind(*pattern);
        }
        qb.push(") ORDER BY created_at DESC, id DESC LIMIT ")
            .push_bind(limit);
        let mut found: Vec<VideoCandidate> = qb.build_query_as().fetch_all(&self.pool).await?;
        let room = limit - i64::try_from(found.len()).unwrap_or(limit);
        if room > 0 {
            let live: Vec<VideoCandidate> = sqlx::query_as(
                "SELECT id, user_id, channel_id, url, video_kind FROM entries
                  WHERE video_kind IN ('live', 'upcoming') AND video_checked_at < ?
                    AND pruned_at IS NULL AND created_at > ?
                  ORDER BY video_checked_at LIMIT ?",
            )
            .bind(recheck_before)
            .bind(since)
            .bind(room)
            .fetch_all(&self.pool)
            .await?;
            found.extend(live);
        }
        Ok(found)
    }

    /// Stores what a lookup found. `kind` is `None` for a link that turned
    /// out not to be a video.
    pub async fn set_video_info(
        &self,
        id: i64,
        kind: Option<&str>,
        duration_seconds: Option<i64>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE entries SET video_kind = ?, duration_seconds = ?, video_checked_at = ?
              WHERE id = ?",
        )
        .bind(kind)
        .bind(duration_seconds)
        .bind(time::now_string())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Counts a failed lookup (the page could not be fetched or read).
    pub async fn count_video_attempt(&self, id: i64) -> Result<()> {
        sqlx::query("UPDATE entries SET video_attempts = video_attempts + 1 WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Moves a channel's Shorts to the Filtered bin (reason
    /// [`SHORT_REASON`]). Entries already filtered or removed are left
    /// alone. Returns how many moved.
    pub async fn filter_shorts(&self, channel_id: i64, scope: ShortsScope<'_>) -> Result<u64> {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "UPDATE entries SET status = 'removed', filtered_reason = ",
        );
        qb.push_bind(SHORT_REASON)
            .push(", changed_at = ")
            .push_bind(time::now_string())
            .push(" WHERE channel_id = ")
            .push_bind(channel_id)
            .push(
                " AND filtered_reason IS NULL AND status != 'removed' AND pruned_at IS NULL
                  AND (video_kind = 'short' OR url LIKE '%youtube.com/shorts/%')",
            );
        match scope {
            ShortsScope::All => {}
            ShortsScope::New => {
                qb.push(" AND video_checked_at IS NULL AND video_attempts = 0");
            }
            ShortsScope::Ids(ids) => {
                if ids.is_empty() {
                    return Ok(0);
                }
                qb.push(" AND id IN (");
                let mut sep = qb.separated(", ");
                for id in ids {
                    sep.push_bind(*id);
                }
                qb.push(")");
            }
        }
        Ok(qb.build().execute(&self.pool).await?.rows_affected())
    }

    /// Brings a channel's Shorts back from the Filtered bin, as unread.
    /// Returns how many came back.
    pub async fn restore_shorts(&self, channel_id: i64) -> Result<u64> {
        let done = sqlx::query(
            "UPDATE entries SET status = 'unread', filtered_reason = NULL, changed_at = ?
              WHERE channel_id = ? AND filtered_reason = ? AND pruned_at IS NULL",
        )
        .bind(time::now_string())
        .bind(channel_id)
        .bind(SHORT_REASON)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected())
    }
}
