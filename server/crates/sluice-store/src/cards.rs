//! Dashboard cards: entries with structured data, updated in place (see
//! migration 0018), and channel secrets (a calendar's ICS address).

use std::collections::HashMap;

use sluice_core::time;

use crate::{EntryStatus, NewEntry, Result, Store, StoreError};

/// A card's structured part, next to its entry.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct CardRow {
    pub entry_id: i64,
    pub channel_id: i64,
    pub card_type: String,
    pub period: String,
    /// JSON.
    pub data: String,
    pub updated_at: String,
    pub expires_at: String,
}

/// A card to store: its entry plus its structured part.
#[derive(Debug, Clone)]
pub struct NewCard<'a> {
    pub entry: &'a NewEntry,
    pub card_type: &'a str,
    pub period: &'a str,
    pub data: &'a str,
    pub expires_at: &'a str,
    /// Marks an existing card unread again (an alert upgraded, the markets'
    /// close with `close_post`). New cards are unread anyway.
    pub notable: bool,
}

impl Store {
    /// Stores a card: inserts its entry or updates it in place (by guid;
    /// changed text bumps `changed_at` for sync, read state is kept unless
    /// `notable`), then its data. Returns the entry id and whether it is new.
    pub async fn store_card(
        &self,
        user_id: i64,
        channel_id: i64,
        card: &NewCard<'_>,
    ) -> Result<(i64, bool)> {
        let (_, inserted) = self
            .upsert_entries(user_id, channel_id, std::slice::from_ref(card.entry))
            .await?;
        let entry_id = match inserted.first() {
            Some((_, id)) => *id,
            None => {
                sqlx::query_as::<_, (i64,)>(
                    "SELECT id FROM entries WHERE channel_id = ? AND guid = ?",
                )
                .bind(channel_id)
                .bind(&card.entry.guid)
                .fetch_optional(&self.pool)
                .await?
                .ok_or(StoreError::NotFound)?
                .0
            }
        };
        let now = time::now_string();
        let mut tx = self.begin_write().await?;
        sqlx::query(
            "INSERT INTO entry_cards (entry_id, channel_id, card_type, period, data, updated_at, expires_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (entry_id) DO UPDATE SET card_type = excluded.card_type,
                 period = excluded.period, data = excluded.data,
                 updated_at = excluded.updated_at, expires_at = excluded.expires_at",
        )
        .bind(entry_id)
        .bind(channel_id)
        .bind(card.card_type)
        .bind(card.period)
        .bind(card.data)
        .bind(&now)
        .bind(card.expires_at)
        .execute(&mut *tx)
        .await?;
        if card.notable && inserted.is_empty() {
            sqlx::query(
                "UPDATE entries SET status = ?, changed_at = ? WHERE id = ? AND status = ?",
            )
            .bind(EntryStatus::Unread.as_str())
            .bind(&now)
            .bind(entry_id)
            .bind(EntryStatus::Read.as_str())
            .execute(&mut *tx)
            .await?;
        }
        // Cards whose entries retention pruned have nothing left to show.
        sqlx::query(
            "DELETE FROM entry_cards WHERE channel_id = ? AND entry_id IN
                 (SELECT id FROM entries WHERE channel_id = ? AND pruned_at IS NOT NULL)",
        )
        .bind(channel_id)
        .bind(channel_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((entry_id, !inserted.is_empty()))
    }

    /// Ends the current cards of a type that a refresh no longer returned
    /// (an alert cancelled early), keeping those with these guids.
    pub async fn expire_cards(
        &self,
        channel_id: i64,
        card_type: &str,
        keep_guids: &[&str],
    ) -> Result<u64> {
        let now = time::now_string();
        let keep = serde_json::to_string(keep_guids).unwrap_or_else(|_| "[]".into());
        Ok(sqlx::query(
            "UPDATE entry_cards SET expires_at = ?
              WHERE channel_id = ? AND card_type = ? AND expires_at > ?
                AND entry_id NOT IN (
                    SELECT e.id FROM entries e, json_each(?) k
                     WHERE e.channel_id = ? AND e.guid = k.value)",
        )
        .bind(&now)
        .bind(channel_id)
        .bind(card_type)
        .bind(&now)
        .bind(&keep)
        .bind(channel_id)
        .execute(&self.pool)
        .await?
        .rows_affected())
    }

    /// The cards of these entries, by entry id.
    pub async fn cards_of(&self, entry_ids: &[i64]) -> Result<HashMap<i64, CardRow>> {
        if entry_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let ids = serde_json::to_string(entry_ids).unwrap_or_else(|_| "[]".into());
        let rows = sqlx::query_as::<_, CardRow>(
            "SELECT entry_id, channel_id, card_type, period, data, updated_at, expires_at
               FROM entry_cards WHERE entry_id IN (SELECT value FROM json_each(?))",
        )
        .bind(ids)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|r| (r.entry_id, r)).collect())
    }

    /// The channel's latest card of a type (by period).
    pub async fn latest_card(&self, channel_id: i64, card_type: &str) -> Result<Option<CardRow>> {
        Ok(sqlx::query_as::<_, CardRow>(
            "SELECT c.entry_id, c.channel_id, c.card_type, c.period, c.data, c.updated_at, c.expires_at
               FROM entry_cards c JOIN entries e ON e.id = c.entry_id
              WHERE c.channel_id = ? AND c.card_type = ? AND e.pruned_at IS NULL
              ORDER BY c.period DESC, c.entry_id DESC LIMIT 1",
        )
        .bind(channel_id)
        .bind(card_type)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// The entries of the cards current at `now` in these channels: the
    /// newest unexpired card of each (channel, type), and every unexpired
    /// alert. Alerts first, then in the order of `channel_ids`.
    pub async fn current_cards(
        &self,
        user_id: i64,
        channel_ids: &[i64],
        now: &str,
    ) -> Result<Vec<i64>> {
        if channel_ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids = serde_json::to_string(channel_ids).unwrap_or_else(|_| "[]".into());
        let rows: Vec<(i64, i64, String, String)> = sqlx::query_as(
            "SELECT c.entry_id, c.channel_id, c.card_type, c.period
               FROM entry_cards c JOIN entries e ON e.id = c.entry_id
              WHERE e.user_id = ? AND c.expires_at > ? AND e.status != 'removed'
                AND e.pruned_at IS NULL
                AND c.channel_id IN (SELECT value FROM json_each(?))
              ORDER BY c.period DESC, c.entry_id DESC",
        )
        .bind(user_id)
        .bind(now)
        .bind(ids)
        .fetch_all(&self.pool)
        .await?;
        let mut seen = std::collections::HashSet::new();
        let mut alerts = Vec::new();
        let mut cards = Vec::new();
        for (entry_id, channel_id, card_type, _) in rows {
            if card_type.ends_with("_alert") {
                alerts.push((channel_id, entry_id));
            } else if seen.insert((channel_id, card_type)) {
                cards.push((channel_id, entry_id));
            }
        }
        let rank = |c: i64| {
            channel_ids
                .iter()
                .position(|x| *x == c)
                .unwrap_or(usize::MAX)
        };
        alerts.sort_by_key(|(c, e)| (rank(*c), *e));
        cards.sort_by_key(|(c, e)| (rank(*c), *e));
        Ok(alerts.into_iter().chain(cards).map(|(_, e)| e).collect())
    }

    /// Sets (or with `None` removes) a channel's secret.
    pub async fn set_channel_secret(&self, channel_id: i64, secret: Option<&str>) -> Result<()> {
        match secret {
            Some(s) => {
                sqlx::query(
                    "INSERT INTO channel_secrets (channel_id, secret) VALUES (?, ?)
                     ON CONFLICT (channel_id) DO UPDATE SET secret = excluded.secret",
                )
                .bind(channel_id)
                .bind(s)
                .execute(&self.pool)
                .await?;
            }
            None => {
                sqlx::query("DELETE FROM channel_secrets WHERE channel_id = ?")
                    .bind(channel_id)
                    .execute(&self.pool)
                    .await?;
            }
        }
        Ok(())
    }

    pub async fn channel_secret(&self, channel_id: i64) -> Result<Option<String>> {
        Ok(sqlx::query_as::<_, (String,)>(
            "SELECT secret FROM channel_secrets WHERE channel_id = ?",
        )
        .bind(channel_id)
        .fetch_optional(&self.pool)
        .await?
        .map(|(s,)| s))
    }
}
