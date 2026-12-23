//! World news channels: one poll's articles into stories and story entries.
//!
//! Each poll (see [`Engine::ingest_worldnews`]):
//!
//! 1. New articles (not yet in `story_members`, at most
//!    [`ACTIVE_HOURS`] old) are assigned, oldest first, to the stories
//!    updated within [`ACTIVE_HOURS`] by `cluster::Clusterer`. An article
//!    that is only borderline-similar to its best story may be settled by
//!    one "same event?" LLM call (at most [`SAME_EVENT_CALLS_PER_POLL`]).
//! 2. Stories that turn out to be one are merged; a merged story's entry
//!    is removed as a duplicate of the kept one.
//! 3. Every story gets its coverage statistics, importance and prominence
//!    (capped to the `MAX_TOP` most important).
//! 4. Stories with enough outlets get an AI synthesis when it is out of date
//!    (at most [`SYNTHESES_PER_POLL`], most important first), then their entry
//!    is created or updated in place.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use sluice_channels::worldnews::cluster::{self, Article, Clusterer};
use sluice_channels::worldnews::{self, WorldnewsConfig};
use sluice_channels::{ChannelConfig, FetchedPost};
use sluice_core::time;
use sluice_store::{
    Channel, StoreError, Story, StoryEntry, StoryEntryChange, StoryMember, StoryStats,
    UpsertOutcome,
};

use super::Engine;
use crate::typed;
use crate::worldnews::{
    ACTIVE_HOURS, KEEP_STORIES_DAYS, SAME_EVENT_CALLS_PER_POLL, SYNTHESES_PER_POLL, StoryAi,
    StoryArticle, byline, outlet_name, render_content,
};

/// Most articles sent to the model for one synthesis.
const SYNTHESIS_MAX_ARTICLES: usize = 12;

fn iso(secs: i64) -> String {
    chrono::DateTime::from_timestamp(secs, 0).map_or_else(time::now_string, time::format)
}

fn secs(text: &str) -> i64 {
    time::parse(text).map_or(0, |t| t.timestamp())
}

fn member_article(m: &StoryMember) -> Article {
    Article {
        key: m.guid.clone(),
        outlet: m.outlet.clone(),
        region: m.region.clone(),
        title: m.title.clone(),
        text: m.text.clone(),
        url: m.url.clone(),
        published: secs(&m.published_at),
        links: m.links(),
    }
}

fn article_member(a: &Article, story_id: i64) -> StoryMember {
    StoryMember {
        story_id,
        guid: a.key.clone(),
        outlet: a.outlet.clone(),
        region: a.region.clone(),
        title: a.title.clone(),
        text: a.text.clone(),
        url: a.url.clone(),
        links: serde_json::to_string(&a.links).unwrap_or_else(|_| "[]".into()),
        published_at: iso(a.published),
    }
}

fn brief(config: &WorldnewsConfig, a: &Article) -> StoryArticle {
    StoryArticle {
        outlet: outlet_name(config, &a.outlet),
        title: a.title.clone(),
        text: a.text.clone(),
        published: iso(a.published),
    }
}

/// The channel's settings (defaults when unreadable).
pub(crate) fn config_of(channel: &Channel) -> WorldnewsConfig {
    match typed::spec_of(channel).map(|s| s.config) {
        Ok(ChannelConfig::Worldnews(c)) => c,
        _ => WorldnewsConfig::default(),
    }
}

impl Engine {
    /// Lets world news channels use an LLM (see [`StoryAi`]).
    pub fn set_story_ai(&self, ai: Arc<dyn StoryAi>) {
        *self
            .story_ai
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ai);
    }

    fn story_ai(&self) -> Option<Arc<dyn StoryAi>> {
        self.story_ai
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Stores one poll of a world news channel (see the module docs).
    /// `inserted` counts new story entries, `updated` changed ones.
    pub async fn ingest_worldnews(
        &self,
        channel: &Channel,
        posts: &[FetchedPost],
    ) -> Result<UpsertOutcome, StoreError> {
        self.ingest_worldnews_with(channel, posts, true).await
    }

    /// [`Engine::ingest_worldnews`], with or without the AI. Subscribing
    /// stores the first fetch without it (the syntheses would keep the
    /// person waiting for minutes) and checks again shortly.
    pub async fn ingest_worldnews_with(
        &self,
        channel: &Channel,
        posts: &[FetchedPost],
        use_ai: bool,
    ) -> Result<UpsertOutcome, StoreError> {
        // One at a time per channel (see `Engine::worldnews_ingest`).
        let lock = Arc::clone(
            self.worldnews_ingest
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entry(channel.id)
                .or_default(),
        );
        let _serial = lock.lock().await;
        let config = config_of(channel);
        let user_id = channel.user_id;
        let now = time::now().timestamp();
        let ai = if use_ai { self.story_ai() } else { None };
        let ai_on = match &ai {
            Some(ai) => ai.available(user_id).await,
            None => false,
        };

        let cutoff = now - ACTIVE_HOURS * 3600;
        let mut seen = HashSet::new();
        let incoming: Vec<Article> = posts
            .iter()
            .filter_map(|p| worldnews::article_of(p, now))
            .filter(|a| a.published >= cutoff && seen.insert(a.key.clone()))
            .collect();
        let keys: Vec<&str> = incoming.iter().map(|a| a.key.as_str()).collect();
        let known = self.store.story_member_guids(channel.id, &keys).await?;
        let mut fresh: Vec<Article> = incoming
            .into_iter()
            .filter(|a| !known.contains(&a.key))
            .collect();
        fresh.sort_by(|a, b| (a.published, &a.key).cmp(&(b.published, &b.key)));

        let active = self.store.active_stories(channel.id, &iso(cutoff)).await?;
        let mut stored: HashMap<i64, Story> = HashMap::new();
        let existing: Vec<(Option<i64>, Vec<Article>)> = active
            .into_iter()
            .map(|(s, ms)| {
                let id = s.id;
                stored.insert(id, s);
                (Some(id), ms.iter().map(member_article).collect())
            })
            .collect();
        if fresh.is_empty() && existing.is_empty() {
            return Ok(UpsertOutcome::default());
        }
        let mut c = Clusterer::new(existing, &fresh);
        let mut touched: HashSet<usize> = HashSet::new();
        let mut asked = 0;
        for a in fresh {
            let (mut target, bridged) = c.targets(&a);
            if target.is_none()
                && ai_on
                && asked < SAME_EVENT_CALLS_PER_POLL
                && let Some(ai) = &ai
                && let Some(m) = c.best(&a).filter(|m| m.score >= cluster::BORDERLINE)
                && !cluster::is_roundup(&a.title)
            {
                asked += 1;
                let other = brief(&config, &c.clusters[m.cluster].members[m.member]);
                if ai.same_event(user_id, brief(&config, &a), other).await == Some(true) {
                    tracing::debug!(channel_id = channel.id, title = %a.title, "AI joined a borderline article");
                    target = Some(m.cluster);
                }
            }
            touched.insert(c.join(target, &bridged, a));
        }
        c.merge_similar();
        // Absorbed story -> the story it ended up in.
        let mut into: HashMap<usize, usize> = HashMap::new();
        for &(keep, gone) in &c.merges {
            into.insert(gone, keep);
            touched.insert(keep);
        }
        let root = |mut i: usize| {
            while let Some(&next) = into.get(&i) {
                i = next;
            }
            i
        };

        // Story rows for new stories, then every member in its story.
        let mut ids: Vec<Option<i64>> = c.clusters.iter().map(|k| k.id).collect();
        let mut members = Vec::new();
        for (i, k) in c.clusters.iter().enumerate() {
            if k.members.is_empty() {
                continue;
            }
            let id = match ids[i] {
                Some(id) => id,
                None => {
                    let first = iso(k.members[0].published);
                    let id = self.store.create_story(user_id, channel.id, &first).await?;
                    ids[i] = Some(id);
                    touched.insert(i);
                    id
                }
            };
            if touched.contains(&i) {
                members.extend(k.members.iter().map(|a| article_member(a, id)));
            }
        }
        self.store.put_story_members(channel.id, &members).await?;

        // Coverage, importance and prominence of every story.
        let live: Vec<usize> = (0..c.clusters.len())
            .filter(|i| !c.clusters[*i].members.is_empty())
            .collect();
        let stats: Vec<cluster::Stats> = live
            .iter()
            .map(|i| cluster::stats(&c.clusters[*i].members, &config.home_region))
            .collect();
        let raw: Vec<(f64, u8)> = stats
            .iter()
            .map(|s| {
                (
                    cluster::importance(s, now),
                    cluster::prominence(s, config.min_outlets_for_top, now),
                )
            })
            .collect();
        let capped = cluster::cap_prominence(&raw);
        let min_outlets = config.min_outlets.max(1) as usize;
        for (n, &i) in live.iter().enumerate() {
            let Some(id) = ids[i] else { continue };
            if touched.contains(&i) || stats[n].outlets >= 2 {
                let s = &stats[n];
                self.store
                    .set_story_stats(
                        id,
                        &StoryStats {
                            outlets_count: s.outlets as i64,
                            regions: s.regions.clone(),
                            importance: raw[n].0,
                            prominence: i64::from(capped[n]),
                            first_seen_at: iso(s.first),
                            updated_at: iso(s.last),
                        },
                    )
                    .await?;
            }
        }

        // AI syntheses where out of date, most important first.
        if ai_on
            && config.summarize
            && let Some(ai) = &ai
        {
            let mut due: Vec<(f64, usize)> = live
                .iter()
                .enumerate()
                .filter(|(n, i)| {
                    let k = &c.clusters[**i];
                    stats[*n].outlets >= min_outlets.max(2)
                        && ids[**i]
                            .and_then(|id| stored.get(&id))
                            .is_none_or(|s| s.summary_members != k.members.len() as i64)
                })
                .map(|(n, i)| (raw[n].0, *i))
                .collect();
            due.sort_by(|a, b| b.0.total_cmp(&a.0));
            for (_, i) in due.into_iter().take(SYNTHESES_PER_POLL) {
                let k = &c.clusters[i];
                // One article per outlet first, then the rest.
                let mut ordered: Vec<&Article> = Vec::new();
                let mut outlets = HashSet::new();
                for a in &k.members {
                    if outlets.insert(a.outlet.as_str()) {
                        ordered.push(a);
                    }
                }
                for a in &k.members {
                    if !ordered.iter().any(|o| o.key == a.key) {
                        ordered.push(a);
                    }
                }
                let articles = ordered
                    .into_iter()
                    .take(SYNTHESIS_MAX_ARTICLES)
                    .map(|a| brief(&config, a))
                    .collect();
                let Some(id) = ids[i] else { continue };
                if let Some(s) = ai.synthesize(user_id, articles).await {
                    self.store
                        .set_story_summary(
                            id,
                            s.headline.as_deref(),
                            &s.summary,
                            k.members.len() as i64,
                        )
                        .await?;
                }
            }
        }

        // Entries for stories with enough coverage.
        let mut outcome = UpsertOutcome::default();
        for (n, &i) in live.iter().enumerate() {
            let Some(id) = ids[i] else { continue };
            if stats[n].outlets < min_outlets {
                continue;
            }
            let story = self.store.story(id).await?;
            let k = &c.clusters[i];
            let ms: Vec<StoryMember> = k.members.iter().map(|a| article_member(a, id)).collect();
            let lead = &ms[c.lead(i).min(ms.len() - 1)];
            let summary = story.ai_summary.as_deref().filter(|_| config.summarize);
            let title = story
                .ai_headline
                .clone()
                .filter(|h| summary.is_some() && !h.trim().is_empty())
                .unwrap_or_else(|| lead.title.clone());
            let entry = StoryEntry {
                url: lead.url.clone(),
                title,
                author: Some(byline(&config, &ms)),
                content: render_content(&config, &ms, lead, summary),
                published_at: iso(stats[n].last),
                engagement: stats[n].outlets as f64,
                prominence: i64::from(capped[n]),
            };
            match self.store.put_story_entry(&story, &entry).await? {
                StoryEntryChange::Created(_) => outcome.inserted += 1,
                StoryEntryChange::Updated(_) => outcome.updated += 1,
                StoryEntryChange::Unchanged(_) => {}
            }
        }

        // Merged stories give way to the story they joined.
        for &(_, gone) in &c.merges {
            let Some(gone_id) = c.clusters[gone].id else {
                continue;
            };
            let kept_entry = match ids[root(gone)] {
                Some(kept) => self.store.story(kept).await.ok().and_then(|s| s.entry_id),
                None => None,
            };
            if stored.contains_key(&gone_id) {
                self.store.merge_story(gone_id, kept_entry).await?;
                stored.remove(&gone_id);
            }
        }

        self.store
            .fade_story_prominence(channel.id, &iso(cutoff))
            .await?;
        self.store
            .prune_stories(channel.id, &iso(now - KEEP_STORIES_DAYS * 86_400))
            .await?;
        Ok(outcome)
    }
}
