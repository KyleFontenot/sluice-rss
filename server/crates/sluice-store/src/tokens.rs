use sluice_core::time;

use crate::{ApiToken, Result, Store, StoreError, User};

impl Store {
    /// Stores a token hash for `user_id`. Returns the token's id.
    pub async fn create_token(&self, user_id: i64, name: &str, token_hash: &str) -> Result<i64> {
        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO api_tokens (user_id, name, token_hash) VALUES (?, ?, ?) RETURNING id",
        )
        .bind(user_id)
        .bind(name)
        .bind(token_hash)
        .fetch_one(&self.pool)
        .await?;
        Ok(id)
    }

    /// Finds the user owning a live token. Returns the user and the token id.
    /// `last_used_at` is refreshed at most every five minutes, to avoid a write
    /// per request.
    pub async fn authenticate_token(&self, token_hash: &str) -> Result<Option<(User, i64)>> {
        let row: Option<(i64, i64, String, String, bool, String)> = sqlx::query_as(
            "SELECT t.id, u.id, u.username, u.password_hash, u.is_admin, u.created_at
             FROM api_tokens t JOIN users u ON u.id = t.user_id
             WHERE t.token_hash = ? AND t.revoked_at IS NULL",
        )
        .bind(token_hash)
        .fetch_optional(&self.pool)
        .await?;

        let Some((token_id, id, username, password_hash, is_admin, created_at)) = row else {
            return Ok(None);
        };

        let now = time::now();
        let stale = time::format(now - chrono::Duration::minutes(5));
        sqlx::query(
            "UPDATE api_tokens SET last_used_at = ?
             WHERE id = ? AND (last_used_at IS NULL OR last_used_at < ?)",
        )
        .bind(time::format(now))
        .bind(token_id)
        .bind(stale)
        .execute(&self.pool)
        .await?;

        let user = User {
            id,
            username,
            password_hash,
            is_admin,
            created_at,
        };
        Ok(Some((user, token_id)))
    }

    pub async fn tokens(&self, user_id: i64) -> Result<Vec<ApiToken>> {
        Ok(sqlx::query_as::<_, ApiToken>(
            "SELECT id, name, created_at, last_used_at FROM api_tokens
             WHERE user_id = ? AND revoked_at IS NULL ORDER BY id",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn revoke_token(&self, user_id: i64, token_id: i64) -> Result<()> {
        let done = sqlx::query(
            "UPDATE api_tokens SET revoked_at = ? WHERE id = ? AND user_id = ? AND revoked_at IS NULL",
        )
        .bind(time::now_string())
        .bind(token_id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        if done.rows_affected() == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    /// Revokes every token of a user, e.g. after a password change.
    pub async fn revoke_all_tokens(&self, user_id: i64) -> Result<u64> {
        let done = sqlx::query(
            "UPDATE api_tokens SET revoked_at = ? WHERE user_id = ? AND revoked_at IS NULL",
        )
        .bind(time::now_string())
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected())
    }

    /// Revokes every token of a user except `keep` (the device asking).
    pub async fn revoke_other_tokens(&self, user_id: i64, keep: Option<i64>) -> Result<u64> {
        let done = sqlx::query(
            "UPDATE api_tokens SET revoked_at = ? \
             WHERE user_id = ? AND revoked_at IS NULL AND id IS NOT ?",
        )
        .bind(time::now_string())
        .bind(user_id)
        .bind(keep)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected())
    }
}
