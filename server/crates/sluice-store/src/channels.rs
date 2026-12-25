//! Channels: the input streams Sluice polls.

use std::collections::HashMap;

use sluice_core::time;

use crate::{Channel, REGULAR_KIND, Result, Store, StoreError};

macro_rules! columns {
    () => {
        "id, user_id, home_feed_id, feed_url, site_url, title, etag, last_modified, \
     last_checked_at, next_check_at, error_count, last_error, created_at, disabled, \
     full_text, scraper_selector, kind, ai_triage, icon_id, icon_checked_at, channel_type, \
     config, fetch_state, lookup_keys"
    };
}

/// Fields a user may change on a channel. `None` leaves a field as it is.
/// Which Feeds a channel is in is changed through memberships.
#[derive(Debug, Default, Clone)]
pub struct ChannelUpdate {
    pub title: Option<String>,
    pub feed_url: Option<String>,
    pub site_url: Option<String>,
    pub disabled: Option<bool>,
    pub full_text: Option<bool>,
    /// `Some(None)` clears the selector.
    pub scraper_selector: Option<Option<String>>,
    /// `Some(None)` follows the user's setting again.
    pub ai_triage: Option<Option<String>>,
}

/// Entry counts per channel.
#[derive(Debug, Default, Clone)]
pub struct UnreadCounts {
    pub unread: HashMap<i64, i64>,
    pub read: HashMap<i64, i64>,
}

impl Store {
    pub async fn channels(&self, user_id: i64) -> Result<Vec<Channel>> {
        Ok(sqlx::query_as::<_, Channel>(concat!(
            "SELECT ",
            columns!(),
            " FROM channels WHERE user_id = ? ORDER BY COALESCE(title, feed_url) COLLATE NOCASE, id"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// The channels in a Feed, in their order there.
    pub async fn channels_in_feed(&self, user_id: i64, feed_id: i64) -> Result<Vec<Channel>> {
        Ok(sqlx::query_as::<_, Channel>(concat!(
            "SELECT ",
            columns!(),
            " FROM channels WHERE user_id = ? AND id IN
                 (SELECT channel_id FROM feed_channels WHERE feed_id = ?)
             ORDER BY COALESCE(title, feed_url) COLLATE NOCASE, id"
        ))
        .bind(user_id)
        .bind(feed_id)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn channel(&self, user_id: i64, id: i64) -> Result<Channel> {
        sqlx::query_as::<_, Channel>(concat!(
            "SELECT ",
            columns!(),
            " FROM channels WHERE id = ? AND user_id = ?"
        ))
        .bind(id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StoreError::NotFound)
    }

    pub async fn channel_by_url(&self, user_id: i64, feed_url: &str) -> Result<Option<Channel>> {
        Ok(sqlx::query_as::<_, Channel>(concat!(
            "SELECT ",
            columns!(),
            " FROM channels WHERE user_id = ? AND feed_url = ?"
        ))
        .bind(user_id)
        .bind(feed_url)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Every channel of every user, for maintenance jobs.
    pub async fn all_channels(&self) -> Result<Vec<Channel>> {
        Ok(sqlx::query_as::<_, Channel>(concat!(
            "SELECT ",
            columns!(),
            " FROM channels ORDER BY id"
        ))
        .fetch_all(&self.pool)
        .await?)
    }

    /// Channel by id regardless of owner, for the background fetcher.
    pub async fn channel_any_user(&self, id: i64) -> Result<Channel> {
        sqlx::query_as::<_, Channel>(concat!(
            "SELECT ",
            columns!(),
            " FROM channels WHERE id = ?"
        ))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StoreError::NotFound)
    }

    /// Adds a regular channel, in no Feed (see [`Store::add_to_feed`]).
    pub async fn create_channel(
        &self,
        user_id: i64,
        feed_url: &str,
        title: Option<&str>,
        site_url: Option<&str>,
    ) -> Result<Channel> {
        sqlx::query_as::<_, Channel>(concat!(
            "INSERT INTO channels (user_id, feed_url, title, site_url, kind) VALUES (?, ?, ?, ?, ?)
             RETURNING ",
            columns!()
        ))
        .bind(user_id)
        .bind(feed_url)
        .bind(title)
        .bind(site_url)
        .bind(REGULAR_KIND)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| StoreError::unique(e, "already subscribed to this feed"))
    }

    /// Adds a channel of another type than `rss` (see [`Channel::channel_type`]),
    /// in no Feed. `feed_url` identifies it (unique per user); `config` is
    /// its JSON configuration.
    pub async fn create_typed_channel(
        &self,
        user_id: i64,
        feed_url: &str,
        title: Option<&str>,
        site_url: Option<&str>,
        channel_type: &str,
        config: Option<&str>,
    ) -> Result<Channel> {
        sqlx::query_as::<_, Channel>(concat!(
            "INSERT INTO channels (user_id, feed_url, title, site_url, kind, channel_type, config)
             VALUES (?, ?, ?, ?, ?, ?, ?)
             RETURNING ",
            columns!()
        ))
        .bind(user_id)
        .bind(feed_url)
        .bind(title)
        .bind(site_url)
        .bind(REGULAR_KIND)
        .bind(channel_type)
        .bind(config)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| StoreError::unique(e, "already subscribed to this channel"))
    }

    /// Replaces a typed channel's configuration (and with it the address
    /// that identifies it), forgets what the fetcher remembered and makes
    /// the channel due now.
    pub async fn set_channel_config(
        &self,
        user_id: i64,
        id: i64,
        feed_url: &str,
        config: &str,
    ) -> Result<Channel> {
        sqlx::query_as::<_, Channel>(concat!(
            "UPDATE channels SET config = ?, feed_url = ?, fetch_state = NULL, next_check_at = ?
             WHERE id = ? AND user_id = ? RETURNING ",
            columns!()
        ))
        .bind(config)
        .bind(feed_url)
        .bind(time::now_string())
        .bind(id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| StoreError::unique(e, "already subscribed to this channel"))?
        .ok_or(StoreError::NotFound)
    }

    /// Adds keys the channel also answers to in lookups (see
    /// [`Channel::lookup_keys`]); ones it has are not repeated.
    pub async fn add_lookup_keys(&self, channel_id: i64, keys: &[String]) -> Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let mut tx = self.begin_write().await?;
        let current: Option<(Option<String>,)> =
            sqlx::query_as("SELECT lookup_keys FROM channels WHERE id = ?")
                .bind(channel_id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some((current,)) = current else {
            return Err(StoreError::NotFound);
        };
        let mut all: Vec<String> = current
            .as_deref()
            .and_then(|k| serde_json::from_str(k).ok())
            .unwrap_or_default();
        let before = all.len();
        for k in keys {
            if !all.contains(k) {
                all.push(k.clone());
            }
        }
        if all.len() != before {
            sqlx::query("UPDATE channels SET lookup_keys = ? WHERE id = ?")
                .bind(serde_json::to_string(&all).unwrap_or_default())
                .bind(channel_id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Stores what a typed channel's fetcher keeps between polls.
    pub async fn set_fetch_state(&self, channel_id: i64, fetch_state: Option<&str>) -> Result<()> {
        sqlx::query("UPDATE channels SET fetch_state = ? WHERE id = ?")
            .bind(fetch_state)
            .bind(channel_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn update_channel(
        &self,
        user_id: i64,
        id: i64,
        update: ChannelUpdate,
    ) -> Result<Channel> {
        let channel = self.channel(user_id, id).await?;
        sqlx::query_as::<_, Channel>(concat!(
            "UPDATE channels SET title = ?, feed_url = ?, site_url = ?, disabled = ?,
                 full_text = ?, scraper_selector = ?, ai_triage = ?
             WHERE id = ? AND user_id = ? RETURNING ",
            columns!()
        ))
        .bind(update.title.or(channel.title))
        .bind(update.feed_url.unwrap_or(channel.feed_url))
        .bind(update.site_url.or(channel.site_url))
        .bind(update.disabled.unwrap_or(channel.disabled))
        .bind(update.full_text.unwrap_or(channel.full_text))
        .bind(
            update
                .scraper_selector
                .unwrap_or(channel.scraper_selector)
                .filter(|s| !s.trim().is_empty()),
        )
        .bind(update.ai_triage.unwrap_or(channel.ai_triage))
        .bind(id)
        .bind(user_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| StoreError::unique(e, "already subscribed to this feed"))
    }

    /// Deletes a channel with its entries and its places in Feeds.
    pub async fn delete_channel(&self, user_id: i64, id: i64) -> Result<()> {
        let done = sqlx::query("DELETE FROM channels WHERE id = ? AND user_id = ?")
            .bind(id)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        if done.rows_affected() == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    /// Channels due for a check, across all users, most overdue first.
    /// Newsletters (received by email) and Reddit channels set aside (no
    /// data provider in their config, see [`Channel::is_retired`]) are
    /// never due.
    pub async fn due_channels(&self, limit: i64) -> Result<Vec<Channel>> {
        Ok(sqlx::query_as::<_, Channel>(concat!(
            "SELECT ",
            columns!(),
            " FROM channels
             WHERE disabled = 0 AND kind = 'feed' AND channel_type != 'newsletter' AND NOT (channel_type = 'reddit' AND json_extract(config, '$.broker') IS NULL)
               AND (next_check_at IS NULL OR next_check_at <= ?)
             ORDER BY next_check_at IS NOT NULL, next_check_at LIMIT ?"
        ))
        .bind(time::now_string())
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Makes channels due now: one channel, or all of a user's channels.
    pub async fn schedule_now(&self, user_id: i64, channel_id: Option<i64>) -> Result<u64> {
        let now = time::now_string();
        let done = match channel_id {
            Some(id) => {
                sqlx::query("UPDATE channels SET next_check_at = ? WHERE id = ? AND user_id = ?")
                    .bind(now)
                    .bind(id)
                    .bind(user_id)
                    .execute(&self.pool)
                    .await?
            }
            None => {
                sqlx::query("UPDATE channels SET next_check_at = ? WHERE user_id = ? AND disabled = 0 AND kind = 'feed' AND channel_type != 'newsletter' AND NOT (channel_type = 'reddit' AND json_extract(config, '$.broker') IS NULL)")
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
        channel_id: i64,
        etag: Option<&str>,
        last_modified: Option<&str>,
        site_url: Option<&str>,
        title: Option<&str>,
        next_check_at: &str,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE channels SET etag = ?, last_modified = ?, last_checked_at = ?, next_check_at = ?,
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
        .bind(channel_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Moves a channel's next check without recording anything else (for
    /// failures that aren't the channel's, like a busy database).
    pub async fn postpone_check(&self, channel_id: i64, next_check_at: &str) -> Result<()> {
        sqlx::query("UPDATE channels SET next_check_at = ? WHERE id = ?")
            .bind(next_check_at)
            .bind(channel_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn record_fetch_error(
        &self,
        channel_id: i64,
        message: &str,
        next_check_at: &str,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE channels SET last_checked_at = ?, next_check_at = ?,
                 error_count = error_count + 1, last_error = ?
             WHERE id = ?",
        )
        .bind(time::now_string())
        .bind(next_check_at)
        .bind(message)
        .bind(channel_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Unread count and newest unread arrival time per channel.
    pub async fn unread_stats(&self, user_id: i64) -> Result<Vec<(i64, i64, String)>> {
        Ok(sqlx::query_as(
            "SELECT channel_id, count(*), max(created_at) FROM entries
             WHERE user_id = ? AND status = 'unread' AND in_digest IS NULL GROUP BY channel_id",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Starred entries per channel.
    pub async fn starred_counts(&self, user_id: i64) -> Result<HashMap<i64, i64>> {
        let rows: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT channel_id, count(*) FROM entries WHERE user_id = ? AND starred = 1 GROUP BY channel_id",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    pub async fn entry_counts(&self, user_id: i64) -> Result<UnreadCounts> {
        let rows: Vec<(i64, String, i64)> = sqlx::query_as(
            "SELECT channel_id, status, count(*) FROM entries
             WHERE user_id = ? AND status IN ('unread', 'read')
               AND NOT (status = 'unread' AND in_digest IS NOT NULL)
             GROUP BY channel_id, status",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        let mut counts = UnreadCounts::default();
        for (channel_id, status, n) in rows {
            match status.as_str() {
                "unread" => counts.unread.insert(channel_id, n),
                _ => counts.read.insert(channel_id, n),
            };
        }
        Ok(counts)
    }
}
