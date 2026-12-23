//! Entry extras (kind-specific structured data, migration 0022) and
//! playback positions.

use std::collections::HashMap;

use serde::Serialize;
use sluice_core::time;

use crate::{Result, Store};

/// Where the user is in an entry's audio or video.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct Playback {
    pub entry_id: i64,
    /// Seconds from the start.
    pub position: f64,
    pub duration: Option<f64>,
    pub finished: bool,
    pub updated_at: String,
}

impl Store {
    /// Stores the extras of a channel's entries by guid; entries the
    /// channel doesn't have (pruned, filtered as duplicates and never
    /// stored) are skipped. Unchanged data is left alone, so sync clients
    /// only hear of real changes. Returns how many rows were written.
    pub async fn set_entry_extras(&self, channel_id: i64, items: &[(&str, String)]) -> Result<u64> {
        if items.is_empty() {
            return Ok(0);
        }
        let now = time::now_string();
        let mut written = 0;
        let mut tx = self.begin_write().await?;
        for (guid, data) in items {
            let r = sqlx::query(
                "INSERT INTO entry_extras (entry_id, channel_id, data, updated_at)
                 SELECT id, channel_id, ?, ? FROM entries
                  WHERE channel_id = ? AND guid = ? AND pruned_at IS NULL
                 ON CONFLICT (entry_id) DO UPDATE SET data = excluded.data, updated_at = excluded.updated_at
                  WHERE entry_extras.data IS NOT excluded.data",
            )
            .bind(data)
            .bind(&now)
            .bind(channel_id)
            .bind(guid)
            .execute(&mut *tx)
            .await?;
            written += r.rows_affected();
        }
        tx.commit().await?;
        Ok(written)
    }

    /// The extras of these entries, as JSON text by entry id.
    pub async fn extras_of(&self, entry_ids: &[i64]) -> Result<HashMap<i64, String>> {
        if entry_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let ids = serde_json::to_string(entry_ids).unwrap_or_else(|_| "[]".into());
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT entry_id, data FROM entry_extras WHERE entry_id IN (SELECT value FROM json_each(?))",
        )
        .bind(ids)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    /// Sets the length of a channel's entries by guid (podcast episodes),
    /// where it differs from what's stored.
    pub async fn set_durations(&self, channel_id: i64, items: &[(&str, i64)]) -> Result<u64> {
        if items.is_empty() {
            return Ok(0);
        }
        let mut written = 0;
        let mut tx = self.begin_write().await?;
        for (guid, seconds) in items {
            let r = sqlx::query(
                "UPDATE entries SET duration_seconds = ?
                  WHERE channel_id = ? AND guid = ? AND duration_seconds IS NOT ?",
            )
            .bind(seconds)
            .bind(channel_id)
            .bind(guid)
            .bind(seconds)
            .execute(&mut *tx)
            .await?;
            written += r.rows_affected();
        }
        tx.commit().await?;
        Ok(written)
    }

    /// Records the user's place in an entry. `None` when the entry isn't theirs.
    pub async fn set_playback(
        &self,
        user_id: i64,
        entry_id: i64,
        position: f64,
        duration: Option<f64>,
        finished: bool,
    ) -> Result<Option<Playback>> {
        let now = time::now_string();
        let row = sqlx::query_as::<_, Playback>(
            "INSERT INTO playback (entry_id, user_id, position, duration, finished, updated_at)
             SELECT id, user_id, ?, ?, ?, ? FROM entries WHERE id = ? AND user_id = ?
             ON CONFLICT (entry_id) DO UPDATE SET position = excluded.position,
                 duration = COALESCE(excluded.duration, playback.duration),
                 finished = excluded.finished, updated_at = excluded.updated_at
             RETURNING entry_id, position, duration, finished, updated_at",
        )
        .bind(position.max(0.0))
        .bind(duration.filter(|d| d.is_finite() && *d > 0.0))
        .bind(finished)
        .bind(&now)
        .bind(entry_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// Forgets the user's place in an entry.
    pub async fn clear_playback(&self, user_id: i64, entry_id: i64) -> Result<()> {
        sqlx::query("DELETE FROM playback WHERE entry_id = ? AND user_id = ?")
            .bind(entry_id)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Places in these entries, by entry id.
    pub async fn playback_of(
        &self,
        user_id: i64,
        entry_ids: &[i64],
    ) -> Result<HashMap<i64, Playback>> {
        if entry_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let ids = serde_json::to_string(entry_ids).unwrap_or_else(|_| "[]".into());
        let rows = sqlx::query_as::<_, Playback>(
            "SELECT entry_id, position, duration, finished, updated_at FROM playback
              WHERE user_id = ? AND entry_id IN (SELECT value FROM json_each(?))",
        )
        .bind(user_id)
        .bind(ids)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|r| (r.entry_id, r)).collect())
    }

    /// The user's most recent places, newest first: unfinished only, unless
    /// `include_finished`.
    pub async fn recent_playback(
        &self,
        user_id: i64,
        limit: i64,
        include_finished: bool,
    ) -> Result<Vec<Playback>> {
        Ok(sqlx::query_as::<_, Playback>(
            "SELECT entry_id, position, duration, finished, updated_at FROM playback
              WHERE user_id = ? AND (? OR finished = 0)
              ORDER BY updated_at DESC LIMIT ?",
        )
        .bind(user_id)
        .bind(include_finished)
        .bind(limit.clamp(1, 200))
        .fetch_all(&self.pool)
        .await?)
    }
}
