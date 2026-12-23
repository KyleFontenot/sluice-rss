//! Digest mode per channel, and the entries Sluice writes itself (channel
//! digests, briefings, catch-ups): settings, schedules, what is waiting,
//! storing a generated entry with what it covers, and the migration of the
//! old digest jobs.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use sluice_core::time;
use sqlx::{QueryBuilder, Sqlite};

use crate::{Channel, DIGEST_KIND, Digest, Entry, REGULAR_KIND, Result, Store, StoreError};

/// Channel type of briefing channels ("Morning briefing").
pub const BRIEFING_TYPE: &str = "briefing";
/// Channel type of the catch-up channel ("What I missed").
pub const CATCHUP_TYPE: &str = "catchup";
/// Address of the catch-up channel (one per user).
pub const CATCHUP_URL: &str = "sluice:catchup";
/// Default for a briefing's `max_posts`.
pub const BRIEFING_MAX_POSTS: i64 = 60;

/// Address of a briefing channel: one per Feed, and one for all channels.
pub fn briefing_url(feed_id: Option<i64>) -> String {
    match feed_id {
        Some(id) => format!("sluice:briefing/feed/{id}"),
        None => "sluice:briefing/all".to_owned(),
    }
}

/// What an old digest job became.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigratedTo {
    /// Digest mode on this channel.
    ChannelDigest(i64),
    /// This briefing channel.
    Briefing(i64),
}

impl MigratedTo {
    pub fn channel_id(self) -> i64 {
        match self {
            Self::ChannelDigest(id) | Self::Briefing(id) => id,
        }
    }

    pub fn type_name(self) -> &'static str {
        match self {
            Self::ChannelDigest(_) => "channel_digest",
            Self::Briefing(_) => "briefing",
        }
    }
}

/// Default for [`ChannelDigest::max_posts`].
pub const DEFAULT_MAX_POSTS: i64 = 40;
/// How far back the first digest reaches when digest mode is turned on.
pub const FIRST_DIGEST_HOURS: i64 = 24;
/// How soon a failed digest is tried again (at the latest).
pub const RETRY_MINUTES: i64 = 60;

/// When a channel's digest is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DigestSchedule {
    /// Once a day at a local hour.
    Daily {
        hour: i64,
        #[serde(default)]
        utc_offset_minutes: i64,
    },
    /// Every so many hours.
    EveryHours {
        hours: i64,
        #[serde(default)]
        utc_offset_minutes: i64,
    },
    /// As soon as so many posts are waiting.
    EveryPosts {
        count: i64,
        #[serde(default)]
        utc_offset_minutes: i64,
    },
}

impl Default for DigestSchedule {
    fn default() -> Self {
        Self::Daily {
            hour: 7,
            utc_offset_minutes: 0,
        }
    }
}

impl DigestSchedule {
    pub fn utc_offset_minutes(&self) -> i64 {
        match *self {
            Self::Daily {
                utc_offset_minutes, ..
            }
            | Self::EveryHours {
                utc_offset_minutes, ..
            }
            | Self::EveryPosts {
                utc_offset_minutes, ..
            } => utc_offset_minutes,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.utc_offset_minutes().abs() > 14 * 60 {
            return Err("utc_offset_minutes must be between -840 and 840".into());
        }
        match *self {
            Self::Daily { hour, .. } if !(0..=23).contains(&hour) => {
                Err("hour must be 0 to 23".into())
            }
            Self::EveryHours { hours, .. } if !(1..=168).contains(&hours) => {
                Err("hours must be 1 to 168".into())
            }
            Self::EveryPosts { count, .. } if !(2..=200).contains(&count) => {
                Err("count must be 2 to 200".into())
            }
            _ => Ok(()),
        }
    }

    /// The next time this schedule runs after `after`. `last_run` is when
    /// it last ran (for `every_hours`). `None` for `every_posts`, which runs
    /// when enough posts are waiting.
    pub fn next_run(
        &self,
        after: time::Timestamp,
        last_run: Option<time::Timestamp>,
    ) -> Option<time::Timestamp> {
        match *self {
            Self::Daily {
                hour,
                utc_offset_minutes,
            } => Some(next_local_hour(after, hour, utc_offset_minutes)),
            Self::EveryHours { hours, .. } => {
                let step = chrono::Duration::hours(hours.max(1));
                let next = last_run.map_or(after + step, |l| l + step);
                Some(if next <= after { after + step } else { next })
            }
            Self::EveryPosts { .. } => None,
        }
    }
}

/// The first `hour:00` local time (at `utc_offset_minutes`) strictly after `after`.
pub fn next_local_hour(
    after: time::Timestamp,
    hour: i64,
    utc_offset_minutes: i64,
) -> time::Timestamp {
    let offset = chrono::Duration::minutes(utc_offset_minutes);
    let mut day = (after + offset).date_naive();
    let hour = u32::try_from(hour.clamp(0, 23)).unwrap_or(7);
    loop {
        if let Some(t) = day.and_hms_opt(hour, 0, 0) {
            let candidate = t.and_utc() - offset;
            if candidate > after {
                return candidate;
            }
        }
        day += chrono::Duration::days(1);
    }
}

/// A channel's digest settings and schedule state, as stored.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ChannelDigest {
    pub channel_id: i64,
    pub user_id: i64,
    pub enabled: bool,
    /// JSON [`DigestSchedule`].
    pub schedule: String,
    pub max_posts: i64,
    pub covers_from: String,
    pub next_run_at: Option<String>,
    pub last_run_at: Option<String>,
    pub last_error: Option<String>,
    pub last_entry_id: Option<i64>,
}

impl ChannelDigest {
    pub fn schedule(&self) -> DigestSchedule {
        serde_json::from_str(&self.schedule).unwrap_or_default()
    }

    /// Waiting posts are shown one by one: the last attempt failed.
    pub fn fallback(&self) -> bool {
        self.enabled && self.last_error.is_some()
    }
}

/// Changes to a channel's digest settings; `None` keeps the current value.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct DigestPatch {
    pub enabled: Option<bool>,
    pub schedule: Option<DigestSchedule>,
    pub max_posts_per_digest: Option<i64>,
}

/// What a generated entry covers and how it was made (`entries.digest_meta`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DigestMeta {
    /// `channel`, `briefing` or `catchup`.
    pub kind: String,
    pub covered_ids: Vec<i64>,
    pub generated_at: String,
    pub model: Option<String>,
    /// The Feed a briefing or catch-up is about (`None`: all channels).
    #[serde(default)]
    pub feed_id: Option<i64>,
    #[serde(default)]
    pub overview: String,
    #[serde(default)]
    pub sections: Vec<DigestSection>,
    #[serde(default)]
    pub calls: i64,
    #[serde(default)]
    pub prompt_tokens: i64,
    #[serde(default)]
    pub completion_tokens: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DigestSection {
    pub title: String,
    #[serde(default)]
    pub summary: Option<String>,
    pub items: Vec<DigestPost>,
}

/// One covered post as a digest shows it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DigestPost {
    pub entry_id: i64,
    pub channel_id: i64,
    pub channel_title: String,
    pub title: String,
    pub url: String,
    /// The post's own summary; `None` for posts only listed.
    pub summary: Option<String>,
    /// Briefings and catch-ups: 1 for the top story.
    #[serde(default)]
    pub rank: Option<i64>,
}

/// A generated entry, ready to store.
#[derive(Debug, Clone)]
pub struct NewGeneratedEntry {
    pub channel_id: i64,
    pub title: String,
    pub content: String,
    pub url: String,
    pub meta: DigestMeta,
    /// Mark the covered posts as in this digest (channel digests only).
    pub mark_covered: bool,
}

/// A post that may go into a briefing or catch-up, with what ranks it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RankedPost {
    pub id: i64,
    pub channel_id: i64,
    pub channel_title: String,
    pub score: i64,
    pub engagement: Option<f64>,
    /// Channels that carried the same story (this one plus its duplicates).
    pub coverage: i64,
    /// How prominent the entry is (0 to 3; world news top stories are 2
    /// and 3).
    pub prominence: i64,
}

macro_rules! digest_columns {
    () => {
        "channel_id, user_id, enabled, schedule, max_posts, covers_from, next_run_at, \
         last_run_at, last_error, last_entry_id"
    };
}

fn bad(message: impl Into<String>) -> StoreError {
    StoreError::Conflict(message.into())
}

fn opt_format(t: Option<time::Timestamp>) -> Option<String> {
    t.map(time::format)
}

impl Store {
    pub async fn channel_digest(&self, channel_id: i64) -> Result<Option<ChannelDigest>> {
        Ok(sqlx::query_as::<_, ChannelDigest>(concat!(
            "SELECT ",
            digest_columns!(),
            " FROM channel_digests WHERE channel_id = ?"
        ))
        .bind(channel_id)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn channel_digests(&self, user_id: i64) -> Result<HashMap<i64, ChannelDigest>> {
        let rows = sqlx::query_as::<_, ChannelDigest>(concat!(
            "SELECT ",
            digest_columns!(),
            " FROM channel_digests WHERE user_id = ?"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|d| (d.channel_id, d)).collect())
    }

    /// Records a channel change for sync clients (its `digest` changed).
    async fn touch_channel(&self, user_id: i64, channel_id: i64) -> Result<()> {
        sqlx::query(
            "INSERT INTO changes (user_id, object_type, object_id, op) VALUES (?, 'channel', ?, 'upsert')",
        )
        .bind(user_id)
        .bind(channel_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Changes a channel's digest settings (creating them on first use).
    /// Turning digest mode on starts covering posts first seen in the last
    /// [`FIRST_DIGEST_HOURS`]; `error` is recorded as the state's error
    /// (e.g. no AI endpoint), which puts the channel in fallback.
    pub async fn set_channel_digest(
        &self,
        user_id: i64,
        channel: &Channel,
        patch: &DigestPatch,
        error: Option<&str>,
    ) -> Result<ChannelDigest> {
        let current = self.channel_digest(channel.id).await?;
        let schedule = patch
            .schedule
            .or_else(|| current.as_ref().map(ChannelDigest::schedule))
            .unwrap_or_default();
        schedule.validate().map_err(bad)?;
        let max_posts = patch
            .max_posts_per_digest
            .or(current.as_ref().map(|c| c.max_posts))
            .unwrap_or(DEFAULT_MAX_POSTS);
        if !(5..=100).contains(&max_posts) {
            return Err(bad("max_posts_per_digest must be 5 to 100"));
        }
        let was_on = current.as_ref().is_some_and(|c| c.enabled);
        let enabled = patch.enabled.unwrap_or(current.is_none() || was_on);
        let now = time::now();
        let covers_from = match &current {
            Some(c) if was_on => c.covers_from.clone(),
            _ => time::format(now - chrono::Duration::hours(FIRST_DIGEST_HOURS)),
        };
        let last_run = current
            .as_ref()
            .and_then(|c| c.last_run_at.as_deref())
            .and_then(time::parse);
        let next = if enabled {
            opt_format(schedule.next_run(now, last_run))
        } else {
            None
        };
        // A new error replaces the old; turning digest mode on again, or
        // changing it, clears an old one (the next run will tell).
        let last_error = error.map(str::to_owned);
        sqlx::query(
            "INSERT INTO channel_digests (channel_id, user_id, enabled, schedule, max_posts,
                 covers_from, next_run_at, last_error, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (channel_id) DO UPDATE SET enabled = excluded.enabled,
                 schedule = excluded.schedule, max_posts = excluded.max_posts,
                 covers_from = excluded.covers_from, next_run_at = excluded.next_run_at,
                 last_error = excluded.last_error, updated_at = excluded.updated_at",
        )
        .bind(channel.id)
        .bind(user_id)
        .bind(enabled)
        .bind(serde_json::to_string(&schedule).unwrap_or_default())
        .bind(max_posts)
        .bind(&covers_from)
        .bind(next)
        .bind(last_error)
        .bind(time::format(now))
        .execute(&self.pool)
        .await?;
        self.touch_channel(user_id, channel.id).await?;
        self.channel_digest(channel.id)
            .await?
            .ok_or(StoreError::NotFound)
    }

    /// Turns digest mode off (settings are kept for next time).
    pub async fn disable_channel_digest(&self, user_id: i64, channel_id: i64) -> Result<()> {
        let done = sqlx::query(
            "UPDATE channel_digests SET enabled = 0, next_run_at = NULL, updated_at = ?
             WHERE channel_id = ? AND user_id = ?",
        )
        .bind(time::now_string())
        .bind(channel_id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        if done.rows_affected() > 0 {
            self.touch_channel(user_id, channel_id).await?;
        }
        Ok(())
    }

    /// Enabled digests whose time has come, plus every enabled
    /// `every_posts` digest (the caller checks how many posts wait).
    pub async fn due_channel_digests(&self) -> Result<Vec<ChannelDigest>> {
        Ok(sqlx::query_as::<_, ChannelDigest>(concat!(
            "SELECT ",
            digest_columns!(),
            " FROM channel_digests
             WHERE enabled = 1
               AND channel_id IN (SELECT id FROM channels WHERE disabled = 0)
               AND ((next_run_at IS NOT NULL AND next_run_at <= ?)
                                    OR json_extract(schedule, '$.type') = 'every_posts')
             ORDER BY next_run_at"
        ))
        .bind(time::now_string())
        .fetch_all(&self.pool)
        .await?)
    }

    /// Posts of a channel waiting for its next digest, oldest first.
    pub async fn pending_digest_posts(
        &self,
        channel_id: i64,
        covers_from: &str,
        limit: i64,
    ) -> Result<Vec<i64>> {
        let rows: Vec<(i64,)> = sqlx::query_as(
            "SELECT id FROM entries
             WHERE channel_id = ? AND digest_meta IS NULL AND in_digest IS NULL
               AND status != 'removed' AND created_at >= ?
             ORDER BY created_at, id LIMIT ?",
        )
        .bind(channel_id)
        .bind(covers_from)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|(id,)| id).collect())
    }

    /// How many posts wait for a digest, per channel in digest mode.
    pub async fn pending_digest_counts(&self, user_id: i64) -> Result<HashMap<i64, i64>> {
        let rows: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT e.channel_id, count(*) FROM entries e
             JOIN channel_digests d ON d.channel_id = e.channel_id AND d.enabled = 1
             WHERE e.user_id = ? AND e.digest_meta IS NULL AND e.in_digest IS NULL
               AND e.status != 'removed' AND e.created_at >= d.covers_from
             GROUP BY e.channel_id",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    /// Records a run: the newest digest's entry on success, the error
    /// otherwise, and when to run next.
    pub async fn finish_channel_digest_run(
        &self,
        channel_id: i64,
        entry_id: Option<i64>,
        error: Option<&str>,
        next_run_at: Option<&str>,
    ) -> Result<()> {
        let row: Option<(i64,)> = sqlx::query_as(
            "UPDATE channel_digests SET last_run_at = ?, last_error = ?,
                    last_entry_id = COALESCE(?, last_entry_id),
                    next_run_at = CASE WHEN enabled = 1 THEN ? ELSE NULL END, updated_at = ?
             WHERE channel_id = ? RETURNING user_id",
        )
        .bind(time::now_string())
        .bind(error)
        .bind(entry_id)
        .bind(next_run_at)
        .bind(time::now_string())
        .bind(channel_id)
        .fetch_optional(&self.pool)
        .await?;
        if let Some((user_id,)) = row {
            self.touch_channel(user_id, channel_id).await?;
        }
        Ok(())
    }

    /// Stores a digest, briefing or catch-up as an unread entry of its
    /// channel. For a channel digest the covered posts point at it (and are
    /// sent to sync clients again).
    pub async fn add_generated_entry(
        &self,
        user_id: i64,
        new: &NewGeneratedEntry,
    ) -> Result<Entry> {
        let now = time::now_string();
        let meta = serde_json::to_string(&new.meta).unwrap_or_default();
        let first = new.meta.covered_ids.first().copied().unwrap_or(0);
        let mut tx = self.begin_write().await?;
        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO entries (user_id, channel_id, guid, url, title, content, published_at,
                                  created_at, changed_at, ai_state, skip_ai, digest_meta)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'skipped', 1, ?) RETURNING id",
        )
        .bind(user_id)
        .bind(new.channel_id)
        .bind(format!("sluice-{}:{now}:{first}", new.meta.kind))
        .bind(&new.url)
        .bind(&new.title)
        .bind(&new.content)
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .bind(meta)
        .fetch_one(&mut *tx)
        .await?;
        if new.mark_covered && !new.meta.covered_ids.is_empty() {
            for chunk in new.meta.covered_ids.chunks(500) {
                let mut qb = QueryBuilder::<Sqlite>::new("UPDATE entries SET in_digest = ");
                qb.push_bind(id).push(", changed_at = ").push_bind(&now);
                qb.push(" WHERE user_id = ").push_bind(user_id);
                qb.push(" AND channel_id = ").push_bind(new.channel_id);
                qb.push(" AND id IN (");
                let mut sep = qb.separated(", ");
                for c in chunk {
                    sep.push_bind(*c);
                }
                qb.push(")");
                qb.build().execute(&mut *tx).await?;
                let mut qb = QueryBuilder::<Sqlite>::new(
                    "INSERT INTO changes (user_id, object_type, object_id, op) ",
                );
                qb.push_values(chunk, |mut b, c| {
                    b.push_bind(user_id)
                        .push_bind("entry")
                        .push_bind(*c)
                        .push_bind("upsert");
                });
                qb.build().execute(&mut *tx).await?;
            }
        }
        tx.commit().await?;
        self.entry(user_id, id).await
    }

    /// The covered posts of a digest, briefing or catch-up entry.
    pub async fn covered_ids(&self, user_id: i64, entry_id: i64) -> Result<Vec<i64>> {
        let entry = self.entry(user_id, entry_id).await?;
        let meta: DigestMeta = entry
            .digest_meta
            .as_deref()
            .and_then(|m| serde_json::from_str(m).ok())
            .ok_or_else(|| bad("this entry isn't a digest"))?;
        Ok(meta.covered_ids)
    }

    /// Posts first seen at or after `since` in `channels` (every regular
    /// channel when `None`), visible and not themselves generated, with
    /// what ranks them, best first; at most `limit`. With `unread_only`,
    /// unread posts only and channel digests stand in for the posts they
    /// cover.
    pub async fn ranked_posts(
        &self,
        user_id: i64,
        channels: Option<&[i64]>,
        since: Option<&str>,
        unread_only: bool,
        limit: i64,
    ) -> Result<Vec<RankedPost>> {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "SELECT e.id, e.channel_id,
                    COALESCE(NULLIF(c.title, ''), c.site_url, c.feed_url) AS channel_title,
                    e.score, e.engagement,
                    1 + (SELECT count(*) FROM entries d WHERE d.duplicate_of = e.id) AS coverage,
                    e.prominence
             FROM entries e JOIN channels c ON c.id = e.channel_id
             WHERE e.user_id = ",
        );
        qb.push_bind(user_id);
        qb.push(" AND c.kind = ").push_bind(REGULAR_KIND);
        qb.push(" AND e.status != 'removed'");
        if unread_only {
            qb.push(" AND e.status = 'unread' AND e.in_digest IS NULL");
        } else {
            qb.push(" AND e.digest_meta IS NULL");
        }
        if let Some(since) = since {
            qb.push(" AND e.created_at >= ").push_bind(since.to_owned());
        }
        if let Some(ids) = channels {
            if ids.is_empty() {
                qb.push(" AND 0");
            } else {
                qb.push(" AND e.channel_id IN (");
                let mut sep = qb.separated(", ");
                for id in ids {
                    sep.push_bind(*id);
                }
                qb.push(")");
            }
        }
        qb.push(
            " ORDER BY e.prominence DESC, coverage DESC, e.score DESC, COALESCE(e.engagement, 0) DESC,
                       e.created_at DESC LIMIT ",
        )
        .push_bind(limit);
        Ok(qb.build_query_as().fetch_all(&self.pool).await?)
    }

    /// When something in these channels was last marked read (the newest
    /// `changed_at` of a read entry), and how many of their posts are
    /// unread (posts in a channel digest not counted).
    pub async fn read_activity(
        &self,
        user_id: i64,
        channels: &[i64],
    ) -> Result<(Option<String>, i64, Option<String>)> {
        if channels.is_empty() {
            return Ok((None, 0, None));
        }
        let mut qb = QueryBuilder::<Sqlite>::new(
            "SELECT max(CASE WHEN status = 'read' THEN changed_at END),
                    count(CASE WHEN status = 'unread' AND in_digest IS NULL THEN 1 END),
                    min(CASE WHEN status = 'unread' AND in_digest IS NULL THEN created_at END)
             FROM entries WHERE user_id = ",
        );
        qb.push_bind(user_id).push(" AND channel_id IN (");
        let mut sep = qb.separated(", ");
        for id in channels {
            sep.push_bind(*id);
        }
        qb.push(")");
        Ok(qb.build_query_as().fetch_one(&self.pool).await?)
    }

    /// The newest unread catch-up for a Feed written at or after `since`.
    pub async fn current_catchup(
        &self,
        user_id: i64,
        channel_id: i64,
        feed_id: i64,
        since: &str,
    ) -> Result<Option<Entry>> {
        let row: Option<(i64,)> = sqlx::query_as(
            "SELECT id FROM entries
             WHERE user_id = ? AND channel_id = ? AND status = 'unread' AND created_at >= ?
               AND json_extract(digest_meta, '$.feed_id') = ?
             ORDER BY id DESC LIMIT 1",
        )
        .bind(user_id)
        .bind(channel_id)
        .bind(since)
        .bind(feed_id)
        .fetch_optional(&self.pool)
        .await?;
        match row {
            Some((id,)) => Ok(Some(self.entry(user_id, id).await?)),
            None => Ok(None),
        }
    }

    /// The user's AI channels of a type (briefing or catchup).
    pub async fn ai_channels(&self, user_id: i64, channel_type: &str) -> Result<Vec<Channel>> {
        Ok(self
            .channels(user_id)
            .await?
            .into_iter()
            .filter(|c| c.kind == DIGEST_KIND && c.channel_type == channel_type)
            .collect())
    }

    /// Adds an AI channel (`kind: digest`, never fetched).
    pub async fn create_ai_channel(
        &self,
        user_id: i64,
        url: &str,
        title: &str,
        channel_type: &str,
        config: &serde_json::Value,
    ) -> Result<Channel> {
        sqlx::query(
            "INSERT INTO channels (user_id, feed_url, title, kind, channel_type, config)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(user_id)
        .bind(url)
        .bind(title)
        .bind(DIGEST_KIND)
        .bind(channel_type)
        .bind(config.to_string())
        .execute(&self.pool)
        .await
        .map_err(|e| StoreError::unique(e, "you already have this channel"))?;
        self.channel_by_url(user_id, url)
            .await?
            .ok_or(StoreError::NotFound)
    }

    /// Replaces an AI channel's config (and its address).
    pub async fn set_ai_channel_config(
        &self,
        user_id: i64,
        id: i64,
        url: &str,
        config: &serde_json::Value,
    ) -> Result<Channel> {
        sqlx::query("UPDATE channels SET config = ?, feed_url = ? WHERE id = ? AND user_id = ?")
            .bind(config.to_string())
            .bind(url)
            .bind(id)
            .bind(user_id)
            .execute(&self.pool)
            .await
            .map_err(|e| StoreError::unique(e, "you already have this channel"))?;
        self.channel(user_id, id).await
    }

    /// Schedule state for a briefing channel: a daily schedule at its hour.
    pub async fn set_briefing_schedule(
        &self,
        user_id: i64,
        channel: &Channel,
        hour: i64,
        utc_offset_minutes: i64,
        enabled: bool,
    ) -> Result<ChannelDigest> {
        let patch = DigestPatch {
            enabled: Some(enabled),
            schedule: Some(DigestSchedule::Daily {
                hour,
                utc_offset_minutes,
            }),
            max_posts_per_digest: None,
        };
        let current = self.channel_digest(channel.id).await?;
        let digest = self
            .set_channel_digest(user_id, channel, &patch, None)
            .await?;
        // Keep an error until the next run says otherwise.
        if let Some(error) = current.and_then(|c| c.last_error) {
            sqlx::query("UPDATE channel_digests SET last_error = ? WHERE channel_id = ?")
                .bind(error)
                .bind(channel.id)
                .execute(&self.pool)
                .await?;
        }
        Ok(digest)
    }

    // ---- the old digest jobs -------------------------------------------------

    /// Migrates every old digest job not migrated yet (see
    /// [`Store::migrate_legacy_digest`]). Run at startup; a job that fails
    /// is logged and tried again next time.
    pub async fn migrate_legacy_digests(&self) -> Result<usize> {
        let mut done = 0;
        for d in self.unmigrated_digests().await? {
            match self.migrate_legacy_digest(&d).await {
                Ok(to) => {
                    tracing::info!(
                        digest_id = d.id,
                        to = to.type_name(),
                        channel_id = to.channel_id(),
                        "old digest migrated"
                    );
                    done += 1;
                }
                Err(e) => {
                    tracing::warn!(digest_id = d.id, error = %e, "could not migrate old digest")
                }
            }
        }
        Ok(done)
    }

    /// Turns an old digest job into its equivalent: digest mode on its
    /// channel (`channel` scope, and `hackernews` when the user has a
    /// Hacker News channel), else a briefing channel for its Feed or for
    /// all channels. A channel that already has digest settings keeps
    /// them; a briefing that exists for the scope is reused.
    pub async fn migrate_legacy_digest(&self, d: &Digest) -> Result<MigratedTo> {
        if let Some(id) = self.digest_migrated_to(d.id).await?
            && let Ok(channel) = self.channel(d.user_id, id).await
        {
            return Ok(if channel.kind == DIGEST_KIND {
                MigratedTo::Briefing(id)
            } else {
                MigratedTo::ChannelDigest(id)
            });
        }
        let target = match d.scope.as_str() {
            "channel" => match d.channel_id {
                Some(id) => self.channel(d.user_id, id).await.ok(),
                None => None,
            },
            "hackernews" => self.hackernews_channel(d.user_id).await?,
            _ => None,
        }
        .filter(|c| c.kind == REGULAR_KIND);
        let to = match target {
            Some(channel) => {
                if self.channel_digest(channel.id).await?.is_none() {
                    let offset = d.utc_offset_minutes.clamp(-14 * 60, 14 * 60);
                    let schedule = if d.every_days <= 1 {
                        DigestSchedule::Daily {
                            hour: d.hour.clamp(0, 23),
                            utc_offset_minutes: offset,
                        }
                    } else {
                        DigestSchedule::EveryHours {
                            hours: (24 * d.every_days).min(168),
                            utc_offset_minutes: offset,
                        }
                    };
                    let patch = DigestPatch {
                        enabled: Some(d.enabled),
                        schedule: Some(schedule),
                        max_posts_per_digest: Some(d.max_items.clamp(5, 100)),
                    };
                    self.set_channel_digest(d.user_id, &channel, &patch, None)
                        .await?;
                }
                MigratedTo::ChannelDigest(channel.id)
            }
            None => {
                let feed_id = if d.scope == "feed" { d.feed_id } else { None };
                let url = briefing_url(feed_id);
                let channel = match self.channel_by_url(d.user_id, &url).await? {
                    Some(c) => c,
                    None => {
                        let config = serde_json::json!({
                            "feed_id": feed_id,
                            "hour": d.hour.clamp(0, 23),
                            "utc_offset_minutes": d.utc_offset_minutes.clamp(-14 * 60, 14 * 60),
                            "max_posts": BRIEFING_MAX_POSTS,
                        });
                        let title = if d.name.trim().is_empty() {
                            "Morning briefing"
                        } else {
                            d.name.trim()
                        };
                        let c = self
                            .create_ai_channel(d.user_id, &url, title, BRIEFING_TYPE, &config)
                            .await?;
                        self.set_briefing_schedule(
                            d.user_id,
                            &c,
                            d.hour.clamp(0, 23),
                            d.utc_offset_minutes.clamp(-14 * 60, 14 * 60),
                            d.enabled,
                        )
                        .await?;
                        c
                    }
                };
                MigratedTo::Briefing(channel.id)
            }
        };
        self.set_digest_migrated_to(d.id, to.channel_id()).await?;
        Ok(to)
    }

    /// The channel an old digest job became, if it was migrated.
    pub async fn digest_migrated_to(&self, digest_id: i64) -> Result<Option<i64>> {
        let row: Option<(Option<i64>,)> =
            sqlx::query_as("SELECT migrated_channel_id FROM digests WHERE id = ?")
                .bind(digest_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.and_then(|(c,)| c))
    }

    pub async fn set_digest_migrated_to(&self, digest_id: i64, channel_id: i64) -> Result<()> {
        sqlx::query("UPDATE digests SET migrated_channel_id = ?, next_run_at = NULL WHERE id = ?")
            .bind(channel_id)
            .bind(digest_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Old digest jobs not migrated yet, across all users.
    pub async fn unmigrated_digests(&self) -> Result<Vec<Digest>> {
        let ids: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT id, user_id FROM digests WHERE migrated_channel_id IS NULL ORDER BY id",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(ids.len());
        for (id, user_id) in ids {
            out.push(self.digest(user_id, id).await?);
        }
        Ok(out)
    }

    /// A user's Hacker News channel: the first `hackernews` channel, else
    /// a feed from news.ycombinator.com or hnrss.org.
    pub async fn hackernews_channel(&self, user_id: i64) -> Result<Option<Channel>> {
        let channels = self.channels(user_id).await?;
        let mut regular: Vec<Channel> = channels
            .into_iter()
            .filter(|c| c.kind == REGULAR_KIND)
            .collect();
        regular.sort_by_key(|c| c.id);
        if let Some(c) = regular.iter().find(|c| c.channel_type == "hackernews") {
            return Ok(Some(c.clone()));
        }
        Ok(regular.into_iter().find(|c| {
            let host = c
                .feed_url
                .split("://")
                .nth(1)
                .and_then(|rest| rest.split(['/', '?', '#', ':']).next())
                .unwrap_or_default()
                .to_ascii_lowercase();
            host == "news.ycombinator.com" || host == "hnrss.org" || host.ends_with(".hnrss.org")
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> time::Timestamp {
        time::parse(s).unwrap()
    }

    #[test]
    fn schedules() {
        let now = at("2026-12-22T15:30:00Z");
        // 07:00 in UTC-6 is 13:00 UTC: already past today, so tomorrow.
        let daily = DigestSchedule::Daily {
            hour: 7,
            utc_offset_minutes: -360,
        };
        assert_eq!(
            daily.next_run(now, None).map(time::format).as_deref(),
            Some("2026-12-23T13:00:00.000Z")
        );
        let evening = DigestSchedule::Daily {
            hour: 18,
            utc_offset_minutes: 0,
        };
        assert_eq!(
            evening
                .next_run(now, Some(now))
                .map(time::format)
                .as_deref(),
            Some("2026-12-22T18:00:00.000Z")
        );
        // Every 6 hours: from the last run; never in the past.
        let six = DigestSchedule::EveryHours {
            hours: 6,
            utc_offset_minutes: 0,
        };
        assert_eq!(
            six.next_run(now, Some(at("2026-12-22T12:00:00Z")))
                .map(time::format)
                .as_deref(),
            Some("2026-12-22T18:00:00.000Z")
        );
        assert_eq!(
            six.next_run(now, Some(at("2026-12-20T00:00:00Z")))
                .map(time::format)
                .as_deref(),
            Some("2026-12-22T21:30:00.000Z")
        );
        // Every N posts: no clock.
        let posts = DigestSchedule::EveryPosts {
            count: 10,
            utc_offset_minutes: 0,
        };
        assert_eq!(posts.next_run(now, None), None);
        // Wire format and limits.
        let parsed: DigestSchedule =
            serde_json::from_str(r#"{"type": "every_posts", "count": 5}"#).unwrap();
        assert_eq!(
            parsed,
            DigestSchedule::EveryPosts {
                count: 5,
                utc_offset_minutes: 0
            }
        );
        assert!(
            DigestSchedule::EveryHours {
                hours: 0,
                utc_offset_minutes: 0
            }
            .validate()
            .is_err()
        );
        assert!(
            DigestSchedule::Daily {
                hour: 7,
                utc_offset_minutes: 900
            }
            .validate()
            .is_err()
        );
    }
}
