//! Channel icons, stored once per distinct image.

use sluice_core::time;

use crate::{Icon, Result, Store, StoreError};

impl Store {
    pub async fn icon(&self, id: i64) -> Result<Icon> {
        sqlx::query_as::<_, Icon>(
            "SELECT id, hash, mime_type, data, created_at FROM icons WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StoreError::NotFound)
    }

    /// Stores an icon, or finds the one with the same bytes. `hash` is the
    /// hex SHA-256 of `data`. Returns the icon's id.
    pub async fn save_icon(&self, hash: &str, mime_type: &str, data: &[u8]) -> Result<i64> {
        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO icons (hash, mime_type, data) VALUES (?, ?, ?)
             ON CONFLICT (hash) DO UPDATE SET hash = excluded.hash
             RETURNING id",
        )
        .bind(hash)
        .bind(mime_type)
        .bind(data)
        .fetch_one(&self.pool)
        .await?;
        Ok(id)
    }

    /// Records an icon lookup. `Some(id)` sets the channel's icon; `None`
    /// (not found) keeps whatever icon it had.
    pub async fn record_icon_check(&self, channel_id: i64, icon_id: Option<i64>) -> Result<()> {
        sqlx::query(
            "UPDATE channels SET icon_checked_at = ?, icon_id = COALESCE(?, icon_id) WHERE id = ?",
        )
        .bind(time::now_string())
        .bind(icon_id)
        .bind(channel_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Deletes icons no channel uses any more.
    pub async fn prune_icons(&self) -> Result<u64> {
        let done = sqlx::query(
            "DELETE FROM icons WHERE id NOT IN (SELECT icon_id FROM channels WHERE icon_id IS NOT NULL)",
        )
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected())
    }
}
