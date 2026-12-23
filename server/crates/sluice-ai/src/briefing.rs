//! "Morning briefing" channels: one post a day summarising what came in
//! since the previous briefing, across one Feed or every channel, top
//! stories first.

use serde::{Deserialize, Serialize};
use sluice_core::time;
use sluice_store::{BRIEFING_MAX_POSTS, Entry, NewGeneratedEntry, RankedPost, StoreError};

use crate::mapreduce::{Item, TOP_STORIES};
use crate::{Ai, AiError, Job};

/// Posts looked at for one briefing (ranked; the rest of the period is
/// left to the channels).
const CANDIDATES: i64 = 400;
/// Posts listed (without a summary) after the summarised ones.
const LISTED: usize = 60;

/// A briefing channel's `config`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BriefingConfig {
    /// The Feed it covers; `None` for every channel.
    #[serde(default)]
    pub feed_id: Option<i64>,
    #[serde(default = "default_hour")]
    pub hour: i64,
    #[serde(default)]
    pub utc_offset_minutes: i64,
    #[serde(default = "default_max_posts")]
    pub max_posts: i64,
}

fn default_hour() -> i64 {
    7
}

fn default_max_posts() -> i64 {
    BRIEFING_MAX_POSTS
}

impl Default for BriefingConfig {
    fn default() -> Self {
        Self {
            feed_id: None,
            hour: default_hour(),
            utc_offset_minutes: 0,
            max_posts: default_max_posts(),
        }
    }
}

impl BriefingConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !(0..=23).contains(&self.hour) {
            return Err("hour must be 0 to 23".into());
        }
        if self.utc_offset_minutes.abs() > 14 * 60 {
            return Err("utc_offset_minutes must be between -840 and 840".into());
        }
        if !(10..=150).contains(&self.max_posts) {
            return Err("max_posts must be 10 to 150".into());
        }
        Ok(())
    }
}

/// What a post's prominence adds to its rank: a top story (prominence 2
/// or 3, e.g. a world news story many outlets cover) outranks a post three
/// channels carried; a notable one (1) gets a nudge.
const PROMINENCE_WEIGHT: f64 = 20.0;

/// How much a post stands out among the others, for ranking.
pub fn rank_score(p: &RankedPost) -> f64 {
    let engagement = p.engagement.filter(|e| e.is_finite() && *e > 0.0);
    let prominence = match p.prominence {
        n if n >= 2 => PROMINENCE_WEIGHT * n.min(3) as f64,
        1 => 5.0,
        _ => 0.0,
    };
    10.0 * (p.coverage.max(1) - 1) as f64
        + p.score as f64
        + 3.0 * engagement.unwrap_or(0.0).ln_1p()
        + prominence
}

/// Orders posts best first: top stories, stories more channels carried,
/// then rule score and engagement; ties keep the given order.
pub fn rank(posts: &mut [RankedPost]) {
    posts.sort_by(|a, b| {
        rank_score(b)
            .partial_cmp(&rank_score(a))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
}

impl Ai {
    /// Writes a briefing now, covering what came in since the previous one
    /// (the last 24 hours for the first). `None` when nothing came in.
    pub async fn run_briefing(
        &self,
        user_id: i64,
        channel_id: i64,
    ) -> Result<Option<Entry>, AiError> {
        let channel = self.store.channel(user_id, channel_id).await?;
        let config: BriefingConfig = channel
            .config
            .as_deref()
            .and_then(|c| serde_json::from_str(c).ok())
            .unwrap_or_default();
        let r = self.resolve(user_id).await?;
        if r.endpoint.is_none() {
            return Err(AiError::NotConfigured);
        }
        let model = r
            .model(Job::Digest)
            .ok_or(AiError::NoModel(Job::Digest.name()))?
            .to_owned();
        let state = self.store.channel_digest(channel_id).await?;
        let previous = match state.and_then(|s| s.last_entry_id) {
            Some(id) => self.store.entry(user_id, id).await.ok(),
            None => None,
        };
        let since = previous.map_or_else(
            || time::format(time::now() - chrono::Duration::hours(24)),
            |e| e.created_at,
        );
        let channels = match config.feed_id {
            Some(feed_id) => match self.store.feed_memberships(user_id, feed_id).await {
                Ok(m) => Some(m.into_iter().map(|m| m.channel_id).collect::<Vec<_>>()),
                Err(StoreError::NotFound) => {
                    return Err(AiError::Unparseable(
                        "the briefing's Feed no longer exists".into(),
                    ));
                }
                Err(e) => return Err(e.into()),
            },
            None => None,
        };
        let mut posts = self
            .store
            .ranked_posts(
                user_id,
                channels.as_deref(),
                Some(&since),
                false,
                CANDIDATES,
            )
            .await?;
        if posts.is_empty() {
            return Ok(None);
        }
        rank(&mut posts);
        let name = channel.display_title().to_owned();
        let max = usize::try_from(config.max_posts).unwrap_or(60);
        let (written, covered, count) = self.write_ranked(user_id, &r, &name, &posts, max).await?;
        let local =
            (time::now() + chrono::Duration::minutes(config.utc_offset_minutes)).naive_utc();
        let title = format!("{name} — {} ({count} posts)", local.format("%A, %B %-d"));
        let mut meta = written.meta("briefing", covered, Some(model));
        meta.feed_id = config.feed_id;
        let entry = self
            .store
            .add_generated_entry(
                user_id,
                &NewGeneratedEntry {
                    channel_id,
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

    /// The briefing and catch-up writer: ranked posts, the best `max`
    /// summarised (top stories first, then topics), up to [`LISTED`] more
    /// only listed. Returns what was written, the covered entry ids and
    /// how many posts it covers.
    pub(crate) async fn write_ranked(
        &self,
        user_id: i64,
        r: &crate::Resolved,
        name: &str,
        posts: &[RankedPost],
        max: usize,
    ) -> Result<(crate::digests::Written, Vec<i64>, usize), AiError> {
        let mut items = Vec::new();
        for (n, p) in posts.iter().take(max + LISTED).enumerate() {
            let Ok(e) = self.store.entry(user_id, p.id).await else {
                continue;
            };
            // A channel digest stands for the posts it covers: its overview
            // is its summary.
            let summary = e
                .digest_meta
                .as_deref()
                .and_then(|m| serde_json::from_str::<sluice_store::DigestMeta>(m).ok())
                .map(|m| m.overview)
                .filter(|o| !o.trim().is_empty())
                .or_else(|| e.summary.clone());
            let rank = i64::try_from(n + 1).ok();
            items.push(Item::new(&e, &p.channel_title, summary, rank));
        }
        let covered: Vec<i64> = items.iter().map(|i| i.entry_id).collect();
        let summarised = items.len().min(max);
        let pinned: Vec<usize> = (0..summarised.min(TOP_STORIES)).collect();
        let listed: Vec<usize> = (summarised..items.len()).collect();
        let count = items.len();
        let written = self
            .write_digest(user_id, r, name, &mut items, &pinned, &listed)
            .await?;
        Ok((written, covered, count))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post(id: i64, coverage: i64, score: i64, engagement: Option<f64>) -> RankedPost {
        RankedPost {
            id,
            channel_id: 1,
            channel_title: "c".into(),
            score,
            engagement,
            coverage,
            prominence: 0,
        }
    }

    #[test]
    fn top_stories_lead() {
        let mut posts = vec![
            post(1, 3, 0, Some(500.0)),
            RankedPost {
                prominence: 3,
                ..post(2, 1, 0, Some(6.0))
            },
            RankedPost {
                prominence: 2,
                ..post(3, 1, 0, Some(3.0))
            },
            RankedPost {
                prominence: 1,
                ..post(4, 1, 0, Some(2.0))
            },
            post(5, 1, 0, Some(2.0)),
        ];
        rank(&mut posts);
        let order: Vec<i64> = posts.iter().map(|p| p.id).collect();
        assert_eq!(order, vec![2, 3, 1, 4, 5]);
    }

    #[test]
    fn ranking_prefers_widely_carried_stories() {
        let mut posts = vec![
            post(1, 1, 0, None),
            post(2, 1, 0, Some(500.0)),
            post(3, 3, 0, None),
            post(4, 1, 10, None),
        ];
        rank(&mut posts);
        let order: Vec<i64> = posts.iter().map(|p| p.id).collect();
        assert_eq!(order, vec![3, 2, 4, 1]);
    }

    #[test]
    fn config_defaults_and_limits() {
        let c: BriefingConfig = serde_json::from_str("{}").unwrap();
        assert_eq!((c.hour, c.max_posts, c.feed_id), (7, 60, None));
        assert!(c.validate().is_ok());
        let bad = BriefingConfig {
            hour: 24,
            ..BriefingConfig::default()
        };
        assert!(bad.validate().is_err());
    }
}
