//! YouTube videos: each new entry linking to a video (from a YouTube
//! channel, or a link aggregator's item) gets its kind (video, Short, live,
//! upcoming) and length looked up once, from the watch page (see
//! `sluice_channels::video`). Streams and premieres are looked at again
//! until they are plain videos.
//!
//! YouTube channels set to leave Shorts out keep them in the Filtered bin
//! (reason [`SHORT_REASON`](sluice_store::SHORT_REASON)): turning Shorts
//! back on brings them back.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sluice_channels::ChannelConfig;
use sluice_channels::video::{self, VideoInfo, VideoKind};
use sluice_core::time;
use sluice_store::{Channel, ShortsScope, StoreError, VideoCandidate};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use super::Engine;
use crate::typed;

/// Most entries looked up in one pass.
pub const VIDEO_LOOKUPS_PER_PASS: i64 = 60;
/// Watch pages fetched at once.
const VIDEO_CONCURRENCY: usize = 4;
/// Failed lookups of one entry before giving up.
pub const VIDEO_MAX_ATTEMPTS: i64 = 3;
/// Only entries stored this recently are looked up.
const VIDEO_DAYS: i64 = 30;
/// How often a stream or premiere is looked at again.
const LIVE_RECHECK_MINUTES: i64 = 20;
/// How long a lookup is reused for the same video in another entry.
const CACHE_TTL: Duration = Duration::from_secs(6 * 3600);
const CACHE_MAX: usize = 2000;

/// What a pass of video lookups did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct VideoReport {
    /// Entries whose video was looked up (or found in the cache).
    pub looked_up: usize,
    /// YouTube links that are not videos (a channel page, a removed video).
    pub not_videos: usize,
    /// Entries whose lookup failed this time.
    pub failed: usize,
    /// Shorts moved to the Filtered bin.
    pub shorts_filtered: u64,
}

/// Lookups shared by every user and channel, and the background pass.
#[derive(Default)]
pub(crate) struct Videos {
    cache: std::sync::Mutex<HashMap<String, (tokio::time::Instant, Option<VideoInfo>)>>,
    running: AtomicBool,
    /// New entries arrived while a pass was running: run another.
    again: AtomicBool,
}

impl Videos {
    fn cached(&self, id: &str) -> Option<Option<VideoInfo>> {
        let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache
            .get(id)
            .filter(|(at, _)| at.elapsed() < CACHE_TTL)
            .map(|(_, info)| *info)
    }

    fn remember(&self, id: &str, info: Option<VideoInfo>) {
        // Streams change; everything else is final.
        if info.is_some_and(|i| matches!(i.kind, VideoKind::Live | VideoKind::Upcoming)) {
            return;
        }
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= CACHE_MAX {
            cache.retain(|_, (at, _)| at.elapsed() < CACHE_TTL);
            if cache.len() >= CACHE_MAX {
                cache.clear();
            }
        }
        cache.insert(id.to_owned(), (tokio::time::Instant::now(), info));
    }
}

/// Whether a YouTube channel is set to leave Shorts out.
pub fn hides_shorts(channel: &Channel) -> bool {
    channel.channel_type == "youtube"
        && matches!(
            typed::spec_of(channel).map(|s| s.config),
            Ok(ChannelConfig::Youtube(c)) if !c.include_shorts
        )
}

impl Engine {
    /// Looks up the videos of entries not looked at yet (and streams due
    /// for another look), stores what was found and moves Shorts out of
    /// channels that hide them.
    pub async fn lookup_videos(&self) -> Result<VideoReport, StoreError> {
        let since = time::format(time::now() - chrono::Duration::days(VIDEO_DAYS));
        let recheck = time::format(time::now() - chrono::Duration::minutes(LIVE_RECHECK_MINUTES));
        let backlog = self
            .store
            .video_backlog(&since, VIDEO_MAX_ATTEMPTS, &recheck, VIDEO_LOOKUPS_PER_PASS)
            .await?;
        let mut report = VideoReport::default();

        // The same video in several entries is looked up once.
        let mut by_video: HashMap<String, Vec<VideoCandidate>> = HashMap::new();
        for c in backlog {
            match video::video_id(&c.url) {
                Some(id) => by_video.entry(id).or_default().push(c),
                None => {
                    self.store.set_video_info(c.id, None, None).await?;
                    report.not_videos += 1;
                }
            }
        }

        let mut found: HashMap<String, Result<Option<VideoInfo>, String>> = HashMap::new();
        let permits = Arc::new(Semaphore::new(VIDEO_CONCURRENCY));
        let mut tasks = JoinSet::new();
        for (id, entries) in &by_video {
            let recheck = entries
                .iter()
                .any(|c| matches!(c.video_kind.as_deref(), Some("live" | "upcoming")));
            if !recheck && let Some(hit) = self.videos.cached(id) {
                found.insert(id.clone(), Ok(hit));
                continue;
            }
            let linked_as_short = entries.iter().any(|c| video::is_shorts_url(&c.url));
            let http = self.http.clone();
            let permits = Arc::clone(&permits);
            let id = id.clone();
            tasks.spawn(async move {
                let _permit = permits.acquire_owned().await;
                let result = video::probe(&http, &id, linked_as_short).await;
                (id, result)
            });
        }
        while let Some(joined) = tasks.join_next().await {
            let Ok((id, result)) = joined else { continue };
            let result = result.map_err(|e| e.to_string());
            if let Ok(info) = &result {
                self.videos.remember(&id, *info);
            }
            found.insert(id, result);
        }

        let mut shorts: HashMap<(i64, i64), Vec<i64>> = HashMap::new();
        for (id, entries) in by_video {
            match found.remove(&id) {
                Some(Ok(Some(info))) => {
                    for c in entries {
                        self.store
                            .set_video_info(
                                c.id,
                                Some(info.kind.as_str()),
                                info.duration_seconds.map(i64::from),
                            )
                            .await?;
                        if info.kind == VideoKind::Short {
                            shorts
                                .entry((c.user_id, c.channel_id))
                                .or_default()
                                .push(c.id);
                        }
                        report.looked_up += 1;
                    }
                }
                Some(Ok(None)) => {
                    for c in entries {
                        self.store.set_video_info(c.id, None, None).await?;
                        report.not_videos += 1;
                    }
                }
                failed => {
                    let error = failed.and_then(Result::err).unwrap_or_default();
                    tracing::debug!(video = %id, %error, "video lookup failed");
                    for c in entries {
                        self.store.count_video_attempt(c.id).await?;
                        report.failed += 1;
                    }
                }
            }
        }

        for ((user_id, channel_id), ids) in shorts {
            let channel = match self.store.channel(user_id, channel_id).await {
                Ok(channel) => channel,
                Err(StoreError::NotFound) => continue,
                Err(e) => return Err(e),
            };
            if hides_shorts(&channel) {
                report.shorts_filtered += self
                    .store
                    .filter_shorts(channel_id, ShortsScope::Ids(&ids))
                    .await?;
            }
        }
        Ok(report)
    }

    /// Runs [`Engine::lookup_videos`] in the background, again while new
    /// entries keep arriving (or the backlog is longer than one pass).
    pub(crate) fn spawn_video_lookups(self: &Arc<Self>) {
        self.videos.again.store(true, Ordering::Release);
        if self.videos.running.swap(true, Ordering::AcqRel) {
            return;
        }
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            // Bounded, in case lookups keep failing the same way.
            for _ in 0..20 {
                if !engine.videos.again.swap(false, Ordering::AcqRel) {
                    break;
                }
                match engine.lookup_videos().await {
                    Ok(r) => {
                        if r.looked_up + r.not_videos + r.failed > 0 {
                            tracing::info!(
                                looked_up = r.looked_up,
                                not_videos = r.not_videos,
                                failed = r.failed,
                                shorts_filtered = r.shorts_filtered,
                                "videos looked up"
                            );
                        }
                        // A full pass: there may be more.
                        let full = r.looked_up + r.not_videos + r.failed
                            >= usize::try_from(VIDEO_LOOKUPS_PER_PASS).unwrap_or(usize::MAX);
                        if full && r.looked_up + r.not_videos > 0 {
                            engine.videos.again.store(true, Ordering::Release);
                        }
                    }
                    Err(e) => tracing::warn!(error = %e, "video lookups failed"),
                }
            }
            engine.videos.running.store(false, Ordering::Release);
            // Asked for between the last pass and now.
            if engine.videos.again.load(Ordering::Acquire) {
                engine.spawn_video_lookups();
            }
        });
    }

    /// Applies a YouTube channel's Shorts setting to what it already has:
    /// off moves its Shorts to the Filtered bin, on brings them back.
    pub(crate) async fn apply_shorts_setting(
        &self,
        channel_id: i64,
        include_shorts: bool,
    ) -> Result<u64, StoreError> {
        if include_shorts {
            self.store.restore_shorts(channel_id).await
        } else {
            self.store.filter_shorts(channel_id, ShortsScope::All).await
        }
    }
}
