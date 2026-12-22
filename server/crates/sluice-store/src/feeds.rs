use std::collections::HashMap;

use sluice_core::time;

use crate::{Feed, Result, Store, StoreError};

macro_rules! columns {
    () => {
        "id, user_id, category_id, feed_url, site_url, title, etag, last_modified, \
     last_checked_at, next_check_at, error_count, last_error, created_at, disabled, \
     full_text, scraper_selector, kind, ai_triage, icon_id, icon_checked_at"
    };
}

/// Fields a user may change on a feed. `None` leaves a field as it is; for
/// `category_id`, `Some(None)` removes the category.
#[derive(Debug, Default, Clone)]
pub struct FeedUpdate {
    pub title: Option<String>,
    pub feed_url: Option<String>,
    pub site_url: Option<String>,
    pub category_id: Option<Option<i64>>,
    pub disabled: Option<bool>,
    pub full_text: Option<bool>,
    /// `Some(None)` clears the selector.
    pub scraper_selector: Option<Option<String>>,
    /// `Some(None)` follows the user's setting again.
    pub ai_triage: Option<Option<String>>,
}

/// Per-feed entry counts.
#[derive(Debug, Default, Clone)]
pub struct UnreadCounts {
    pub unread: HashMap<i64, i64>,
    pub read: HashMap<i64, i64>,
}

impl Store {
    pub async fn feeds(&self, user_id: i64) -> Result<Vec<Feed>> {
        Ok(sqlx::query_as::<_, Feed>(concat!(
            "SELECT ",
            columns!(),
            " FROM feeds WHERE user_id = ? ORDER BY COALESCE(title, feed_url) COLLATE NOCASE"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn feeds_in_category(&self, user_id: i64, category_id: i64) -> Result<Vec<Feed>> {
        Ok(sqlx::query_as::<_, Feed>(concat!(
            "SELECT ",
            columns!(),
            " FROM feeds WHERE user_id = ? AND category_id = ?
             ORDER BY COALESCE(title, feed_url) COLLATE NOCASE"
        ))
        .bind(user_id)
        .bind(category_id)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn feed(&self, user_id: i64, id: i64) -> Result<Feed> {
        sqlx::query_as::<_, Feed>(concat!(
            "SELECT ",
            columns!(),
            " FROM feeds WHERE id = ? AND user_id = ?"
        ))
        .bind(id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StoreError::NotFound)
    }

    pub async fn feed_by_url(&self, user_id: i64, feed_url: &str) -> Result<Option<Feed>> {
        Ok(sqlx::query_as::<_, Feed>(concat!(
            "SELECT ",
            columns!(),
            " FROM feeds WHERE user_id = ? AND feed_url = ?"
        ))
        .bind(user_id)
        .bind(feed_url)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Every feed of every user, for maintenance jobs.
    pub async fn all_feeds(&self) -> Result<Vec<Feed>> {
        Ok(
            sqlx::query_as::<_, Feed>(concat!("SELECT ", columns!(), " FROM feeds ORDER BY id"))
                .fetch_all(&self.pool)
                .await?,
        )
    }

    /// Feed by id regardless of owner, for the background fetcher.
    pub async fn feed_any_user(&self, id: i64) -> Result<Feed> {
        sqlx::query_as::<_, Feed>(concat!("SELECT ", columns!(), " FROM feeds WHERE id = ?"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StoreError::NotFound)
    }

    pub async fn create_feed(
        &self,
        user_id: i64,
        feed_url: &str,
        title: Option<&str>,
        site_url: Option<&str>,
        category_id: Option<i64>,
    ) -> Result<Feed> {
        let category_id = match category_id {
            Some(id) => self.category(user_id, id).await?.id,
            None => self.default_category(user_id).await?.id,
        };
        sqlx::query_as::<_, Feed>(concat!("INSERT INTO feeds (user_id, feed_url, title, site_url, category_id) VALUES (?, ?, ?, ?, ?)
             RETURNING ", columns!(), ""))
        .bind(user_id)
        .bind(feed_url)
        .bind(title)
        .bind(site_url)
        .bind(category_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| StoreError::unique(e, "already subscribed to this feed"))
    }

    pub async fn update_feed(&self, user_id: i64, id: i64, update: FeedUpdate) -> Result<Feed> {
        let feed = self.feed(user_id, id).await?;
        let category_id = match update.category_id {
            Some(Some(cat)) => {
                self.category(user_id, cat).await?;
                Some(cat)
            }
            Some(None) => Some(self.default_category(user_id).await?.id),
            None => feed.category_id,
        };
        sqlx::query_as::<_, Feed>(concat!(
            "UPDATE feeds SET title = ?, feed_url = ?, site_url = ?, category_id = ?, disabled = ?,
                 full_text = ?, scraper_selector = ?, ai_triage = ?
             WHERE id = ? AND user_id = ? RETURNING ",
            columns!(),
            ""
        ))
        .bind(update.title.or(feed.title))
        .bind(update.feed_url.unwrap_or(feed.feed_url))
        .bind(update.site_url.or(feed.site_url))
        .bind(category_id)
        .bind(update.disabled.unwrap_or(feed.disabled))
        .bind(update.full_text.unwrap_or(feed.full_text))
        .bind(
            update
                .scraper_selector
                .unwrap_or(feed.scraper_selector)
                .filter(|s| !s.trim().is_empty()),
        )
        .bind(update.ai_triage.unwrap_or(feed.ai_triage))
        .bind(id)
        .bind(user_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| StoreError::unique(e, "already subscribed to this feed"))
    }

    pub async fn delete_feed(&self, user_id: i64, id: i64) -> Result<()> {
        let done = sqlx::query("DELETE FROM feeds WHERE id = ? AND user_id = ?")
            .bind(id)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        if done.rows_affected() == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    /// Feeds due for a check, across all users, most overdue first.
    pub async fn due_feeds(&self, limit: i64) -> Result<Vec<Feed>> {
        Ok(sqlx::query_as::<_, Feed>(concat!(
            "SELECT ",
            columns!(),
            " FROM feeds
             WHERE disabled = 0 AND kind = 'feed' AND (next_check_at IS NULL OR next_check_at <= ?)
             ORDER BY next_check_at IS NOT NULL, next_check_at LIMIT ?"
        ))
        .bind(time::now_string())
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Makes feeds due now: one feed, or all of a user's feeds.
    pub async fn schedule_now(&self, user_id: i64, feed_id: Option<i64>) -> Result<u64> {
        let now = time::now_string();
        let done = match feed_id {
            Some(id) => {
                sqlx::query("UPDATE feeds SET next_check_at = ? WHERE id = ? AND user_id = ?")
                    .bind(now)
                    .bind(id)
                    .bind(user_id)
                    .execute(&self.pool)
                    .await?
            }
            None => {
                sqlx::query("UPDATE feeds SET next_check_at = ? WHERE user_id = ? AND disabled = 0 AND kind = 'feed'")
                    .bind(now)
                    .bind(user_id)
                    .execute(&self.pool)
                    .await?
            }
        };
        Ok(done.rows_affected())
    }

    /// Records a successful check (new content or 304 Not Modified).
    pub async fn record_fetch_ok(
        &self,
        feed_id: i64,
        etag: Option<&str>,
        last_modified: Option<&str>,
        site_url: Option<&str>,
        title: Option<&str>,
        next_check_at: &str,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE feeds SET etag = ?, last_modified = ?, last_checked_at = ?, next_check_at = ?,
                 error_count = 0, last_error = NULL,
                 site_url = COALESCE(site_url, ?), title = COALESCE(title, ?)
             WHERE id = ?",
        )
        .bind(etag)
        .bind(last_modified)
        .bind(time::now_string())
        .bind(next_check_at)
        .bind(site_url)
        .bind(title)
        .bind(feed_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn record_fetch_error(
        &self,
        feed_id: i64,
        message: &str,
        next_check_at: &str,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE feeds SET last_checked_at = ?, next_check_at = ?,
                 error_count = error_count + 1, last_error = ?
             WHERE id = ?",
        )
        .bind(time::now_string())
        .bind(next_check_at)
        .bind(message)
        .bind(feed_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Unread count and newest unread arrival time per feed.
    pub async fn unread_stats(&self, user_id: i64) -> Result<Vec<(i64, i64, String)>> {
        Ok(sqlx::query_as(
            "SELECT feed_id, count(*), max(created_at) FROM entries
             WHERE user_id = ? AND status = 'unread' GROUP BY feed_id",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Starred entries per feed.
    pub async fn starred_counts(&self, user_id: i64) -> Result<HashMap<i64, i64>> {
        let rows: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT feed_id, count(*) FROM entries WHERE user_id = ? AND starred = 1 GROUP BY feed_id",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    pub async fn entry_counts(&self, user_id: i64) -> Result<UnreadCounts> {
        let rows: Vec<(i64, String, i64)> = sqlx::query_as(
            "SELECT feed_id, status, count(*) FROM entries
             WHERE user_id = ? AND status IN ('unread', 'read') GROUP BY feed_id, status",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        let mut counts = UnreadCounts::default();
        for (feed_id, status, n) in rows {
            match status.as_str() {
                "unread" => counts.unread.insert(feed_id, n),
                _ => counts.read.insert(feed_id, n),
            };
        }
        Ok(counts)
    }
}
