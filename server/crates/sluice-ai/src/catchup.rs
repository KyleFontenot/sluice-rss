//! "What I missed": a catch-up of a Feed's unread posts, written when the
//! user comes back after a while with a lot unread (or when asked).

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sluice_core::time;
use sluice_store::{CATCHUP_TYPE, Channel, Entry, NewGeneratedEntry};

use crate::briefing::rank;
use crate::{Ai, AiError, Job};

/// After a failed catch-up, how long before a visit tries again.
const FAILURE_PAUSE: Duration = Duration::from_secs(15 * 60);
/// Unread posts looked at for one catch-up.
const CANDIDATES: i64 = 1_000;

/// The catch-up channel's `config`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CatchupConfig {
    #[serde(default = "default_away")]
    pub away_hours: i64,
    #[serde(default = "default_min_unread")]
    pub min_unread: i64,
    #[serde(default = "default_max_posts")]
    pub max_posts: i64,
}

fn default_away() -> i64 {
    36
}

fn default_min_unread() -> i64 {
    30
}

fn default_max_posts() -> i64 {
    80
}

impl Default for CatchupConfig {
    fn default() -> Self {
        Self {
            away_hours: default_away(),
            min_unread: default_min_unread(),
            max_posts: default_max_posts(),
        }
    }
}

impl CatchupConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=720).contains(&self.away_hours) {
            return Err("away_hours must be 1 to 720".into());
        }
        if !(5..=1000).contains(&self.min_unread) {
            return Err("min_unread must be 5 to 1000".into());
        }
        if !(10..=150).contains(&self.max_posts) {
            return Err("max_posts must be 10 to 150".into());
        }
        Ok(())
    }
}

/// Where a Feed's catch-up stands.
#[derive(Debug, Clone)]
pub enum Catchup {
    Ready(Box<Entry>),
    Generating,
    NotNeeded,
    NotConfigured,
    NoAi,
}

impl Catchup {
    /// The `Sluice-Catchup` header value when there is no entry.
    pub fn reason(&self) -> &'static str {
        match self {
            Self::Ready(_) => "ready",
            Self::Generating => "generating",
            Self::NotNeeded => "not-needed",
            Self::NotConfigured => "not-configured",
            Self::NoAi => "no-ai",
        }
    }
}

/// Whether the user counts as away from a Feed: nothing read there for
/// `away_hours` (or, never having read anything, the oldest unread post is
/// that old) with at least `min_unread` unread.
pub fn is_away(
    config: &CatchupConfig,
    now: time::Timestamp,
    last_read: Option<&str>,
    unread: i64,
    oldest_unread: Option<&str>,
) -> bool {
    if unread < config.min_unread {
        return false;
    }
    let limit = now - chrono::Duration::hours(config.away_hours);
    let since = last_read.or(oldest_unread).and_then(time::parse);
    since.is_some_and(|t| t <= limit)
}

impl Ai {
    /// The user's "What I missed" channel and its config.
    async fn catchup_channel(
        &self,
        user_id: i64,
    ) -> Result<Option<(Channel, CatchupConfig)>, AiError> {
        let channel = self
            .store
            .ai_channels(user_id, CATCHUP_TYPE)
            .await?
            .into_iter()
            .next();
        Ok(channel.map(|c| {
            let config = c
                .config
                .as_deref()
                .and_then(|j| serde_json::from_str(j).ok())
                .unwrap_or_default();
            (c, config)
        }))
    }

    /// A Feed's catch-up: the current one, or why there is none. With
    /// `start`, a catch-up is begun when the user counts as away.
    pub async fn catchup(
        self: &Arc<Self>,
        user_id: i64,
        feed_id: i64,
        start: bool,
    ) -> Result<Catchup, AiError> {
        self.store.feed(user_id, feed_id).await?;
        let Some((channel, config)) = self.catchup_channel(user_id).await? else {
            return Ok(Catchup::NotConfigured);
        };
        let now = time::now();
        let since = time::format(now - chrono::Duration::hours(config.away_hours));
        if let Some(entry) = self
            .store
            .current_catchup(user_id, channel.id, feed_id, &since)
            .await?
        {
            return Ok(Catchup::Ready(Box::new(entry)));
        }
        if self.is_catchup_running(feed_id) {
            return Ok(Catchup::Generating);
        }
        if self.resolve(user_id).await?.endpoint.is_none() {
            return Ok(Catchup::NoAi);
        }
        let channels: Vec<i64> = self
            .store
            .feed_memberships(user_id, feed_id)
            .await?
            .into_iter()
            .map(|m| m.channel_id)
            .collect();
        let (last_read, unread, oldest) = self.store.read_activity(user_id, &channels).await?;
        if !is_away(
            &config,
            now,
            last_read.as_deref(),
            unread,
            oldest.as_deref(),
        ) {
            return Ok(Catchup::NotNeeded);
        }
        let paused = self
            .catchup_failures
            .lock()
            .ok()
            .and_then(|f| f.get(&feed_id).copied())
            .is_some_and(|t| t.elapsed() < FAILURE_PAUSE);
        if start && !paused && self.start_catchup(user_id, feed_id) {
            return Ok(Catchup::Generating);
        }
        Ok(Catchup::NotNeeded)
    }

    pub fn is_catchup_running(&self, feed_id: i64) -> bool {
        self.running
            .lock()
            .map(|r| r.contains(&format!("catchup:{feed_id}")))
            .unwrap_or(false)
    }

    /// Writes a Feed's catch-up in the background. False when one is
    /// already being written.
    pub fn start_catchup(self: &Arc<Self>, user_id: i64, feed_id: i64) -> bool {
        let key = format!("catchup:{feed_id}");
        if !self.claim(&key) {
            return false;
        }
        let ai = Arc::clone(self);
        tokio::spawn(async move {
            match ai.write_catchup(user_id, feed_id).await {
                Ok(Some(e)) => {
                    tracing::info!(feed_id, entry_id = e.id, "catch-up written");
                    if let Ok(mut f) = ai.catchup_failures.lock() {
                        f.remove(&feed_id);
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(feed_id, error = %e, "catch-up failed");
                    if let Ok(mut f) = ai.catchup_failures.lock() {
                        f.insert(feed_id, Instant::now());
                    }
                }
            }
            ai.release(&key);
        });
        true
    }

    /// Writes a catch-up of a Feed's unread posts now. `None` when nothing
    /// is unread.
    pub async fn write_catchup(
        &self,
        user_id: i64,
        feed_id: i64,
    ) -> Result<Option<Entry>, AiError> {
        let feed = self.store.feed(user_id, feed_id).await?;
        let (channel, config) = self
            .catchup_channel(user_id)
            .await?
            .ok_or(AiError::Unparseable("no \"What I missed\" channel".into()))?;
        let r = self.resolve(user_id).await?;
        if r.endpoint.is_none() {
            return Err(AiError::NotConfigured);
        }
        let model = r
            .model(Job::Digest)
            .ok_or(AiError::NoModel(Job::Digest.name()))?
            .to_owned();
        let channels: Vec<i64> = self
            .store
            .feed_memberships(user_id, feed_id)
            .await?
            .into_iter()
            .map(|m| m.channel_id)
            .collect();
        let mut posts = self
            .store
            .ranked_posts(user_id, Some(&channels), None, true, CANDIDATES)
            .await?;
        if posts.is_empty() {
            return Ok(None);
        }
        rank(&mut posts);
        let (_, _, oldest) = self.store.read_activity(user_id, &channels).await?;
        let max = usize::try_from(config.max_posts).unwrap_or(80);
        let name = format!("What I missed in {}", feed.title);
        let (written, covered, count) = self.write_ranked(user_id, &r, &name, &posts, max).await?;
        let since = oldest
            .as_deref()
            .and_then(time::parse)
            .map(|t| format!(" since {}", t.format("%A")))
            .unwrap_or_default();
        let title = format!("What I missed in {} — {count} posts{since}", feed.title);
        let mut meta = written.meta("catchup", covered, Some(model));
        meta.feed_id = Some(feed_id);
        let entry = self
            .store
            .add_generated_entry(
                user_id,
                &NewGeneratedEntry {
                    channel_id: channel.id,
                    title,
                    content: written.html(),
                    url: String::new(),
                    meta,
                    mark_covered: false,
                },
            )
            .await?;
        Ok(Some(entry))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn away_rule() {
        let c = CatchupConfig::default();
        let now = time::parse("2026-12-22T12:00:00Z").unwrap();
        // Read two days ago, 40 unread: away.
        assert!(is_away(&c, now, Some("2026-12-20T11:00:00Z"), 40, None));
        // Read this morning: not away.
        assert!(!is_away(&c, now, Some("2026-12-22T08:00:00Z"), 400, None));
        // Too few unread.
        assert!(!is_away(&c, now, Some("2026-12-19T08:00:00Z"), 10, None));
        // Never read anything: the oldest unread post decides.
        assert!(is_away(&c, now, None, 40, Some("2026-12-20T00:00:00Z")));
        assert!(!is_away(&c, now, None, 40, Some("2026-12-22T00:00:00Z")));
        assert!(CatchupConfig::default().validate().is_ok());
    }
}
