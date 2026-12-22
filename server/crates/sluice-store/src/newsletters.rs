//! Newsletters by email: the per-user inbound secret, sender channels and
//! the notice list (confirmation and sign-in mails).

use serde::Serialize;
use sluice_core::time;

use crate::{Channel, NEWSLETTER_TYPE, Result, Store, StoreError};

/// How many notices a user keeps; older ones are dropped.
pub const NOTICES_KEPT: i64 = 50;

/// The inbound settings of a user who set newsletters up.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct InboundSettings {
    pub created_at: String,
    pub last_received_at: Option<String>,
    pub last_recipient: Option<String>,
}

/// A mail that isn't a post (see the `newsletter_notices` table).
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Notice {
    pub id: i64,
    pub message_id: String,
    /// confirmation, welcome or login
    pub kind: String,
    pub from_name: Option<String>,
    pub from_address: Option<String>,
    pub subject: String,
    pub content: String,
    pub received_at: String,
}

/// A notice to store.
#[derive(Debug, Clone)]
pub struct NewNotice<'a> {
    pub message_id: &'a str,
    pub kind: &'a str,
    pub from_name: Option<&'a str>,
    pub from_address: Option<&'a str>,
    pub subject: &'a str,
    pub content: &'a str,
}

impl Store {
    /// Sets (or replaces) the user's inbound secret, by its hash.
    pub async fn set_inbound_secret(&self, user_id: i64, secret_hash: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO newsletter_inbound (user_id, secret_hash) VALUES (?, ?)
             ON CONFLICT (user_id) DO UPDATE SET secret_hash = excluded.secret_hash,
                 created_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
        )
        .bind(user_id)
        .bind(secret_hash)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The user an inbound secret hash belongs to, with the stored hash (for
    /// a constant-time comparison by the caller).
    pub async fn inbound_user(&self, secret_hash: &str) -> Result<Option<(i64, String)>> {
        Ok(sqlx::query_as(
            "SELECT user_id, secret_hash FROM newsletter_inbound WHERE secret_hash = ?",
        )
        .bind(secret_hash)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn inbound_settings(&self, user_id: i64) -> Result<Option<InboundSettings>> {
        Ok(sqlx::query_as(
            "SELECT created_at, last_received_at, last_recipient FROM newsletter_inbound
             WHERE user_id = ?",
        )
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Remembers when mail last came in, and to which address.
    pub async fn record_inbound(&self, user_id: i64, recipient: Option<&str>) -> Result<()> {
        sqlx::query(
            "UPDATE newsletter_inbound SET last_received_at = ?,
                 last_recipient = COALESCE(?, last_recipient)
             WHERE user_id = ?",
        )
        .bind(time::now_string())
        .bind(recipient)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The user's newsletter channel identified by `feed_url`.
    pub async fn newsletter_channel(
        &self,
        user_id: i64,
        feed_url: &str,
    ) -> Result<Option<Channel>> {
        let id: Option<(i64,)> = sqlx::query_as(
            "SELECT id FROM channels WHERE user_id = ? AND feed_url = ? AND channel_type = ?",
        )
        .bind(user_id)
        .bind(feed_url)
        .bind(NEWSLETTER_TYPE)
        .fetch_optional(&self.pool)
        .await?;
        match id {
            Some((id,)) => Ok(Some(self.channel(user_id, id).await?)),
            None => Ok(None),
        }
    }

    /// The id of a channel's entry with `guid`.
    pub async fn entry_id_by_guid(&self, channel_id: i64, guid: &str) -> Result<Option<i64>> {
        Ok(
            sqlx::query_as::<_, (i64,)>("SELECT id FROM entries WHERE channel_id = ? AND guid = ?")
                .bind(channel_id)
                .bind(guid)
                .fetch_optional(&self.pool)
                .await?
                .map(|(id,)| id),
        )
    }

    /// The user's newsletter channels, by title.
    pub async fn newsletter_channels(&self, user_id: i64) -> Result<Vec<Channel>> {
        let mut channels: Vec<Channel> = self
            .channels(user_id)
            .await?
            .into_iter()
            .filter(Channel::is_newsletter)
            .collect();
        channels.sort_by_key(|c| c.display_title().to_lowercase());
        Ok(channels)
    }

    /// Where a new newsletter channel goes: the Feed titled "Newsletters"
    /// if the user has one, else their first Feed.
    pub async fn newsletter_feed(&self, user_id: i64) -> Result<Option<i64>> {
        let feeds = self.feeds(user_id).await?;
        Ok(feeds
            .iter()
            .find(|f| f.title.trim().eq_ignore_ascii_case("newsletters"))
            .or_else(|| feeds.first())
            .map(|f| f.id))
    }

    /// Takes an earlier copy of a post out of the lists in favour of
    /// `new_id` (the newsletter's full version), unless the user already
    /// did something with it (read, starred or saved it).
    pub async fn supersede_entry(&self, user_id: i64, old_id: i64, new_id: i64) -> Result<bool> {
        let done = sqlx::query(
            "UPDATE entries SET status = 'removed', duplicate_of = ?, changed_at = ?
             WHERE id = ? AND user_id = ? AND id != ? AND status = 'unread' AND starred = 0
               AND saved_at IS NULL",
        )
        .bind(new_id)
        .bind(time::now_string())
        .bind(old_id)
        .bind(user_id)
        .bind(new_id)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Stores a notice; `None` when the user already has this message.
    /// Keeps the newest [`NOTICES_KEPT`].
    pub async fn add_notice(&self, user_id: i64, n: &NewNotice<'_>) -> Result<Option<i64>> {
        let mut tx = self.begin_write().await?;
        let id: Option<(i64,)> = sqlx::query_as(
            "INSERT INTO newsletter_notices (user_id, message_id, kind, from_name, from_address,
                                             subject, content, received_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (user_id, message_id) DO NOTHING RETURNING id",
        )
        .bind(user_id)
        .bind(n.message_id)
        .bind(n.kind)
        .bind(n.from_name)
        .bind(n.from_address)
        .bind(n.subject)
        .bind(n.content)
        .bind(time::now_string())
        .fetch_optional(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM newsletter_notices WHERE user_id = ? AND id NOT IN (
                 SELECT id FROM newsletter_notices WHERE user_id = ? ORDER BY id DESC LIMIT ?)",
        )
        .bind(user_id)
        .bind(user_id)
        .bind(NOTICES_KEPT)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id.map(|(id,)| id))
    }

    /// The user's notices, newest first.
    pub async fn notices(&self, user_id: i64, limit: i64) -> Result<Vec<Notice>> {
        Ok(sqlx::query_as(
            "SELECT id, message_id, kind, from_name, from_address, subject, content, received_at
             FROM newsletter_notices WHERE user_id = ? ORDER BY id DESC LIMIT ?",
        )
        .bind(user_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn notice(&self, user_id: i64, id: i64) -> Result<Notice> {
        sqlx::query_as(
            "SELECT id, message_id, kind, from_name, from_address, subject, content, received_at
             FROM newsletter_notices WHERE user_id = ? AND id = ?",
        )
        .bind(user_id)
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StoreError::NotFound)
    }

    pub async fn delete_notice(&self, user_id: i64, id: i64) -> Result<()> {
        let done = sqlx::query("DELETE FROM newsletter_notices WHERE user_id = ? AND id = ?")
            .bind(user_id)
            .bind(id)
            .execute(&self.pool)
            .await?;
        if done.rows_affected() == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }
}
