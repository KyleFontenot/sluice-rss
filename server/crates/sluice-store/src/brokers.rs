//! Data provider ("broker") usage records and cached media.

use serde::Serialize;
use sluice_core::time;

use crate::{Result, Store};

/// A broker's key for a user (in `integrations`): `{broker}_api_key`.
pub fn broker_key_name(broker: &str) -> String {
    format!("{broker}_api_key")
}
/// The user's monthly spend cap for paid brokers, in US dollars.
pub const BROKER_SPEND_CAP: &str = "broker_spend_cap_usd";
/// The user's monthly record cap for a free-tier broker: `{broker}_record_cap`.
pub fn broker_record_cap_name(broker: &str) -> String {
    format!("{broker}_record_cap")
}
/// The provider preferred for a platform: `broker_for_{platform}`.
pub fn broker_preference_name(platform: &str) -> String {
    format!("broker_for_{platform}")
}

/// One call to record.
#[derive(Debug, Clone, Default)]
pub struct NewBrokerCall<'a> {
    pub broker: &'a str,
    pub sku: &'a str,
    pub purpose: &'a str,
    pub channel_id: Option<i64>,
    pub request: &'a str,
    pub items: i64,
    pub records: i64,
    pub cost_usd: Option<f64>,
    pub est_cost_usd: f64,
    pub ok: bool,
    pub error: Option<&'a str>,
}

/// A broker's use over a period.
#[derive(Debug, Clone, Default, PartialEq, Serialize, sqlx::FromRow)]
pub struct BrokerUsage {
    pub broker: String,
    pub calls: i64,
    pub errors: i64,
    pub items: i64,
    pub records: i64,
    /// Reported costs, with the estimate where none was reported.
    pub cost_usd: f64,
}

/// One recorded call.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct BrokerCall {
    pub id: i64,
    pub broker: String,
    pub sku: String,
    pub purpose: String,
    pub channel_id: Option<i64>,
    pub request: String,
    pub items: i64,
    pub records: i64,
    pub cost_usd: Option<f64>,
    pub est_cost_usd: f64,
    pub ok: bool,
    pub error: Option<String>,
    pub created_at: String,
}

/// A cached image or video.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct MediaRow {
    pub id: i64,
    pub token: String,
    pub user_id: i64,
    pub source_key: String,
    pub mime_type: String,
    pub bytes: i64,
    pub created_at: String,
    pub last_access_at: String,
}

/// The first instant of the current calendar month (UTC), as stored.
pub fn month_start() -> String {
    let now = time::now_string();
    format!("{}-01T00:00:00.000Z", &now[..7])
}

impl Store {
    pub async fn record_broker_call(&self, user_id: i64, call: &NewBrokerCall<'_>) -> Result<()> {
        sqlx::query(
            "INSERT INTO broker_usage (user_id, broker, sku, purpose, channel_id, request, items,
                                       records, cost_usd, est_cost_usd, ok, error, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(user_id)
        .bind(call.broker)
        .bind(call.sku)
        .bind(call.purpose)
        .bind(call.channel_id)
        .bind(call.request)
        .bind(call.items)
        .bind(call.records)
        .bind(call.cost_usd)
        .bind(call.est_cost_usd)
        .bind(call.ok)
        .bind(call.error)
        .bind(time::now_string())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Use per broker since `since` (e.g. [`month_start`]).
    pub async fn broker_usage_since(&self, user_id: i64, since: &str) -> Result<Vec<BrokerUsage>> {
        Ok(sqlx::query_as::<_, BrokerUsage>(
            "SELECT broker, COUNT(*) AS calls, SUM(ok = 0) AS errors,
                    COALESCE(SUM(items), 0) AS items, COALESCE(SUM(records), 0) AS records,
                    COALESCE(SUM(COALESCE(cost_usd, est_cost_usd)), 0.0) AS cost_usd
               FROM broker_usage WHERE user_id = ? AND created_at >= ?
              GROUP BY broker ORDER BY broker",
        )
        .bind(user_id)
        .bind(since)
        .fetch_all(&self.pool)
        .await?)
    }

    /// The most recent calls, newest first.
    pub async fn broker_calls(&self, user_id: i64, limit: i64) -> Result<Vec<BrokerCall>> {
        Ok(sqlx::query_as::<_, BrokerCall>(
            "SELECT id, broker, sku, purpose, channel_id, request, items, records, cost_usd,
                    est_cost_usd, ok, error, created_at
               FROM broker_usage WHERE user_id = ? ORDER BY id DESC LIMIT ?",
        )
        .bind(user_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Records polled per channel since `since` (for the planner).
    pub async fn broker_records_by_channel(
        &self,
        user_id: i64,
        broker: &str,
        since: &str,
    ) -> Result<Vec<(Option<i64>, i64)>> {
        Ok(sqlx::query_as::<_, (Option<i64>, i64)>(
            "SELECT channel_id, COALESCE(SUM(records), 0) FROM broker_usage
              WHERE user_id = ? AND broker = ? AND created_at >= ? GROUP BY channel_id",
        )
        .bind(user_id)
        .bind(broker)
        .bind(since)
        .fetch_all(&self.pool)
        .await?)
    }

    // ---- media -----------------------------------------------------------------

    pub async fn media_by_key(&self, user_id: i64, source_key: &str) -> Result<Option<MediaRow>> {
        Ok(sqlx::query_as::<_, MediaRow>(
            "SELECT id, token, user_id, source_key, mime_type, bytes, created_at, last_access_at
               FROM media WHERE user_id = ? AND source_key = ?",
        )
        .bind(user_id)
        .bind(source_key)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn media_by_token(&self, token: &str) -> Result<Option<MediaRow>> {
        Ok(sqlx::query_as::<_, MediaRow>(
            "SELECT id, token, user_id, source_key, mime_type, bytes, created_at, last_access_at
               FROM media WHERE token = ?",
        )
        .bind(token)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Stores a copy's row (replacing an earlier copy of the same source,
    /// whose token is returned so its file can go).
    pub async fn insert_media(
        &self,
        user_id: i64,
        token: &str,
        source_key: &str,
        mime_type: &str,
        bytes: i64,
    ) -> Result<Option<String>> {
        let mut tx = self.begin_write().await?;
        let old: Option<(String,)> =
            sqlx::query_as("SELECT token FROM media WHERE user_id = ? AND source_key = ?")
                .bind(user_id)
                .bind(source_key)
                .fetch_optional(&mut *tx)
                .await?;
        let now = time::now_string();
        sqlx::query(
            "INSERT INTO media (token, user_id, source_key, mime_type, bytes, created_at, last_access_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (user_id, source_key) DO UPDATE SET token = excluded.token,
                 mime_type = excluded.mime_type, bytes = excluded.bytes,
                 created_at = excluded.created_at, last_access_at = excluded.last_access_at",
        )
        .bind(token)
        .bind(user_id)
        .bind(source_key)
        .bind(mime_type)
        .bind(bytes)
        .bind(&now)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(old.map(|(t,)| t))
    }

    /// Marks a copy as just used (at most once an hour, to spare writes).
    pub async fn touch_media(&self, id: i64) -> Result<()> {
        let now = time::now();
        let hour_ago = time::format(now - chrono::Duration::hours(1));
        sqlx::query("UPDATE media SET last_access_at = ? WHERE id = ? AND last_access_at < ?")
            .bind(time::format(now))
            .bind(id)
            .bind(hour_ago)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Bytes of copies per user, for users with any.
    pub async fn media_totals(&self) -> Result<Vec<(i64, i64)>> {
        Ok(sqlx::query_as::<_, (i64, i64)>(
            "SELECT user_id, COALESCE(SUM(bytes), 0) FROM media GROUP BY user_id",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn media_total(&self, user_id: i64) -> Result<i64> {
        Ok(sqlx::query_as::<_, (i64,)>(
            "SELECT COALESCE(SUM(bytes), 0) FROM media WHERE user_id = ?",
        )
        .bind(user_id)
        .fetch_one(&self.pool)
        .await?
        .0)
    }

    /// A user's least recently used copies, oldest first.
    pub async fn media_lru(&self, user_id: i64, limit: i64) -> Result<Vec<MediaRow>> {
        Ok(sqlx::query_as::<_, MediaRow>(
            "SELECT id, token, user_id, source_key, mime_type, bytes, created_at, last_access_at
               FROM media WHERE user_id = ? ORDER BY last_access_at, id LIMIT ?",
        )
        .bind(user_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn delete_media(&self, ids: &[i64]) -> Result<()> {
        let mut tx = self.begin_write().await?;
        for id in ids {
            sqlx::query("DELETE FROM media WHERE id = ?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Whether a token still names a copy (for sweeping stray files).
    pub async fn media_token_exists(&self, token: &str) -> Result<bool> {
        Ok(
            sqlx::query_as::<_, (i64,)>("SELECT COUNT(*) FROM media WHERE token = ?")
                .bind(token)
                .fetch_one(&self.pool)
                .await?
                .0
                > 0,
        )
    }
}
