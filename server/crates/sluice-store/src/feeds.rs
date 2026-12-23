//! Feeds: sets of channels the user puts together, and the memberships that
//! hold each channel's settings in a Feed.

use std::collections::HashMap;

use serde::Serialize;

use crate::{FEED_ORDERS, Feed, Membership, Result, Store, StoreError, TRIAGE_MODES};

macro_rules! columns {
    () => {
        "id, user_id, title, position, use_proportions, ordering, allow_quantity_overflow"
    };
}

macro_rules! membership_columns {
    () => {
        "feed_id, channel_id, weight, ai_triage, position"
    };
}

/// Title of the Feed every user starts with. Every user always has at least
/// one Feed, because Miniflux clients assume every feed has a category.
pub const DEFAULT_FEED: &str = "Uncategorized";

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct FeedWithCounts {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub position: i64,
    pub use_proportions: bool,
    #[sqlx(rename = "ordering")]
    pub order: String,
    pub allow_quantity_overflow: bool,
    pub channel_count: i64,
    pub unread_count: i64,
}

/// A Feed's editable fields; `None` keeps the current value (or the default
/// when creating).
#[derive(Debug, Clone, Default)]
pub struct FeedInput {
    pub title: Option<String>,
    pub position: Option<i64>,
    pub use_proportions: Option<bool>,
    pub order: Option<String>,
    pub allow_quantity_overflow: Option<bool>,
}

/// A membership's editable fields; `None` keeps the current value (or the
/// default when the channel joins the Feed).
#[derive(Debug, Clone, Default)]
pub struct MembershipUpdate {
    pub weight: Option<f64>,
    /// `Some(None)` follows the channel's setting.
    pub ai_triage: Option<Option<String>>,
    pub position: Option<i64>,
}

fn check_feed_input(input: &FeedInput) -> Result<()> {
    if input.title.as_deref().is_some_and(|t| t.trim().is_empty()) {
        return Err(StoreError::Conflict("title can't be empty".into()));
    }
    if let Some(order) = &input.order
        && !FEED_ORDERS.contains(&order.as_str())
    {
        return Err(StoreError::Conflict(format!(
            "order must be one of {}",
            FEED_ORDERS.join(", ")
        )));
    }
    Ok(())
}

impl Store {
    /// The user's first Feed, where Miniflux and Google Reader clients put
    /// channels that are in none. Created if the user has no Feed at all.
    pub async fn default_feed(&self, user_id: i64) -> Result<Feed> {
        if let Some(feed) = sqlx::query_as::<_, Feed>(concat!(
            "SELECT ",
            columns!(),
            " FROM feeds WHERE user_id = ? ORDER BY position, title COLLATE NOCASE, id LIMIT 1"
        ))
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?
        {
            return Ok(feed);
        }
        self.feed_by_title_or_create(user_id, DEFAULT_FEED).await
    }

    /// The user's Feeds, in their order.
    pub async fn feeds(&self, user_id: i64) -> Result<Vec<Feed>> {
        Ok(sqlx::query_as::<_, Feed>(concat!(
            "SELECT ",
            columns!(),
            " FROM feeds WHERE user_id = ? ORDER BY position, title COLLATE NOCASE, id"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Feeds with how many channels they hold and how many unread entries
    /// those channels have.
    pub async fn feeds_with_counts(&self, user_id: i64) -> Result<Vec<FeedWithCounts>> {
        Ok(sqlx::query_as::<_, FeedWithCounts>(
            "SELECT f.id, f.user_id, f.title, f.position, f.use_proportions, f.ordering,
                    f.allow_quantity_overflow,
                    (SELECT count(*) FROM feed_channels fc WHERE fc.feed_id = f.id) AS channel_count,
                    (SELECT count(*) FROM entries e JOIN feed_channels fc ON fc.channel_id = e.channel_id
                      WHERE fc.feed_id = f.id AND e.status = 'unread'
                        AND e.in_digest IS NULL) AS unread_count
             FROM feeds f WHERE f.user_id = ? ORDER BY f.position, f.title COLLATE NOCASE, f.id",
        )
        .bind(user_id)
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

    /// Creates a Feed, after the user's others unless a position is given.
    pub async fn create_feed(&self, user_id: i64, input: FeedInput) -> Result<Feed> {
        check_feed_input(&input)?;
        let title = input
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| StoreError::Conflict("title is required".into()))?;
        self.check_title_free(user_id, title, None).await?;
        sqlx::query_as::<_, Feed>(concat!(
            "INSERT INTO feeds (user_id, title, position, use_proportions, ordering,
                                allow_quantity_overflow)
             VALUES (?, ?, COALESCE(?, (SELECT COALESCE(max(position) + 1, 0) FROM feeds WHERE user_id = ?)),
                     ?, ?, ?)
             RETURNING ",
            columns!()
        ))
        .bind(user_id)
        .bind(title)
        .bind(input.position)
        .bind(user_id)
        .bind(input.use_proportions.unwrap_or(true))
        .bind(input.order.as_deref().unwrap_or("diverse"))
        .bind(input.allow_quantity_overflow.unwrap_or(true))
        .fetch_one(&self.pool)
        .await
        .map_err(|e| StoreError::unique(e, "a feed with this title already exists"))
    }

    /// Finds a Feed by title (case-insensitive) or creates it.
    pub async fn feed_by_title_or_create(&self, user_id: i64, title: &str) -> Result<Feed> {
        let title = title.trim();
        if let Some(found) = self.feed_by_title(user_id, title).await? {
            return Ok(found);
        }
        self.create_feed(
            user_id,
            FeedInput {
                title: Some(title.to_owned()),
                ..FeedInput::default()
            },
        )
        .await
    }

    /// Feed titles are unique per user, ignoring case (Google Reader clients
    /// address Feeds by title).
    async fn check_title_free(&self, user_id: i64, title: &str, except: Option<i64>) -> Result<()> {
        match self.feed_by_title(user_id, title).await? {
            Some(other) if Some(other.id) != except => Err(StoreError::Conflict(
                "a feed with this title already exists".into(),
            )),
            _ => Ok(()),
        }
    }

    /// A Feed by title, ignoring case.
    pub async fn feed_by_title(&self, user_id: i64, title: &str) -> Result<Option<Feed>> {
        Ok(sqlx::query_as::<_, Feed>(concat!(
            "SELECT ",
            columns!(),
            " FROM feeds WHERE user_id = ? AND title = ? COLLATE NOCASE"
        ))
        .bind(user_id)
        .bind(title.trim())
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn update_feed(&self, user_id: i64, id: i64, input: FeedInput) -> Result<Feed> {
        check_feed_input(&input)?;
        let feed = self.feed(user_id, id).await?;
        if let Some(title) = &input.title {
            self.check_title_free(user_id, title, Some(id)).await?;
        }
        sqlx::query_as::<_, Feed>(concat!(
            "UPDATE feeds SET title = ?, position = ?, use_proportions = ?, ordering = ?,
                 allow_quantity_overflow = ?
             WHERE id = ? AND user_id = ? RETURNING ",
            columns!()
        ))
        .bind(
            input
                .title
                .as_deref()
                .map_or(feed.title.as_str(), str::trim),
        )
        .bind(input.position.unwrap_or(feed.position))
        .bind(input.use_proportions.unwrap_or(feed.use_proportions))
        .bind(input.order.unwrap_or(feed.order))
        .bind(
            input
                .allow_quantity_overflow
                .unwrap_or(feed.allow_quantity_overflow),
        )
        .bind(id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| StoreError::unique(e, "a feed with this title already exists"))?
        .ok_or(StoreError::NotFound)
    }

    pub async fn rename_feed(&self, user_id: i64, id: i64, title: &str) -> Result<Feed> {
        self.update_feed(
            user_id,
            id,
            FeedInput {
                title: Some(title.to_owned()),
                ..FeedInput::default()
            },
        )
        .await
    }

    /// Deletes a Feed. Its channels are kept (they just leave this Feed). A
    /// user's last Feed can't be deleted.
    pub async fn delete_feed(&self, user_id: i64, id: i64) -> Result<()> {
        let mut tx = self.begin_write().await?;
        let (count,): (i64,) = sqlx::query_as("SELECT count(*) FROM feeds WHERE user_id = ?")
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await?;
        let done = sqlx::query("DELETE FROM feeds WHERE id = ? AND user_id = ? AND ? > 1")
            .bind(id)
            .bind(user_id)
            .bind(count)
            .execute(&mut *tx)
            .await?;
        if done.rows_affected() == 0 {
            let exists: Option<(i64,)> =
                sqlx::query_as("SELECT id FROM feeds WHERE id = ? AND user_id = ?")
                    .bind(id)
                    .bind(user_id)
                    .fetch_optional(&mut *tx)
                    .await?;
            return Err(match exists {
                Some(_) => StoreError::Conflict("you can't delete your last feed".into()),
                None => StoreError::NotFound,
            });
        }
        tx.commit().await?;
        Ok(())
    }

    // ---- memberships -------------------------------------------------------------

    /// Every membership of the user's, by Feed and position.
    pub async fn memberships(&self, user_id: i64) -> Result<Vec<Membership>> {
        Ok(sqlx::query_as::<_, Membership>(concat!(
            "SELECT ",
            membership_columns!(),
            " FROM feed_channels WHERE user_id = ? ORDER BY feed_id, position, channel_id"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// The memberships of one Feed, in order.
    pub async fn feed_memberships(&self, user_id: i64, feed_id: i64) -> Result<Vec<Membership>> {
        self.feed(user_id, feed_id).await?;
        Ok(sqlx::query_as::<_, Membership>(concat!(
            "SELECT ",
            membership_columns!(),
            " FROM feed_channels WHERE feed_id = ? ORDER BY position, channel_id"
        ))
        .bind(feed_id)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn membership(
        &self,
        user_id: i64,
        feed_id: i64,
        channel_id: i64,
    ) -> Result<Membership> {
        sqlx::query_as::<_, Membership>(concat!(
            "SELECT ",
            membership_columns!(),
            " FROM feed_channels WHERE feed_id = ? AND channel_id = ? AND user_id = ?"
        ))
        .bind(feed_id)
        .bind(channel_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StoreError::NotFound)
    }

    /// The Feeds each channel is in, in Feed order.
    pub async fn feed_ids_by_channel(&self, user_id: i64) -> Result<HashMap<i64, Vec<i64>>> {
        let rows: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT fc.channel_id, fc.feed_id FROM feed_channels fc JOIN feeds f ON f.id = fc.feed_id
             WHERE fc.user_id = ? ORDER BY f.position, f.title COLLATE NOCASE, f.id",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        let mut map: HashMap<i64, Vec<i64>> = HashMap::new();
        for (channel, feed) in rows {
            map.entry(channel).or_default().push(feed);
        }
        Ok(map)
    }

    /// The Feeds one channel is in, in Feed order.
    pub async fn channel_feed_ids(&self, channel_id: i64) -> Result<Vec<i64>> {
        let rows: Vec<(i64,)> = sqlx::query_as(
            "SELECT fc.feed_id FROM feed_channels fc JOIN feeds f ON f.id = fc.feed_id
             WHERE fc.channel_id = ? ORDER BY f.position, f.title COLLATE NOCASE, f.id",
        )
        .bind(channel_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|(id,)| id).collect())
    }

    /// Puts a channel in a Feed, or changes its settings there.
    pub async fn set_membership(
        &self,
        user_id: i64,
        feed_id: i64,
        channel_id: i64,
        update: MembershipUpdate,
    ) -> Result<Membership> {
        if let Some(w) = update.weight
            && !(w.is_finite() && w > 0.0)
        {
            return Err(StoreError::Conflict(
                "weight must be a number above 0".into(),
            ));
        }
        if let Some(Some(mode)) = &update.ai_triage
            && !TRIAGE_MODES.contains(&mode.as_str())
        {
            return Err(StoreError::Conflict(
                "ai_triage must be off, flag or hide".into(),
            ));
        }
        self.feed(user_id, feed_id).await?;
        self.channel(user_id, channel_id).await?;
        let mut tx = self.begin_write().await?;
        let existing = sqlx::query_as::<_, Membership>(concat!(
            "SELECT ",
            membership_columns!(),
            " FROM feed_channels WHERE feed_id = ? AND channel_id = ?"
        ))
        .bind(feed_id)
        .bind(channel_id)
        .fetch_optional(&mut *tx)
        .await?;
        let m = match existing {
            Some(m) => {
                let next = Membership {
                    weight: update.weight.unwrap_or(m.weight),
                    ai_triage: update.ai_triage.unwrap_or(m.ai_triage.clone()),
                    position: update.position.unwrap_or(m.position),
                    ..m.clone()
                };
                if next != m {
                    sqlx::query(
                        "UPDATE feed_channels SET weight = ?, ai_triage = ?, position = ?
                         WHERE feed_id = ? AND channel_id = ?",
                    )
                    .bind(next.weight)
                    .bind(&next.ai_triage)
                    .bind(next.position)
                    .bind(feed_id)
                    .bind(channel_id)
                    .execute(&mut *tx)
                    .await?;
                }
                next
            }
            None => {
                sqlx::query_as::<_, Membership>(concat!(
                    "INSERT INTO feed_channels (feed_id, channel_id, user_id, weight, ai_triage, position)
                     VALUES (?, ?, ?, ?, ?, COALESCE(?, (SELECT COALESCE(max(position) + 1, 0)
                                                         FROM feed_channels WHERE feed_id = ?)))
                     RETURNING ",
                    membership_columns!()
                ))
                .bind(feed_id)
                .bind(channel_id)
                .bind(user_id)
                .bind(update.weight.unwrap_or(1.0))
                .bind(update.ai_triage.flatten())
                .bind(update.position)
                .bind(feed_id)
                .fetch_one(&mut *tx)
                .await?
            }
        };
        tx.commit().await?;
        Ok(m)
    }

    /// Puts a channel in a Feed with default settings; nothing changes if it
    /// is there already.
    pub async fn add_to_feed(
        &self,
        user_id: i64,
        feed_id: i64,
        channel_id: i64,
    ) -> Result<Membership> {
        self.set_membership(user_id, feed_id, channel_id, MembershipUpdate::default())
            .await
    }

    /// Takes a channel out of a Feed. The channel itself stays.
    pub async fn remove_from_feed(
        &self,
        user_id: i64,
        feed_id: i64,
        channel_id: i64,
    ) -> Result<()> {
        let done = sqlx::query(
            "DELETE FROM feed_channels WHERE feed_id = ? AND channel_id = ? AND user_id = ?",
        )
        .bind(feed_id)
        .bind(channel_id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        if done.rows_affected() == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    /// Moves a channel's home (what Miniflux calls its category) to another
    /// Feed: it joins `feed_id`, leaves its old home Feed, and keeps any
    /// other Feeds it is in.
    pub async fn move_home_feed(&self, user_id: i64, channel_id: i64, feed_id: i64) -> Result<()> {
        let channel = self.channel(user_id, channel_id).await?;
        self.add_to_feed(user_id, feed_id, channel_id).await?;
        if let Some(old) = channel.home_feed_id
            && old != feed_id
        {
            self.remove_from_feed(user_id, old, channel_id).await?;
        }
        sqlx::query("UPDATE channels SET home_feed_id = ? WHERE id = ? AND user_id = ?")
            .bind(feed_id)
            .bind(channel_id)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}
