use crate::{Change, Result, Store};

impl Store {
    /// Changes after `since`, oldest first, at most `limit`.
    pub async fn changes_since(&self, user_id: i64, since: i64, limit: i64) -> Result<Vec<Change>> {
        Ok(sqlx::query_as::<_, Change>(
            "SELECT seq, object_type, object_id, object_id2, op FROM changes
             WHERE user_id = ? AND seq > ? ORDER BY seq LIMIT ?",
        )
        .bind(user_id)
        .bind(since)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Highest sequence number recorded for the user (0 when none).
    pub async fn latest_seq(&self, user_id: i64) -> Result<i64> {
        let (seq,): (i64,) =
            sqlx::query_as("SELECT COALESCE(max(seq), 0) FROM changes WHERE user_id = ?")
                .bind(user_id)
                .fetch_one(&self.pool)
                .await?;
        Ok(seq)
    }
}
