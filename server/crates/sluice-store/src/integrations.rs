//! Per-user settings for outside services, as key/value pairs.

use crate::{Result, Store};

/// A Reddit "installed app" client id (reddit.com/prefs/apps), for app-only OAuth.
pub const REDDIT_CLIENT_ID: &str = "reddit_client_id";
/// An api.nasa.gov key for APOD channels (without one, `DEMO_KEY`).
pub const NASA_API_KEY: &str = "nasa_api_key";
/// A random id Sluice sends with Reddit token requests; stable per user.
pub const REDDIT_DEVICE_ID: &str = "reddit_device_id";

impl Store {
    pub async fn integration(&self, user_id: i64, key: &str) -> Result<Option<String>> {
        Ok(sqlx::query_as::<_, (String,)>(
            "SELECT value FROM integrations WHERE user_id = ? AND key = ?",
        )
        .bind(user_id)
        .bind(key)
        .fetch_optional(&self.pool)
        .await?
        .map(|(v,)| v))
    }

    /// Sets a value; `None` removes it.
    pub async fn set_integration(
        &self,
        user_id: i64,
        key: &str,
        value: Option<&str>,
    ) -> Result<()> {
        match value {
            Some(value) => {
                sqlx::query(
                    "INSERT INTO integrations (user_id, key, value) VALUES (?, ?, ?)
                     ON CONFLICT (user_id, key) DO UPDATE SET value = excluded.value",
                )
                .bind(user_id)
                .bind(key)
                .bind(value)
                .execute(&self.pool)
                .await?;
            }
            None => {
                sqlx::query("DELETE FROM integrations WHERE user_id = ? AND key = ?")
                    .bind(user_id)
                    .bind(key)
                    .execute(&self.pool)
                    .await?;
            }
        }
        Ok(())
    }

    /// The user's Reddit device id, created (24 random hex characters) the
    /// first time it is asked for.
    pub async fn reddit_device_id(&self, user_id: i64) -> Result<String> {
        sqlx::query(
            "INSERT INTO integrations (user_id, key, value)
             VALUES (?, ?, 'sluice-' || lower(hex(randomblob(9))))
             ON CONFLICT (user_id, key) DO NOTHING",
        )
        .bind(user_id)
        .bind(REDDIT_DEVICE_ID)
        .execute(&self.pool)
        .await?;
        Ok(self
            .integration(user_id, REDDIT_DEVICE_ID)
            .await?
            .unwrap_or_default())
    }
}
