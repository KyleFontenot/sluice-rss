//! Retention policies, pruning, and upkeep of the change log.

use chrono::Duration;
use sluice_core::time;

use crate::{Feed, Result, Retention, Store, StoreError};

/// Where a retention policy applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetentionScope {
    User,
    Category(i64),
    Feed(i64),
}

impl RetentionScope {
    fn key(self, user_id: i64) -> (&'static str, i64) {
        match self {
            Self::User => ("user", user_id),
            Self::Category(id) => ("category", id),
            Self::Feed(id) => ("feed", id),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PruneReport {
    /// Entries moved out of view (status removed).
    pub removed: u64,
    /// Bodies cleared, leaving a stub.
    pub cleared: u64,
}

impl std::ops::AddAssign for PruneReport {
    fn add_assign(&mut self, other: Self) {
        self.removed += other.removed;
        self.cleared += other.cleared;
    }
}

/// Days for which tombstones stay in the change log. A client whose sync
/// cursor is older must start over.
const TOMBSTONE_DAYS: i64 = 30;
const TOMBSTONE_FLOOR_KEY: &str = "tombstones_pruned_through";

fn days_ago(days: i64) -> String {
    time::format(time::now() - Duration::days(days))
}

impl Store {
    /// The policy stored at exactly `scope` (unset fields are `None`).
    pub async fn retention(&self, user_id: i64, scope: RetentionScope) -> Result<Retention> {
        let (kind, id) = scope.key(user_id);
        Ok(sqlx::query_as::<_, Retention>(
            "SELECT keep_read_days, expire_unread_days, keep_last, stale_after_days
             FROM retention WHERE user_id = ? AND scope = ? AND scope_id = ?",
        )
        .bind(user_id)
        .bind(kind)
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .unwrap_or_default())
    }

    /// Replaces the policy at `scope`. Category and feed must be the user's.
    pub async fn set_retention(
        &self,
        user_id: i64,
        scope: RetentionScope,
        policy: Retention,
    ) -> Result<()> {
        match scope {
            RetentionScope::User => {}
            RetentionScope::Category(id) => {
                self.category(user_id, id).await?;
            }
            RetentionScope::Feed(id) => {
                self.feed(user_id, id).await?;
            }
        }
        for v in [
            policy.keep_read_days,
            policy.expire_unread_days,
            policy.keep_last,
            policy.stale_after_days,
        ]
        .into_iter()
        .flatten()
        {
            if v < 0 {
                return Err(StoreError::Conflict(
                    "retention values can't be negative".into(),
                ));
            }
        }
        let (kind, id) = scope.key(user_id);
        sqlx::query(
            "INSERT INTO retention (user_id, scope, scope_id, keep_read_days, expire_unread_days,
                                    keep_last, stale_after_days)
             VALUES (?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (scope, scope_id) DO UPDATE SET
                keep_read_days = excluded.keep_read_days,
                expire_unread_days = excluded.expire_unread_days,
                keep_last = excluded.keep_last,
                stale_after_days = excluded.stale_after_days",
        )
        .bind(user_id)
        .bind(kind)
        .bind(id)
        .bind(policy.keep_read_days)
        .bind(policy.expire_unread_days)
        .bind(policy.keep_last)
        .bind(policy.stale_after_days)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The policy in force for a feed: feed, then category, then user, then
    /// the built-in defaults, field by field.
    pub async fn effective_retention(&self, feed: &Feed) -> Result<Retention> {
        let mut policy = self
            .retention(feed.user_id, RetentionScope::Feed(feed.id))
            .await?;
        if let Some(cat) = feed.category_id {
            policy = policy.or(self
                .retention(feed.user_id, RetentionScope::Category(cat))
                .await?);
        }
        Ok(policy
            .or(self.retention(feed.user_id, RetentionScope::User).await?)
            .or(Retention::DEFAULT))
    }

    /// Applies `policy` to one feed. Starred and saved entries are never touched. Removed
    /// entries keep a stub (guid, url, title) so they are never delivered again.
    pub async fn prune_feed(&self, feed_id: i64, policy: Retention) -> Result<PruneReport> {
        let mut report = PruneReport::default();
        let now = time::now_string();
        let remove = "UPDATE entries SET status = 'removed', content = '', feed_content = NULL,
                          pruned_at = ?, changed_at = ?
                      WHERE feed_id = ? AND starred = 0 AND saved_at IS NULL AND status = ? AND created_at < ?";
        for (status, days) in [
            ("read", Retention::days(policy.keep_read_days)),
            ("unread", Retention::days(policy.expire_unread_days)),
        ] {
            if let Some(days) = days {
                report.removed += sqlx::query(remove)
                    .bind(&now)
                    .bind(&now)
                    .bind(feed_id)
                    .bind(status)
                    .bind(days_ago(days))
                    .execute(&self.pool)
                    .await?
                    .rows_affected();
            }
        }
        if let Some(keep) = Retention::days(policy.keep_last) {
            report.removed += sqlx::query(
                "UPDATE entries SET status = 'removed', content = '', feed_content = NULL,
                        pruned_at = ?, changed_at = ?
                 WHERE id IN (SELECT id FROM entries
                              WHERE feed_id = ? AND starred = 0 AND saved_at IS NULL AND status != 'removed'
                              ORDER BY COALESCE(published_at, created_at) DESC, id DESC
                              LIMIT -1 OFFSET ?)",
            )
            .bind(&now)
            .bind(&now)
            .bind(feed_id)
            .bind(keep)
            .execute(&self.pool)
            .await?
            .rows_affected();
        }
        // Filtered and user-removed entries keep their body as long as read ones do.
        if let Some(days) = Retention::days(policy.keep_read_days) {
            report.cleared += sqlx::query(
                "UPDATE entries SET content = '', feed_content = NULL, pruned_at = ?
                 WHERE feed_id = ? AND starred = 0 AND saved_at IS NULL AND status = 'removed' AND pruned_at IS NULL
                   AND created_at < ?",
            )
            .bind(&now)
            .bind(feed_id)
            .bind(days_ago(days))
            .execute(&self.pool)
            .await?
            .rows_affected();
        }
        Ok(report)
    }

    /// Keeps the change log small: only the latest change per object stays,
    /// and tombstones older than 30 days go. Returns rows deleted.
    pub async fn compact_changes(&self) -> Result<u64> {
        let mut tx = self.pool.begin().await?;
        let superseded = sqlx::query(
            "DELETE FROM changes WHERE seq NOT IN
                (SELECT max(seq) FROM changes GROUP BY user_id, object_type, object_id)",
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let cutoff = days_ago(TOMBSTONE_DAYS);
        let (floor,): (Option<i64>,) =
            sqlx::query_as("SELECT max(seq) FROM changes WHERE op = 'delete' AND at < ?")
                .bind(&cutoff)
                .fetch_one(&mut *tx)
                .await?;
        let mut tombstones = 0;
        if let Some(floor) = floor {
            tombstones = sqlx::query("DELETE FROM changes WHERE op = 'delete' AND seq <= ?")
                .bind(floor)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            sqlx::query(
                "INSERT INTO meta (key, value) VALUES (?, ?)
                 ON CONFLICT (key) DO UPDATE SET value = max(CAST(value AS INTEGER), excluded.value)",
            )
            .bind(TOMBSTONE_FLOOR_KEY)
            .bind(floor)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(superseded + tombstones)
    }

    /// Sync cursors at or below this may have missed deletions.
    pub async fn tombstone_floor(&self) -> Result<i64> {
        let row: Option<(String,)> = sqlx::query_as("SELECT value FROM meta WHERE key = ?")
            .bind(TOMBSTONE_FLOOR_KEY)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.and_then(|(v,)| v.parse().ok()).unwrap_or(0))
    }

    /// Lets SQLite refresh its query planner statistics.
    pub async fn optimize(&self) -> Result<()> {
        sqlx::query("PRAGMA optimize").execute(&self.pool).await?;
        Ok(())
    }
}
