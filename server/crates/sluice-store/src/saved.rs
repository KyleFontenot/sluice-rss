//! Save for later: the reading list, and the channel that holds pages saved by URL.

use sluice_core::time;
use sqlx::{QueryBuilder, Sqlite};

use crate::{Channel, Entry, Result, SAVED_KIND, Store, StoreError};

/// Fetch URL of each user's "Saved pages" channel. Never fetched.
pub const SAVED_CHANNEL_URL: &str = "sluice:saved";

/// A web page saved from outside any channel.
#[derive(Debug, Clone)]
pub struct NewPage {
    pub url: String,
    pub canonical_url: Option<String>,
    pub title: String,
    pub author: Option<String>,
    pub content: String,
    pub published_at: Option<String>,
    /// Whether `content` is an extracted article.
    pub extracted: bool,
}

impl Store {
    /// Saves entries for later, or takes them off the list. Saving keeps an
    /// entry's original save time. Returns how many entries changed.
    pub async fn set_saved(&self, user_id: i64, ids: &[i64], saved: bool) -> Result<u64> {
        if ids.is_empty() {
            return Ok(0);
        }
        let now = time::now_string();
        let mut qb = QueryBuilder::<Sqlite>::new("UPDATE entries SET changed_at = ");
        qb.push_bind(now.clone());
        if saved {
            qb.push(", saved_at = ").push_bind(now);
        } else {
            qb.push(", saved_at = NULL");
        }
        qb.push(" WHERE user_id = ").push_bind(user_id);
        qb.push(if saved {
            " AND saved_at IS NULL AND pruned_at IS NULL"
        } else {
            " AND saved_at IS NOT NULL"
        });
        qb.push(" AND id IN (");
        let mut sep = qb.separated(", ");
        for id in ids {
            sep.push_bind(*id);
        }
        qb.push(")");
        Ok(qb.build().execute(&self.pool).await?.rows_affected())
    }

    /// The user's "Saved pages" channel, created on first use. It is in no
    /// Feed.
    pub async fn saved_pages_channel(&self, user_id: i64) -> Result<Channel> {
        if let Some(channel) = self.channel_by_url(user_id, SAVED_CHANNEL_URL).await? {
            return Ok(channel);
        }
        sqlx::query(
            "INSERT INTO channels (user_id, feed_url, title, kind)
             VALUES (?, ?, 'Saved pages', ?)
             ON CONFLICT (user_id, feed_url) DO NOTHING",
        )
        .bind(user_id)
        .bind(SAVED_CHANNEL_URL)
        .bind(SAVED_KIND)
        .execute(&self.pool)
        .await?;
        self.channel_by_url(user_id, SAVED_CHANNEL_URL)
            .await?
            .ok_or(StoreError::NotFound)
    }

    /// An entry of the user's that points at `canonical_url`, preferring one
    /// that is not a duplicate or pruned.
    pub async fn entry_by_canonical_url(
        &self,
        user_id: i64,
        canonical_url: &str,
    ) -> Result<Option<i64>> {
        Ok(sqlx::query_as::<_, (i64,)>(
            "SELECT id FROM entries WHERE user_id = ? AND canonical_url = ?
             ORDER BY duplicate_of IS NOT NULL, pruned_at IS NOT NULL, id LIMIT 1",
        )
        .bind(user_id)
        .bind(canonical_url)
        .fetch_optional(&self.pool)
        .await?
        .map(|(id,)| id))
    }

    /// Stores a page in the user's "Saved pages" channel, saved. A page
    /// saved before is saved again rather than duplicated.
    pub async fn save_page(&self, user_id: i64, page: &NewPage) -> Result<Entry> {
        let channel = self.saved_pages_channel(user_id).await?;
        let now = time::now_string();
        let guid = page.canonical_url.as_deref().unwrap_or(&page.url);
        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO entries (user_id, channel_id, guid, url, title, author, content, published_at,
                                  created_at, changed_at, canonical_url, status, saved_at, full_text_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'unread', ?, ?)
             ON CONFLICT (channel_id, guid) DO UPDATE SET
                 saved_at = COALESCE(entries.saved_at, excluded.saved_at),
                 status = CASE WHEN entries.status = 'removed' THEN 'unread' ELSE entries.status END,
                 content = CASE WHEN entries.pruned_at IS NULL THEN entries.content ELSE excluded.content END,
                 pruned_at = NULL,
                 changed_at = excluded.changed_at
             RETURNING id",
        )
        .bind(user_id)
        .bind(channel.id)
        .bind(guid)
        .bind(&page.url)
        .bind(&page.title)
        .bind(&page.author)
        .bind(&page.content)
        .bind(page.published_at.as_deref().unwrap_or(&now))
        .bind(&now)
        .bind(&now)
        .bind(&page.canonical_url)
        .bind(&now)
        .bind(page.extracted.then_some(&now))
        .fetch_one(&self.pool)
        .await?;
        self.entry(user_id, id).await
    }

    pub async fn saved_count(&self, user_id: i64) -> Result<i64> {
        let (n,): (i64,) = sqlx::query_as(
            "SELECT count(*) FROM entries WHERE user_id = ? AND saved_at IS NOT NULL",
        )
        .bind(user_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(n)
    }
}
