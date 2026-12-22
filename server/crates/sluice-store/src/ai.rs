//! Storage for AI features: settings, triage verdicts, feedback, usage and digests.

use serde::{Deserialize, Serialize};
use sluice_core::time;
use sqlx::{QueryBuilder, Sqlite};

use crate::{Channel, DIGEST_KIND, Entry, Result, Store, StoreError};

/// Fetch URL of each user's "Digests" channel. Never fetched.
pub const DIGEST_CHANNEL_URL: &str = "sluice:digests";

/// A user's AI settings as stored. `None` fields fall back to the server's
/// environment defaults.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, sqlx::FromRow)]
pub struct AiSettings {
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub triage_model: Option<String>,
    pub summary_model: Option<String>,
    pub digest_model: Option<String>,
    pub triage_mode: String,
    pub hide_confidence: f64,
    pub auto_summary_words: i64,
    pub daily_call_limit: i64,
    pub triage_since: Option<String>,
}

impl AiSettings {
    pub fn defaults() -> Self {
        Self {
            triage_mode: "off".into(),
            hide_confidence: 0.8,
            daily_call_limit: 2000,
            ..Self::default()
        }
    }
}

/// An entry waiting for triage, with what the worker needs to decide.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct TriageCandidate {
    pub id: i64,
    pub channel_id: i64,
    pub channel_title: String,
    pub title: String,
    pub url: String,
    pub content: String,
    pub content_hash: Option<String>,
    /// off, flag or hide, after the channel's override (see
    /// [`Store::triage_candidates`]).
    pub mode: String,
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Feedback {
    pub title: String,
    pub verdict: String,
}

#[derive(Debug, Clone, Default, Serialize, sqlx::FromRow)]
pub struct Usage {
    pub day: String,
    pub calls: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Digest {
    pub id: i64,
    pub name: String,
    pub scope: String,
    /// The Feed of a `feed` digest.
    pub feed_id: Option<i64>,
    /// The channel of a `channel` digest.
    pub channel_id: Option<i64>,
    pub window_hours: i64,
    pub hour: i64,
    pub utc_offset_minutes: i64,
    pub every_days: i64,
    pub max_items: i64,
    pub min_points: i64,
    pub enabled: bool,
    pub next_run_at: Option<String>,
    pub last_run_at: Option<String>,
    pub last_error: Option<String>,
    pub last_entry_id: Option<i64>,
    pub created_at: String,
    #[serde(skip)]
    pub user_id: i64,
}

/// Fields for creating or changing a digest; `None` keeps the current value
/// (or the default, when creating).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct DigestInput {
    pub name: Option<String>,
    pub scope: Option<String>,
    pub feed_id: Option<i64>,
    pub channel_id: Option<i64>,
    pub window_hours: Option<i64>,
    pub hour: Option<i64>,
    pub utc_offset_minutes: Option<i64>,
    pub every_days: Option<i64>,
    pub max_items: Option<i64>,
    pub min_points: Option<i64>,
    pub enabled: Option<bool>,
}

/// A generated digest, ready to store as an entry.
#[derive(Debug, Clone)]
pub struct NewDigestEntry {
    pub title: String,
    pub content: String,
    /// Where the title links to (a Hacker News front page, say); empty for none.
    pub url: String,
}

macro_rules! digest_columns {
    () => {
        "id, name, scope, feed_id, channel_id, window_hours, hour, utc_offset_minutes, \
         every_days, max_items, min_points, enabled, next_run_at, last_run_at, last_error, \
         last_entry_id, created_at, user_id"
    };
}

pub const VERDICTS: [&str; 3] = ["keep", "ad", "low_value"];
pub const TRIAGE_MODES: [&str; 3] = ["off", "flag", "hide"];
pub const DIGEST_SCOPES: [&str; 4] = ["all", "feed", "channel", "hackernews"];

/// The next time a digest should run after `after`: its local hour, at
/// least `every_days` days after the last run (when there was one).
pub fn next_digest_run(d: &Digest, after: time::Timestamp, ran: bool) -> String {
    let offset = chrono::Duration::minutes(d.utc_offset_minutes);
    let local = after + offset;
    let mut day = local.date_naive();
    if ran {
        day += chrono::Duration::days(d.every_days.max(1));
    }
    let hour = u32::try_from(d.hour.clamp(0, 23)).unwrap_or(7);
    loop {
        let candidate = day
            .and_hms_opt(hour, 0, 0)
            .map(|t| t.and_utc() - offset)
            .unwrap_or(after);
        if candidate > after {
            return time::format(candidate);
        }
        day += chrono::Duration::days(1);
    }
}

impl Store {
    pub async fn ai_settings(&self, user_id: i64) -> Result<AiSettings> {
        Ok(sqlx::query_as::<_, AiSettings>(
            "SELECT base_url, api_key, triage_model, summary_model, digest_model, triage_mode,
                    hide_confidence, auto_summary_words, daily_call_limit, triage_since
             FROM ai_settings WHERE user_id = ?",
        )
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?
        .unwrap_or_else(AiSettings::defaults))
    }

    /// Stores settings. Turning triage on (from off) starts it from now, so
    /// the backlog isn't classified all at once.
    pub async fn set_ai_settings(&self, user_id: i64, s: &AiSettings) -> Result<AiSettings> {
        if !TRIAGE_MODES.contains(&s.triage_mode.as_str()) {
            return Err(StoreError::Conflict(format!(
                "triage_mode must be one of {}",
                TRIAGE_MODES.join(", ")
            )));
        }
        if !(0.0..=1.0).contains(&s.hide_confidence) {
            return Err(StoreError::Conflict(
                "hide_confidence must be between 0 and 1".into(),
            ));
        }
        if s.auto_summary_words < 0 || s.daily_call_limit < 0 {
            return Err(StoreError::Conflict("counts can't be negative".into()));
        }
        let old = self.ai_settings(user_id).await?;
        let now = time::now_string();
        let since = match &old.triage_since {
            Some(since) => since.clone(),
            None => now.clone(),
        };
        sqlx::query(
            "INSERT INTO ai_settings (user_id, base_url, api_key, triage_model, summary_model,
                 digest_model, triage_mode, hide_confidence, auto_summary_words, daily_call_limit,
                 triage_since, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (user_id) DO UPDATE SET base_url = excluded.base_url,
                 api_key = excluded.api_key, triage_model = excluded.triage_model,
                 summary_model = excluded.summary_model, digest_model = excluded.digest_model,
                 triage_mode = excluded.triage_mode, hide_confidence = excluded.hide_confidence,
                 auto_summary_words = excluded.auto_summary_words,
                 daily_call_limit = excluded.daily_call_limit,
                 triage_since = excluded.triage_since, updated_at = excluded.updated_at",
        )
        .bind(user_id)
        .bind(&s.base_url)
        .bind(&s.api_key)
        .bind(&s.triage_model)
        .bind(&s.summary_model)
        .bind(&s.digest_model)
        .bind(&s.triage_mode)
        .bind(s.hide_confidence)
        .bind(s.auto_summary_words)
        .bind(s.daily_call_limit)
        .bind(since)
        .bind(now)
        .execute(&self.pool)
        .await?;
        self.ai_settings(user_id).await
    }

    pub async fn user_ids(&self) -> Result<Vec<i64>> {
        let rows: Vec<(i64,)> = sqlx::query_as("SELECT id FROM users ORDER BY id")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().map(|(id,)| id).collect())
    }

    /// New entries not yet looked at by the AI, oldest first. `default_mode`
    /// applies to channels without their own setting. Entries are triaged
    /// once, for every Feed: when the channel's mode is `off` but a Feed it
    /// is in asks for `flag` or `hide`, the entry is classified as `flag`
    /// (verdict recorded, nothing hidden), so that Feed can act on it.
    pub async fn triage_candidates(
        &self,
        user_id: i64,
        since: &str,
        default_mode: &str,
        limit: i64,
    ) -> Result<Vec<TriageCandidate>> {
        Ok(sqlx::query_as::<_, TriageCandidate>(
            "SELECT e.id, e.channel_id,
                    COALESCE(NULLIF(c.title, ''), c.site_url, c.feed_url) AS channel_title,
                    e.title, e.url, e.content, e.content_hash,
                    CASE WHEN COALESCE(c.ai_triage, ?) = 'off'
                              AND EXISTS (SELECT 1 FROM feed_channels fc
                                          WHERE fc.channel_id = c.id AND fc.ai_triage IN ('flag', 'hide'))
                         THEN 'flag'
                         ELSE COALESCE(c.ai_triage, ?) END AS mode,
                    e.summary
             FROM entries e JOIN channels c ON c.id = e.channel_id
             WHERE e.user_id = ? AND e.ai_state IS NULL AND e.created_at >= ?
               AND e.status != 'removed' AND e.skip_ai = 0 AND c.kind = 'feed'
             ORDER BY e.id LIMIT ?",
        )
        .bind(default_mode)
        .bind(default_mode)
        .bind(user_id)
        .bind(since)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Stores a verdict. With `hide`, the entry also moves to the Filtered
    /// bin, unless the user already acted on it (read, starred or saved).
    pub async fn set_ai_verdict(
        &self,
        id: i64,
        verdict: &str,
        confidence: f64,
        reason: &str,
        hide: Option<&str>,
    ) -> Result<bool> {
        let now = time::now_string();
        let mut tx = self.begin_write().await?;
        sqlx::query(
            "UPDATE entries SET ai_state = 'done', ai_verdict = ?, ai_confidence = ?, ai_reason = ?,
                    changed_at = ?
             WHERE id = ?",
        )
        .bind(verdict)
        .bind(confidence)
        .bind(reason)
        .bind(&now)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        let mut hidden = false;
        if let Some(filtered_reason) = hide {
            hidden = sqlx::query(
                "UPDATE entries SET status = 'removed', filtered_reason = ?
                 WHERE id = ? AND status = 'unread' AND starred = 0 AND saved_at IS NULL
                   AND filtered_reason IS NULL",
            )
            .bind(filtered_reason)
            .bind(id)
            .execute(&mut *tx)
            .await?
            .rows_affected()
                > 0;
        }
        tx.commit().await?;
        Ok(hidden)
    }

    /// Marks an entry as handled without a verdict: `skipped` or `failed`.
    pub async fn set_ai_state(&self, id: i64, state: &str) -> Result<()> {
        sqlx::query("UPDATE entries SET ai_state = ? WHERE id = ?")
            .bind(state)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Counts a failed attempt; after `max` the entry is given up on.
    pub async fn ai_attempt_failed(&self, id: i64, max: i64) -> Result<()> {
        sqlx::query(
            "UPDATE entries SET ai_attempts = ai_attempts + 1,
                    ai_state = CASE WHEN ai_attempts + 1 >= ? THEN 'failed' ELSE ai_state END
             WHERE id = ?",
        )
        .bind(max)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn cached_verdict(&self, hash: &str) -> Result<Option<(String, f64, String)>> {
        Ok(sqlx::query_as(
            "SELECT verdict, confidence, reason FROM ai_verdicts WHERE content_hash = ?",
        )
        .bind(hash)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn cache_verdict(
        &self,
        hash: &str,
        verdict: &str,
        confidence: f64,
        reason: &str,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO ai_verdicts (content_hash, verdict, confidence, reason) VALUES (?, ?, ?, ?)
             ON CONFLICT (content_hash) DO UPDATE SET verdict = excluded.verdict,
                 confidence = excluded.confidence, reason = excluded.reason",
        )
        .bind(hash)
        .bind(verdict)
        .bind(confidence)
        .bind(reason)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Records the user's own verdict on an entry; the latest one counts.
    pub async fn add_feedback(&self, user_id: i64, entry: &Entry, verdict: &str) -> Result<()> {
        if !VERDICTS.contains(&verdict) {
            return Err(StoreError::Conflict(format!(
                "verdict must be one of {}",
                VERDICTS.join(", ")
            )));
        }
        sqlx::query(
            "INSERT INTO ai_feedback (user_id, channel_id, entry_id, title, verdict) VALUES (?, ?, ?, ?, ?)
             ON CONFLICT (user_id, entry_id) DO UPDATE SET verdict = excluded.verdict,
                 created_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
        )
        .bind(user_id)
        .bind(entry.channel_id)
        .bind(entry.id)
        .bind(&entry.title)
        .bind(verdict)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The most recent corrections for a channel, newest first.
    pub async fn feedback_examples(&self, channel_id: i64, limit: i64) -> Result<Vec<Feedback>> {
        Ok(sqlx::query_as(
            "SELECT title, verdict FROM ai_feedback WHERE channel_id = ? ORDER BY created_at DESC, id DESC LIMIT ?",
        )
        .bind(channel_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn record_ai_usage(
        &self,
        user_id: i64,
        prompt_tokens: i64,
        completion_tokens: i64,
    ) -> Result<()> {
        let day = &time::now_string()[..10];
        sqlx::query(
            "INSERT INTO ai_usage (user_id, day, calls, prompt_tokens, completion_tokens) VALUES (?, ?, 1, ?, ?)
             ON CONFLICT (user_id, day) DO UPDATE SET calls = calls + 1,
                 prompt_tokens = prompt_tokens + excluded.prompt_tokens,
                 completion_tokens = completion_tokens + excluded.completion_tokens",
        )
        .bind(user_id)
        .bind(day)
        .bind(prompt_tokens)
        .bind(completion_tokens)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Daily usage for the last `days` days, newest first.
    pub async fn ai_usage(&self, user_id: i64, days: i64) -> Result<Vec<Usage>> {
        Ok(sqlx::query_as(
            "SELECT day, calls, prompt_tokens, completion_tokens FROM ai_usage
             WHERE user_id = ? ORDER BY day DESC LIMIT ?",
        )
        .bind(user_id)
        .bind(days)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn ai_calls_today(&self, user_id: i64) -> Result<i64> {
        let day = &time::now_string()[..10];
        let row: Option<(i64,)> =
            sqlx::query_as("SELECT calls FROM ai_usage WHERE user_id = ? AND day = ?")
                .bind(user_id)
                .bind(day)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map_or(0, |(n,)| n))
    }

    pub async fn set_summary(&self, id: i64, summary: &str) -> Result<()> {
        sqlx::query("UPDATE entries SET summary = ?, changed_at = ? WHERE id = ?")
            .bind(summary)
            .bind(time::now_string())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    // ---- digests ---------------------------------------------------------------

    pub async fn digests(&self, user_id: i64) -> Result<Vec<Digest>> {
        Ok(sqlx::query_as::<_, Digest>(concat!(
            "SELECT ",
            digest_columns!(),
            " FROM digests WHERE user_id = ? ORDER BY id"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn digest(&self, user_id: i64, id: i64) -> Result<Digest> {
        sqlx::query_as::<_, Digest>(concat!(
            "SELECT ",
            digest_columns!(),
            " FROM digests WHERE id = ? AND user_id = ?"
        ))
        .bind(id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StoreError::NotFound)
    }

    async fn check_digest(&self, user_id: i64, d: &Digest) -> Result<()> {
        let bad = |m: &str| Err(StoreError::Conflict(m.to_owned()));
        if d.name.trim().is_empty() {
            return bad("name can't be empty");
        }
        if !DIGEST_SCOPES.contains(&d.scope.as_str()) {
            return bad("scope must be all, feed, channel or hackernews");
        }
        match d.scope.as_str() {
            "feed" => match d.feed_id {
                Some(id) => {
                    self.feed(user_id, id).await?;
                }
                None => return bad("a feed digest needs feed_id"),
            },
            "channel" => match d.channel_id {
                Some(id) => {
                    self.channel(user_id, id).await?;
                }
                None => return bad("a channel digest needs channel_id"),
            },
            _ => {}
        }
        if !(1..=24 * 31).contains(&d.window_hours) {
            return bad("window_hours must be between 1 and 744");
        }
        if !(0..=23).contains(&d.hour) || d.every_days < 1 || d.every_days > 31 {
            return bad("hour must be 0 to 23 and every_days 1 to 31");
        }
        if d.utc_offset_minutes.abs() > 14 * 60 {
            return bad("utc_offset_minutes is out of range");
        }
        if !(1..=100).contains(&d.max_items) || d.min_points < 0 {
            return bad("max_items must be 1 to 100");
        }
        Ok(())
    }

    pub async fn create_digest(&self, user_id: i64, input: DigestInput) -> Result<Digest> {
        let mut d = Digest {
            id: 0,
            name: input.name.unwrap_or_default(),
            scope: input.scope.unwrap_or_else(|| "all".into()),
            feed_id: input.feed_id,
            channel_id: input.channel_id,
            window_hours: input.window_hours.unwrap_or(24),
            hour: input.hour.unwrap_or(7),
            utc_offset_minutes: input.utc_offset_minutes.unwrap_or(0),
            every_days: input.every_days.unwrap_or(1),
            max_items: input.max_items.unwrap_or(25),
            min_points: input.min_points.unwrap_or(100),
            enabled: input.enabled.unwrap_or(true),
            next_run_at: None,
            last_run_at: None,
            last_error: None,
            last_entry_id: None,
            created_at: String::new(),
            user_id,
        };
        self.check_digest(user_id, &d).await?;
        d.next_run_at = Some(next_digest_run(&d, time::now(), false));
        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO digests (user_id, name, scope, feed_id, channel_id, window_hours, hour,
                 utc_offset_minutes, every_days, max_items, min_points, enabled, next_run_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
        )
        .bind(user_id)
        .bind(d.name.trim())
        .bind(&d.scope)
        .bind(d.feed_id)
        .bind(d.channel_id)
        .bind(d.window_hours)
        .bind(d.hour)
        .bind(d.utc_offset_minutes)
        .bind(d.every_days)
        .bind(d.max_items)
        .bind(d.min_points)
        .bind(d.enabled)
        .bind(&d.next_run_at)
        .fetch_one(&self.pool)
        .await?;
        self.digest(user_id, id).await
    }

    pub async fn update_digest(&self, user_id: i64, id: i64, input: DigestInput) -> Result<Digest> {
        let mut d = self.digest(user_id, id).await?;
        if let Some(v) = input.name {
            d.name = v;
        }
        if let Some(v) = input.scope {
            d.scope = v;
        }
        if input.feed_id.is_some() {
            d.feed_id = input.feed_id;
        }
        if input.channel_id.is_some() {
            d.channel_id = input.channel_id;
        }
        d.window_hours = input.window_hours.unwrap_or(d.window_hours);
        d.hour = input.hour.unwrap_or(d.hour);
        d.utc_offset_minutes = input.utc_offset_minutes.unwrap_or(d.utc_offset_minutes);
        d.every_days = input.every_days.unwrap_or(d.every_days);
        d.max_items = input.max_items.unwrap_or(d.max_items);
        d.min_points = input.min_points.unwrap_or(d.min_points);
        d.enabled = input.enabled.unwrap_or(d.enabled);
        self.check_digest(user_id, &d).await?;
        let next = next_digest_run(&d, time::now(), false);
        sqlx::query(
            "UPDATE digests SET name = ?, scope = ?, feed_id = ?, channel_id = ?, window_hours = ?,
                 hour = ?, utc_offset_minutes = ?, every_days = ?, max_items = ?, min_points = ?,
                 enabled = ?, next_run_at = ?
             WHERE id = ? AND user_id = ?",
        )
        .bind(d.name.trim())
        .bind(&d.scope)
        .bind(d.feed_id)
        .bind(d.channel_id)
        .bind(d.window_hours)
        .bind(d.hour)
        .bind(d.utc_offset_minutes)
        .bind(d.every_days)
        .bind(d.max_items)
        .bind(d.min_points)
        .bind(d.enabled)
        .bind(next)
        .bind(id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        self.digest(user_id, id).await
    }

    pub async fn delete_digest(&self, user_id: i64, id: i64) -> Result<()> {
        let done = sqlx::query("DELETE FROM digests WHERE id = ? AND user_id = ?")
            .bind(id)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        if done.rows_affected() == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    /// Enabled digests whose time has come, across all users.
    pub async fn due_digests(&self) -> Result<Vec<Digest>> {
        Ok(sqlx::query_as::<_, Digest>(concat!(
            "SELECT ",
            digest_columns!(),
            " FROM digests WHERE enabled = 1 AND next_run_at <= ? ORDER BY next_run_at"
        ))
        .bind(time::now_string())
        .fetch_all(&self.pool)
        .await?)
    }

    /// Records a run (successful or not) and schedules the next one.
    pub async fn finish_digest_run(
        &self,
        d: &Digest,
        entry_id: Option<i64>,
        error: Option<&str>,
    ) -> Result<()> {
        let now = time::now();
        sqlx::query(
            "UPDATE digests SET last_run_at = ?, last_error = ?,
                    last_entry_id = COALESCE(?, last_entry_id), next_run_at = ?
             WHERE id = ?",
        )
        .bind(time::format(now))
        .bind(error)
        .bind(entry_id)
        .bind(next_digest_run(d, now, true))
        .bind(d.id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The user's "Digests" channel, created on first use. It is in no Feed.
    pub async fn digest_channel(&self, user_id: i64) -> Result<Channel> {
        if let Some(channel) = self.channel_by_url(user_id, DIGEST_CHANNEL_URL).await? {
            return Ok(channel);
        }
        sqlx::query(
            "INSERT INTO channels (user_id, feed_url, title, kind)
             VALUES (?, ?, 'Digests', ?)
             ON CONFLICT (user_id, feed_url) DO NOTHING",
        )
        .bind(user_id)
        .bind(DIGEST_CHANNEL_URL)
        .bind(DIGEST_KIND)
        .execute(&self.pool)
        .await?;
        self.channel_by_url(user_id, DIGEST_CHANNEL_URL)
            .await?
            .ok_or(StoreError::NotFound)
    }

    /// Stores a digest as an unread entry in the user's "Digests" channel.
    pub async fn add_digest_entry(&self, user_id: i64, d: &NewDigestEntry) -> Result<Entry> {
        let channel = self.digest_channel(user_id).await?;
        let now = time::now_string();
        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO entries (user_id, channel_id, guid, url, title, content, published_at,
                                  created_at, changed_at, ai_state, skip_ai)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'skipped', 1) RETURNING id",
        )
        .bind(user_id)
        .bind(channel.id)
        .bind(format!("digest:{now}:{}", d.title))
        .bind(&d.url)
        .bind(&d.title)
        .bind(&d.content)
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .fetch_one(&self.pool)
        .await?;
        self.entry(user_id, id).await
    }

    /// Entries for a digest: first seen within the window, visible, from the
    /// scope's channels; highest score first, then newest. Returns each with
    /// its channel's title.
    pub async fn digest_entries(&self, d: &Digest, since: &str) -> Result<Vec<(Entry, String)>> {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "SELECT e.id, COALESCE(NULLIF(c.title, ''), c.site_url, c.feed_url)
             FROM entries e JOIN channels c ON c.id = e.channel_id
             WHERE e.user_id = ",
        );
        qb.push_bind(d.user_id);
        qb.push(" AND c.kind = 'feed' AND e.status != 'removed' AND e.created_at >= ")
            .push_bind(since.to_owned());
        match d.scope.as_str() {
            "channel" => {
                qb.push(" AND e.channel_id = ")
                    .push_bind(d.channel_id.unwrap_or(0));
            }
            "feed" => {
                qb.push(
                    " AND e.channel_id IN (SELECT channel_id FROM feed_channels WHERE feed_id = ",
                )
                .push_bind(d.feed_id.unwrap_or(0))
                .push(")");
            }
            _ => {}
        }
        qb.push(" ORDER BY e.score DESC, e.starred DESC, COALESCE(e.published_at, e.created_at) DESC LIMIT ")
            .push_bind(d.max_items);
        let rows: Vec<(i64, String)> = qb.build_query_as().fetch_all(&self.pool).await?;
        let mut out = Vec::with_capacity(rows.len());
        for (id, channel_title) in rows {
            out.push((self.entry(d.user_id, id).await?, channel_title));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest(hour: i64, offset: i64, every: i64) -> Digest {
        Digest {
            id: 1,
            name: "d".into(),
            scope: "all".into(),
            feed_id: None,
            channel_id: None,
            window_hours: 24,
            hour,
            utc_offset_minutes: offset,
            every_days: every,
            max_items: 10,
            min_points: 0,
            enabled: true,
            next_run_at: None,
            last_run_at: None,
            last_error: None,
            last_entry_id: None,
            created_at: String::new(),
            user_id: 1,
        }
    }

    #[test]
    fn next_run_is_the_next_local_hour() {
        let at = time::parse("2026-12-22T15:30:00Z").unwrap();
        // 07:00 in UTC-6 is 13:00 UTC: already past today, so tomorrow.
        assert_eq!(
            next_digest_run(&digest(7, -360, 1), at, false),
            "2026-12-23T13:00:00.000Z"
        );
        // 18:00 UTC is still ahead today.
        assert_eq!(
            next_digest_run(&digest(18, 0, 1), at, false),
            "2026-12-22T18:00:00.000Z"
        );
        // Weekly, just after a run: a week on.
        let ran = time::parse("2026-12-22T18:00:05Z").unwrap();
        assert_eq!(
            next_digest_run(&digest(18, 0, 7), ran, true),
            "2026-12-29T18:00:00.000Z"
        );
    }
}
