//! Subscribing, refreshing and the background scheduler.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use sluice_channels::{
    ChannelError, ChannelKind, ChannelSpec, FetchOptions, FetchOutcome, FetchState, FetchedPost,
    RedditAuth,
};
use sluice_core::time;
use sluice_store::{
    Channel, Entry, EntryStatus, MembershipUpdate, NewEntry, NewPage, Retention, Store, StoreError,
    UpsertOutcome,
};
use tokio::sync::{Notify, Semaphore, watch};
use tokio::task::JoinSet;
use url::Url;

use crate::discover::{self, Candidate};
use crate::fetch::{FetchError, Fetched, Fetcher, Response};
use crate::opml::{self, OpmlFeed};
use crate::parse::{self, ParsedFeed};
use crate::{dedup, extract, icon, rules, social, thin, typed};
use brokers::next_month_start;

/// Longest wait between checks of a failing channel.
const MAX_BACKOFF: Duration = Duration::from_secs(24 * 3600);
/// How often the scheduler looks for due channels when nothing wakes it.
const IDLE_TICK: Duration = Duration::from_secs(60);
/// How often retention and log compaction run.
const MAINTENANCE_EVERY: Duration = Duration::from_secs(6 * 3600);
/// Title fingerprints only count as duplicates within this many days.
const FINGERPRINT_DAYS: i64 = 3;
/// Most articles fetched for full text in one refresh of one channel.
const FULL_TEXT_PER_REFRESH: usize = 10;
/// Most entries fetched for full text after one save request.
const SAVE_FULL_TEXT_MAX: usize = 50;
/// Icon lookups running at once in the background.
const ICON_CONCURRENCY: usize = 3;
/// Icon links from a site's page tried before falling back to /favicon.ico.
const ICON_LINKS_TRIED: usize = 4;
/// Automatic full-text fetches tried for a thin entry before giving up.
pub const THIN_MAX_ATTEMPTS: i64 = 3;
/// Thin entries whose article is fetched in one backfill pass.
pub const THIN_BACKFILL_PER_CYCLE: i64 = 50;
/// Only thin entries published this recently are backfilled.
const THIN_BACKFILL_DAYS: i64 = 14;
/// How often the backfill of thin entries runs (and once at startup).
const THIN_BACKFILL_EVERY: Duration = Duration::from_secs(15 * 60);
/// Entries classified per query while backfilling.
const THIN_CLASSIFY_BATCH: i64 = 500;
/// Shortest wait after a service refused Sluice (Reddit's network block).
const BLOCKED_BACKOFF: Duration = Duration::from_secs(6 * 3600);
/// Why a channel check failed.
enum CheckError {
    /// The source: unreachable, an HTTP error, an unparseable document.
    /// Recorded as the channel's error.
    Source(String),
    /// Sluice's own database. Not the channel's fault.
    Store(StoreError),
}

impl From<StoreError> for CheckError {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

/// When to try again after Sluice's own database failed during a check
/// (e.g. busy): soon, and without counting it as the channel's error.
const DB_RETRY: Duration = Duration::from_secs(120);
/// How long a channel preview is kept for a subscribe that follows it.
const PREVIEW_TTL: Duration = Duration::from_secs(5 * 60);
/// Previews kept at most.
const PREVIEW_CACHE_MAX: usize = 64;

#[derive(Debug, thiserror::Error)]
pub enum FullTextError {
    #[error(transparent)]
    Fetch(#[from] FetchError),
    #[error("no article found on the page")]
    NothingFound,
    #[error("the entry has no web address")]
    NoUrl,
    #[error("the link is not a web page")]
    NotAPage,
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// What a backfill pass of thin entries did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BackfillReport {
    /// Entries stored before Sluice looked for thin content, now looked at.
    pub classified: usize,
    /// Of those, found thin.
    pub found_thin: usize,
    /// Thin entries whose article was fetched.
    pub fetched: usize,
    /// Thin entries whose article could not be fetched this time.
    pub failed: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    #[error(transparent)]
    Fetch(#[from] FetchError),
    #[error(transparent)]
    Store(#[from] StoreError),
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MaintenanceReport {
    pub channels: usize,
    pub prune: sluice_store::PruneReport,
    pub log_rows_compacted: u64,
    /// Icons no channel uses any more.
    pub icons_removed: u64,
    /// Media copies dropped (over quota) or stray files removed.
    pub media_removed: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum SubscribeError {
    #[error(transparent)]
    Fetch(#[from] FetchError),
    #[error("no feed found at {0}")]
    NoFeed(String),
    #[error("already subscribed to this feed")]
    AlreadySubscribed(i64),
    /// Recognising, resolving or fetching a typed channel failed.
    #[error("{0}")]
    Channel(ChannelError),
    #[error(transparent)]
    Store(#[from] StoreError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshOutcome {
    NotModified,
    Updated { inserted: u64, updated: u64 },
    Failed(String),
}

#[derive(Debug, Default, Clone)]
pub struct ImportReport {
    pub created: usize,
    pub already_subscribed: usize,
    pub invalid: Vec<String>,
}

/// What a channel would bring if subscribed: its resolved spec and the
/// posts a fetch returns now. Kept a few minutes so a subscribe right after
/// reuses it.
#[derive(Debug, Clone)]
pub struct Preview {
    /// The resolved channel.
    pub spec: ChannelSpec,
    /// Newest first where the source allows.
    pub posts: Vec<FetchedPost>,
    /// The channel's title as the response gave it.
    pub title: Option<String>,
    /// Something worth showing (a fallback that lost scores...).
    pub note: Option<String>,
    /// The service refused Sluice (Reddit's network block); `posts` is empty.
    pub blocked: Option<String>,
    /// What the fetcher should remember for the next poll.
    pub state: FetchState,
}

pub struct Engine {
    store: Store,
    fetcher: Fetcher,
    /// Client for typed channels (sluice-channels' user agent and limits).
    http: reqwest::Client,
    /// Client for dashboard card sources.
    cards_http: reqwest::Client,
    /// Client for event sources (page watcher, price tracker, releases...).
    events_http: reqwest::Client,
    /// What every client above refuses to fetch.
    fetch_policy: sluice_net::FetchPolicy,
    /// Reddit OAuth credentials and token cache, by user.
    reddit_auth: std::sync::Mutex<HashMap<i64, Arc<RedditAuth>>>,
    /// Recent previews by spec (JSON), for subscribing right after.
    previews: std::sync::Mutex<HashMap<String, (tokio::time::Instant, Arc<Preview>)>>,
    poll_interval: Duration,
    concurrency: usize,
    wake: Notify,
    /// Entry ids waiting for full-text extraction, by channel.
    pending_full_text: tokio::sync::Mutex<HashMap<i64, Vec<i64>>>,
    /// Limits background icon lookups.
    icon_permits: Semaphore,
    /// Channels with an icon lookup queued or running.
    icons_pending: std::sync::Mutex<HashSet<i64>>,
    /// A backfill of thin entries is running.
    backfilling: std::sync::atomic::AtomicBool,
    /// YouTube video lookups.
    videos: videos::Videos,
    /// LLM help for world news channels, when the server wires it.
    story_ai: std::sync::RwLock<Option<Arc<dyn crate::worldnews::StoryAi>>>,
    /// World news polls of one channel run one at a time: a poll reads
    /// which articles are already in stories, so two at once (a subscribe
    /// and the scheduler's first check) would each make the same stories.
    /// By channel id.
    worldnews_ingest: std::sync::Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>,
    /// Discover's candidate pool jobs.
    discover: DiscoverState,
    /// Data providers (see `engine/brokers.rs`).
    brokers: std::sync::RwLock<Arc<sluice_brokers::Registry>>,
    /// Copies of expiring media, when the server wires a folder.
    media: std::sync::RwLock<Option<Arc<crate::media::MediaStore>>>,
    /// Hours between polls the Reddit budget plan chose, by channel.
    planned_intervals: std::sync::Mutex<HashMap<i64, u32>>,
}

/// What a check learned about the feed's own icon element: `None` when the
/// feed wasn't parsed (304 or failure), else the icon URL it gives, if any.
type IconHint = Option<Option<String>>;

mod brokers;
pub use brokers::{BrokerBudget, BrokeredError, Chosen, DEFAULT_SPEND_CAP_USD};
mod cards;
mod events;
mod inbound;
pub use inbound::{EmailError, EmailOutcome};
mod videos;
pub use videos::{VIDEO_LOOKUPS_PER_PASS, VIDEO_MAX_ATTEMPTS, VideoReport, hides_shorts};
mod discovery;
mod worldnews;
pub use discovery::DiscoverPollReport;
use discovery::DiscoverState;

/// A feed resolved from user input: where it lives and what's in it.
struct Resolved {
    url: Url,
    response: Response,
    parsed: ParsedFeed,
}

impl Engine {
    /// An engine whose every outbound client is guarded by `fetch_policy`
    /// against fetches into the private network (see `sluice-net`).
    pub fn new(
        store: Store,
        poll_interval_minutes: u32,
        concurrency: usize,
        fetch_policy: sluice_net::FetchPolicy,
    ) -> Result<Arc<Self>, FetchError> {
        Ok(Arc::new(Self {
            store,
            fetcher: Fetcher::new(&fetch_policy)?,
            http: sluice_channels::client(&fetch_policy),
            cards_http: sluice_cards::client_for(&fetch_policy),
            events_http: sluice_events::client_for(&fetch_policy),
            fetch_policy,
            reddit_auth: std::sync::Mutex::default(),
            previews: std::sync::Mutex::default(),
            poll_interval: Duration::from_secs(u64::from(poll_interval_minutes) * 60),
            concurrency: concurrency.max(1),
            wake: Notify::new(),
            pending_full_text: tokio::sync::Mutex::default(),
            icon_permits: Semaphore::new(ICON_CONCURRENCY),
            icons_pending: std::sync::Mutex::default(),
            backfilling: std::sync::atomic::AtomicBool::new(false),
            videos: videos::Videos::default(),
            story_ai: std::sync::RwLock::default(),
            worldnews_ingest: std::sync::Mutex::default(),
            discover: DiscoverState::default(),
            brokers: std::sync::RwLock::default(),
            media: std::sync::RwLock::default(),
            planned_intervals: std::sync::Mutex::default(),
        }))
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// The guarded client for typed channels (lookups, searches, chapters).
    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// The guarded client for dashboard card sources.
    pub fn cards_http(&self) -> &reqwest::Client {
        &self.cards_http
    }

    /// The guarded client for event sources.
    pub fn events_http(&self) -> &reqwest::Client {
        &self.events_http
    }

    /// What the engine's clients refuse to fetch.
    pub fn fetch_policy(&self) -> &sluice_net::FetchPolicy {
        &self.fetch_policy
    }

    /// Makes the scheduler look for due channels now.
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    /// Fetches `url` and parses it as a feed.
    async fn try_feed(&self, url: &Url) -> Result<Resolved, FetchError> {
        match self.fetcher.get(url.as_str(), None, None).await? {
            Fetched::NotModified => Err(FetchError::Status(304)),
            Fetched::Body(response) => match parse::parse_feed(&response.body, &response.url) {
                Ok(parsed) => Ok(Resolved {
                    url: url.clone(),
                    response,
                    parsed,
                }),
                Err(e) => Err(FetchError::Network(e.to_string())),
            },
        }
    }

    /// Resolves user input to a feed: the URL itself if it is one, else a feed
    /// the page advertises, else a feed at a common path on the same site.
    async fn resolve(&self, input: &str) -> Result<Resolved, SubscribeError> {
        let url = Fetcher::parse_url(input)?;
        let response = match self.fetcher.get(url.as_str(), None, None).await? {
            Fetched::Body(r) => r,
            Fetched::NotModified => return Err(SubscribeError::NoFeed(url.to_string())),
        };
        if let Ok(parsed) = parse::parse_feed(&response.body, &response.url) {
            return Ok(Resolved {
                url,
                response,
                parsed,
            });
        }

        let mut tried = Vec::new();
        if response.looks_like_html() {
            for candidate in discover::find_feed_links(&response.body, &response.url) {
                if let Ok(candidate_url) = Url::parse(&candidate.url) {
                    tried.push(candidate_url.clone());
                    if let Ok(found) = self.try_feed(&candidate_url).await {
                        return Ok(found);
                    }
                }
            }
        }
        for path in discover::COMMON_PATHS {
            if let Ok(candidate_url) = response.url.join(path)
                && !tried.contains(&candidate_url)
                && let Ok(found) = self.try_feed(&candidate_url).await
            {
                return Ok(found);
            }
        }
        Err(SubscribeError::NoFeed(url.to_string()))
    }

    /// Lists the feeds found at `input`, without subscribing.
    pub async fn discover(&self, input: &str) -> Result<Vec<Candidate>, SubscribeError> {
        let url = Fetcher::parse_url(input)?;
        let response = match self.fetcher.get(url.as_str(), None, None).await? {
            Fetched::Body(r) => r,
            Fetched::NotModified => return Ok(vec![]),
        };
        if let Ok(parsed) = parse::parse_feed(&response.body, &response.url) {
            return Ok(vec![Candidate {
                url: url.to_string(),
                title: parsed.title,
                kind: "rss",
            }]);
        }
        let mut found = if response.looks_like_html() {
            discover::find_feed_links(&response.body, &response.url)
        } else {
            vec![]
        };
        if found.is_empty() {
            for path in discover::COMMON_PATHS {
                if let Ok(candidate_url) = response.url.join(path)
                    && let Ok(r) = self.try_feed(&candidate_url).await
                {
                    found.push(Candidate {
                        url: r.url.to_string(),
                        title: r.parsed.title,
                        kind: "rss",
                    });
                    break;
                }
            }
        }
        Ok(found)
    }

    /// Subscribes `user_id` to the feed at (or advertised by) `input` as a
    /// new channel in `feed_ids` (which may be none), and stores its current
    /// entries straight away.
    pub async fn subscribe(
        self: &Arc<Self>,
        user_id: i64,
        input: &str,
        feed_ids: &[i64],
        title: Option<&str>,
    ) -> Result<Channel, SubscribeError> {
        for id in feed_ids {
            self.store.feed(user_id, *id).await?;
        }
        if let Ok(url) = Fetcher::parse_url(input)
            && let Some(existing) = self.store.channel_by_url(user_id, url.as_str()).await?
        {
            return Err(SubscribeError::AlreadySubscribed(existing.id));
        }
        let resolved = self.resolve(input).await?;
        if let Some(existing) = self
            .store
            .channel_by_url(user_id, resolved.url.as_str())
            .await?
        {
            return Err(SubscribeError::AlreadySubscribed(existing.id));
        }

        let title = title
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .or(resolved.parsed.title.clone());
        let channel = self
            .store
            .create_channel(
                user_id,
                resolved.url.as_str(),
                title.as_deref(),
                resolved.parsed.site_url.as_deref(),
            )
            .await
            .map_err(|e| match e {
                StoreError::Conflict(_) => SubscribeError::AlreadySubscribed(0),
                other => SubscribeError::Store(other),
            })?;
        // Don't leave a half-created channel behind if storing its entries fails.
        let stored = async {
            for id in feed_ids {
                self.store.add_to_feed(user_id, *id, channel.id).await?;
            }
            let mut entries = resolved.parsed.entries.clone();
            social::mark_feed_entries(&channel.feed_url, &resolved.parsed, &mut entries);
            self.ingest(&channel, entries, true, false).await?;
            // A site address that led to this feed finds it in lookups too.
            self.store
                .add_lookup_keys(
                    channel.id,
                    &extra_keys(&rss_config(input), &rss_config(&channel.feed_url)),
                )
                .await?;
            self.store
                .record_fetch_ok(
                    channel.id,
                    resolved.response.etag.as_deref(),
                    resolved.response.last_modified.as_deref(),
                    resolved.parsed.site_url.as_deref(),
                    None,
                    &self.next_check(&channel, 0),
                )
                .await
        }
        .await;
        if let Err(err) = stored {
            if let Err(cleanup) = self.store.delete_channel(user_id, channel.id).await {
                tracing::error!(channel_id = channel.id, error = %cleanup, "could not remove partly created channel");
            }
            return Err(err.into());
        }
        tracing::info!(channel_id = channel.id, url = %channel.feed_url, entries = resolved.parsed.entries.len(), "subscribed");
        self.spawn_icon_lookup(channel.id, Some(resolved.parsed.icon_url.clone()));
        self.spawn_video_lookups();
        self.fetch_full_texts_for(&channel).await;
        Ok(self.store.channel(user_id, channel.id).await?)
    }

    fn next_check(&self, channel: &Channel, error_count: i64) -> String {
        // Channels read through a data provider: each poll is a paid (or
        // counted) call, polled on their own, slower rhythm.
        let interval = self
            .broker_interval_hours(channel)
            .map_or(self.poll_interval, |h| {
                Duration::from_secs(u64::from(h.max(1)) * 3600)
            });
        let base = if error_count <= 0 {
            interval
        } else {
            let factor = 1u32 << u32::try_from(error_count.min(6)).unwrap_or(6);
            (interval * factor).min(MAX_BACKOFF.max(interval))
        };
        // Spread channels over five minutes so they don't all fire together.
        let jitter = Duration::from_secs(u64::try_from(channel.id.rem_euclid(300)).unwrap_or(0));
        let delta = chrono::Duration::from_std(base + jitter).unwrap_or(chrono::Duration::hours(1));
        time::format(time::now() + delta)
    }

    /// Runs new entries through the pipeline (stale-on-arrival, dedup,
    /// rules) and stores them. Entries the channel already had are only refreshed.
    ///
    /// With `supersede`, a new entry repeating another channel's entry is
    /// kept, and the earlier one gives way to it instead (newsletters: the
    /// email has the whole post, the feed often only a teaser).
    async fn ingest(
        &self,
        channel: &Channel,
        mut entries: Vec<NewEntry>,
        first_fetch: bool,
        supersede: bool,
    ) -> Result<UpsertOutcome, StoreError> {
        let guids: Vec<&str> = entries.iter().map(|e| e.guid.as_str()).collect();
        let known = self.store.known_guids(channel.id, &guids).await?;
        let compiled = rules::compile(self.store.rules(channel.user_id).await?);
        let feed_ids = self.store.channel_feed_ids(channel.id).await?;
        let stale_cutoff = if first_fetch {
            Retention::days(
                self.store
                    .effective_retention(channel)
                    .await?
                    .stale_after_days,
            )
            .map(|d| time::format(time::now() - chrono::Duration::days(d)))
        } else {
            None
        };
        // Within one fetch: (canonical URL, fingerprint) already seen.
        let mut batch: HashMap<(Option<String>, Option<String>), ()> = HashMap::new();
        let mut wants_full_text = Vec::new();
        // Thin entries with an article to fetch, by index.
        let mut auto_full_text = Vec::new();
        let style = thin::style_for(&channel.channel_type, &channel.feed_url);
        // (new entry's index, the other channel's entry it replaces)
        let mut superseded: Vec<(usize, i64)> = Vec::new();

        for (index, e) in entries.iter_mut().enumerate() {
            // Known entries too: a refresh that changes the text updates it.
            let verdict = thin::assess(
                style,
                &e.url,
                e.comments_url.as_deref(),
                &e.content,
                &e.enclosures,
            );
            e.ingest.thin = Some(verdict.thin);
            if e.comments_url.is_none() {
                e.comments_url = verdict.comments_url;
            }
            if known.contains(&e.guid) {
                continue;
            }
            if verdict.thin && verdict.article_url.is_some() {
                auto_full_text.push(index);
            }
            let ingest = &mut e.ingest;
            ingest.canonical_url = dedup::canonical_url(&e.url);
            ingest.fingerprint = dedup::fingerprint(&e.title);

            let key = (ingest.canonical_url.clone(), ingest.fingerprint.clone());
            if (key.0.is_some() || key.1.is_some()) && batch.insert(key, ()).is_some() {
                ingest.status = Some(EntryStatus::Removed);
                continue;
            }
            if let Some(dup) = self.duplicate_of(channel, e).await? {
                let elsewhere = supersede
                    && self
                        .store
                        .entry(channel.user_id, dup)
                        .await
                        .is_ok_and(|d| d.channel_id != channel.id);
                if elsewhere {
                    superseded.push((index, dup));
                } else {
                    e.ingest.duplicate_of = Some(dup);
                    e.ingest.status = Some(EntryStatus::Removed);
                    continue;
                }
            }
            if let (Some(cutoff), Some(published)) = (&stale_cutoff, &e.published_at)
                && published < cutoff
            {
                e.ingest.status = Some(EntryStatus::Read);
            }
            let subject = rules::Subject {
                channel_id: channel.id,
                feed_ids: &feed_ids,
                title: &e.title,
                author: e.author.as_deref().unwrap_or(""),
                url: &e.url,
                content: &e.content,
            };
            let mut ingest = std::mem::take(&mut e.ingest);
            let effects = rules::apply(&compiled, &subject, &mut ingest);
            e.ingest = ingest;
            if effects.full_text {
                wants_full_text.push(index);
            }
        }

        let (outcome, inserted) = self
            .store
            .upsert_entries(channel.user_id, channel.id, &entries)
            .await?;
        for (index, id) in &inserted {
            if let Some((_, old)) = superseded.iter().find(|(i, _)| i == index) {
                self.store
                    .supersede_entry(channel.user_id, *old, *id)
                    .await?;
            }
        }
        // Rule-requested full text is remembered as pending on the entry list;
        // channels with full text on get it for every new entry.
        let mut pending = self.pending_full_text.lock().await;
        for (index, id) in inserted {
            let status = entries[index].ingest.status;
            let removed = status == Some(EntryStatus::Removed);
            // Website channels only know a title and an address: their
            // entries need the article to be readable.
            let website = channel.channel_type == ChannelKind::Website.as_str();
            // Thin entries get their article whatever the channel says,
            // unless they arrived already read (stale on arrival).
            let thin = auto_full_text.contains(&index) && status != Some(EntryStatus::Read);
            if !removed
                && (channel.full_text || website || thin || wants_full_text.contains(&index))
            {
                pending.entry(channel.id).or_default().push(id);
            }
        }
        Ok(outcome)
    }

    /// An earlier entry that `e` repeats. Across channels a shared canonical
    /// URL is enough; within one channel the title must match too, because
    /// some feeds link every item to the same page.
    async fn duplicate_of(
        &self,
        channel: &Channel,
        e: &NewEntry,
    ) -> Result<Option<i64>, StoreError> {
        let since = time::format(time::now() - chrono::Duration::days(FINGERPRINT_DAYS));
        let Some((id, other_channel, other_fp)) = self
            .store
            .find_duplicate(
                channel.user_id,
                e.ingest.canonical_url.as_deref(),
                e.ingest.fingerprint.as_deref(),
                &since,
            )
            .await?
        else {
            return Ok(None);
        };
        if other_channel == channel.id && other_fp != e.ingest.fingerprint {
            return Ok(None);
        }
        Ok(Some(id))
    }

    /// Fetches full text for entries queued during the last ingest of `channel`.
    async fn fetch_full_texts_for(&self, channel: &Channel) {
        let ids = self
            .pending_full_text
            .lock()
            .await
            .remove(&channel.id)
            .unwrap_or_default();
        // Thin entries past the limit are left to the backfill.
        for id in ids.into_iter().take(FULL_TEXT_PER_REFRESH) {
            let thin = matches!(
                self.store.entry(channel.user_id, id).await,
                Ok(Entry {
                    thin: Some(true),
                    ..
                })
            );
            let result = if thin {
                self.auto_full_text(channel.user_id, id).await
            } else {
                self.full_text(channel.user_id, id).await
            };
            if let Err(e) = result {
                tracing::debug!(entry_id = id, error = %e, "full text extraction failed");
            }
        }
    }

    /// Fetches the entry's web page, extracts the article and stores it in
    /// place of the feed's content when it has more to say. For a thin
    /// social post (just a link) the linked article is fetched and added
    /// below the post.
    pub async fn full_text(&self, user_id: i64, entry_id: i64) -> Result<Entry, FullTextError> {
        let entry = self.store.entry(user_id, entry_id).await?;
        let channel = self.store.channel(user_id, entry.channel_id).await?;
        let original = self.original_content(&entry).await?;
        let verdict = self.verdict(&channel, &entry, &original);
        match verdict.article_url {
            Some(article) if verdict.thin => {
                self.extract_into(&entry, &channel, &article, verdict.keep_post)
                    .await
            }
            _ => {
                let url = entry.url.clone();
                self.extract_into(&entry, &channel, &url, false).await
            }
        }
    }

    /// The thin-content verdict on a stored entry whose content as the
    /// channel sent it is `content`.
    fn verdict(&self, channel: &Channel, entry: &Entry, content: &str) -> thin::Verdict {
        // An event channel's posts are Sluice's own text: never replaced
        // by the page they link to.
        if sluice_events::is_event_type(&channel.channel_type) {
            return thin::Verdict::default();
        }
        thin::assess(
            thin::style_for(&channel.channel_type, &channel.feed_url),
            &entry.url,
            entry.comments_url.as_deref(),
            content,
            &entry.enclosures(),
        )
    }

    /// The entry's content as the channel sent it (before any extraction).
    async fn original_content(&self, entry: &Entry) -> Result<String, StoreError> {
        if entry.full_text_at.is_none() {
            return Ok(entry.content.clone());
        }
        Ok(self
            .store
            .feed_content(entry.id)
            .await?
            .unwrap_or_else(|| entry.content.clone()))
    }

    /// Fetches the article of a thin entry without being asked, counting
    /// the attempt: after [`THIN_MAX_ATTEMPTS`] it isn't tried again. A
    /// link that isn't an article (a video, a PDF) is given up on at once.
    pub async fn auto_full_text(
        &self,
        user_id: i64,
        entry_id: i64,
    ) -> Result<Entry, FullTextError> {
        let entry = self.store.entry(user_id, entry_id).await?;
        if entry.full_text_at.is_some() {
            return Ok(entry);
        }
        let channel = self.store.channel(user_id, entry.channel_id).await?;
        let verdict = self.verdict(&channel, &entry, &entry.content);
        let Some(article) = verdict.article_url.filter(|_| verdict.thin) else {
            self.store
                .count_full_text_attempt(entry.id, THIN_MAX_ATTEMPTS)
                .await?;
            return Err(FullTextError::NotAPage);
        };
        self.store.count_full_text_attempt(entry.id, 0).await?;
        self.extract_into(&entry, &channel, &article, verdict.keep_post)
            .await
    }

    /// Fetches `page`, extracts its article and stores it as the entry's
    /// content (below the entry's own text when `keep_post`).
    async fn extract_into(
        &self,
        entry: &Entry,
        channel: &Channel,
        page: &str,
        keep_post: bool,
    ) -> Result<Entry, FullTextError> {
        let page_url = Url::parse(page).map_err(|_| FullTextError::NoUrl)?;
        let response = match self.fetcher.get(page_url.as_str(), None, None).await? {
            Fetched::Body(r) => r,
            Fetched::NotModified => return Err(FullTextError::NothingFound),
        };
        if !response.looks_like_html() {
            return Err(FullTextError::NotAPage);
        }
        let html = String::from_utf8_lossy(&response.body);
        // The channel's selector is for its own site, not for sites its
        // posts link to.
        let selector = if keep_post {
            None
        } else {
            channel.scraper_selector.as_deref()
        };
        let article = extract::extract_article(&html, &response.url, selector)
            .ok_or(FullTextError::NothingFound)?;
        // Keep the channel's own text when the page yields less (a paywall stub,
        // a cookie wall). A second extraction always replaces the first.
        let own = thin::strip_boilerplate(&entry.content);
        if entry.full_text_at.is_none()
            && extract::word_count(&article) <= extract::word_count(&own)
        {
            return Err(FullTextError::NothingFound);
        }
        let content = if keep_post {
            // The post as the channel sent it (a second extraction starts
            // from the stored original).
            let post = self.original_content(entry).await?;
            format!("{}<hr>{article}", thin::strip_boilerplate(&post))
        } else {
            article
        };
        self.store.set_full_content(entry.id, &content).await?;
        Ok(self.store.entry(entry.user_id, entry.id).await?)
    }

    /// Looks at recent entries stored before Sluice checked for thin
    /// content, then fetches the article of up to
    /// [`THIN_BACKFILL_PER_CYCLE`] thin entries (unread or saved, published
    /// in the last two weeks, without full text, tried fewer than
    /// [`THIN_MAX_ATTEMPTS`] times), newest first, one at a time.
    pub async fn backfill_thin(&self) -> Result<BackfillReport, StoreError> {
        let mut report = BackfillReport::default();
        let since = time::format(time::now() - chrono::Duration::days(THIN_BACKFILL_DAYS));
        let mut channels: HashMap<i64, Option<Channel>> = HashMap::new();
        loop {
            let batch = self
                .store
                .entries_to_classify(&since, THIN_CLASSIFY_BATCH)
                .await?;
            for entry in &batch {
                if let std::collections::hash_map::Entry::Vacant(slot) =
                    channels.entry(entry.channel_id)
                {
                    slot.insert(match self.store.channel_any_user(entry.channel_id).await {
                        Ok(channel) => Some(channel),
                        Err(StoreError::NotFound) => None,
                        Err(e) => return Err(e),
                    });
                }
                let verdict = match &channels[&entry.channel_id] {
                    Some(channel) if channel.is_fetched() => {
                        self.verdict(channel, entry, &entry.content)
                    }
                    // Saved pages and digests are never thin.
                    _ => thin::Verdict::default(),
                };
                let comments = entry
                    .comments_url
                    .is_none()
                    .then_some(verdict.comments_url.as_deref())
                    .flatten();
                self.store
                    .set_thin(entry.id, verdict.thin, comments)
                    .await?;
                report.classified += 1;
                report.found_thin += usize::from(verdict.thin);
            }
            if batch.len() < usize::try_from(THIN_CLASSIFY_BATCH).unwrap_or(usize::MAX) {
                break;
            }
        }
        let backlog = self
            .store
            .thin_backlog(&since, THIN_MAX_ATTEMPTS, THIN_BACKFILL_PER_CYCLE)
            .await?;
        for (user_id, id) in backlog {
            match self.auto_full_text(user_id, id).await {
                Ok(_) => report.fetched += 1,
                Err(FullTextError::Store(e)) => return Err(e),
                Err(e) => {
                    tracing::debug!(entry_id = id, error = %e, "full text for thin entry failed");
                    report.failed += 1;
                }
            }
        }
        Ok(report)
    }

    /// Runs [`Engine::backfill_thin`] in the background unless a pass is
    /// already running.
    fn spawn_backfill(self: &Arc<Self>) {
        use std::sync::atomic::Ordering;
        if self.backfilling.swap(true, Ordering::AcqRel) {
            return;
        }
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            match engine.backfill_thin().await {
                Ok(r) if r.classified + r.fetched + r.failed > 0 => tracing::info!(
                    classified = r.classified,
                    found_thin = r.found_thin,
                    fetched = r.fetched,
                    failed = r.failed,
                    "thin entries backfilled"
                ),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "thin entry backfill failed"),
            }
            engine.backfilling.store(false, Ordering::Release);
        });
    }

    /// Saves `ids` for later, or takes them off the list. Newly saved entries
    /// get their full article fetched in the background, so they stay
    /// readable after the site changes or the channel moves on.
    pub async fn set_saved(
        self: &Arc<Self>,
        user_id: i64,
        ids: &[i64],
        saved: bool,
    ) -> Result<u64, StoreError> {
        let changed = self.store.set_saved(user_id, ids, saved).await?;
        if saved && changed > 0 {
            let engine = Arc::clone(self);
            let ids = ids.to_vec();
            tokio::spawn(async move {
                for id in ids.into_iter().take(SAVE_FULL_TEXT_MAX) {
                    let wanted = match engine.store.entry(user_id, id).await {
                        Ok(e) => e.saved_at.is_some() && e.full_text_at.is_none(),
                        Err(_) => false,
                    };
                    if wanted && let Err(e) = engine.full_text(user_id, id).await {
                        tracing::debug!(entry_id = id, error = %e, "full text for saved entry failed");
                    }
                }
            });
        }
        Ok(changed)
    }

    /// Saves any web page for later. A page Sluice already has an entry for
    /// (by canonical URL) saves that entry; otherwise the page is fetched,
    /// its article extracted and stored in the "Saved pages" channel.
    pub async fn save_url(self: &Arc<Self>, user_id: i64, input: &str) -> Result<Entry, SaveError> {
        let url = Fetcher::parse_url(input)?;
        let canonical = dedup::canonical_url(url.as_str());
        if let Some(canonical) = &canonical
            && let Some(id) = self
                .store
                .entry_by_canonical_url(user_id, canonical)
                .await?
            && self.store.entry(user_id, id).await?.pruned_at.is_none()
        {
            self.set_saved(user_id, &[id], true).await?;
            return Ok(self.store.entry(user_id, id).await?);
        }
        let mut page = NewPage {
            url: url.to_string(),
            canonical_url: canonical,
            title: url.to_string(),
            author: None,
            content: String::new(),
            published_at: None,
            extracted: false,
        };
        match self.fetcher.get(url.as_str(), None, None).await? {
            Fetched::Body(response) if response.looks_like_html() => {
                let html = String::from_utf8_lossy(&response.body);
                let read = extract::read_page(&html, &response.url);
                page.url = response.url.to_string();
                page.title = read.title;
                page.author = read.byline;
                page.published_at = read.published;
                if let Some(content) = read.content {
                    page.content = content;
                    page.extracted = true;
                }
            }
            // A PDF, an image or a 304: keep the link with its address as title.
            Fetched::Body(_) | Fetched::NotModified => {}
        }
        let entry = self.store.save_page(user_id, &page).await?;
        tracing::info!(entry_id = entry.id, "page saved");
        // A saved video gets its length and kind like any other.
        self.spawn_video_lookups();
        Ok(entry)
    }

    /// Retention for every channel, then change-log compaction.
    pub async fn maintain(&self) -> Result<MaintenanceReport, StoreError> {
        let mut report = MaintenanceReport::default();
        for channel in self.store.all_channels().await? {
            let policy = self.store.effective_retention(&channel).await?;
            report.prune += self.store.prune_channel(channel.id, policy).await?;
            report.channels += 1;
        }
        report.log_rows_compacted = self.store.compact_changes().await?;
        report.icons_removed = self.store.prune_icons().await?;
        report.media_removed = self.maintain_media().await;
        self.store.optimize().await?;
        Ok(report)
    }

    /// Checks one channel for new entries. Looks for the channel's icon in
    /// the background when it's due (never looked for, or not for 30 days).
    pub async fn refresh(self: &Arc<Self>, channel: &Channel) -> RefreshOutcome {
        let (outcome, hint) = self.check(channel).await;
        if matches!(outcome, RefreshOutcome::Updated { inserted, .. } if inserted > 0) {
            self.spawn_video_lookups();
        }
        if !matches!(outcome, RefreshOutcome::Failed(_))
            && channel.is_fetched()
            && icon_due(channel)
        {
            self.spawn_icon_lookup(channel.id, hint);
        }
        outcome
    }

    /// Checks one channel now, for a user waiting on the answer. A channel
    /// without an icon gets another try at finding one before this returns.
    pub async fn refresh_now(self: &Arc<Self>, channel: &Channel) -> RefreshOutcome {
        let (outcome, hint) = self.check(channel).await;
        if matches!(outcome, RefreshOutcome::Updated { inserted, .. } if inserted > 0) {
            self.spawn_video_lookups();
        }
        if !matches!(outcome, RefreshOutcome::Failed(_))
            && channel.is_fetched()
            && (channel.icon_id.is_none() || icon_due(channel))
            && self.claim_icon_lookup(channel.id)
        {
            self.update_icon(channel.id, hint).await;
            self.release_icon_lookup(channel.id);
        }
        outcome
    }

    async fn check(&self, channel: &Channel) -> (RefreshOutcome, IconHint) {
        // Reddit is set aside: its channels are kept but never fetched.
        if channel.is_fetched() && channel.is_retired() {
            return (
                RefreshOutcome::Failed(sluice_channels::REDDIT_RETIRED_MESSAGE.into()),
                None,
            );
        }
        // Newsletters arrive by email; there is nothing to fetch.
        if !channel.is_polled() {
            return (RefreshOutcome::NotModified, None);
        }
        if sluice_cards::is_card_type(&channel.channel_type) {
            return self.check_card(channel).await;
        }
        if sluice_events::is_event_type(&channel.channel_type) {
            return self.check_event(channel).await;
        }
        if !channel.is_rss() {
            return self.check_typed(channel).await;
        }
        let mut hint = None;
        let result = async {
            match self
                .fetcher
                .get(
                    &channel.feed_url,
                    channel.etag.as_deref(),
                    channel.last_modified.as_deref(),
                )
                .await
                .map_err(|e| CheckError::Source(e.to_string()))?
            {
                Fetched::NotModified => {
                    self.store
                        .record_fetch_ok(
                            channel.id,
                            channel.etag.as_deref(),
                            channel.last_modified.as_deref(),
                            None,
                            None,
                            &self.next_check(channel, 0),
                        )
                        .await?;
                    Ok(RefreshOutcome::NotModified)
                }
                Fetched::Body(response) => {
                    let parsed = parse::parse_feed(&response.body, &response.url)
                        .map_err(|e| CheckError::Source(e.to_string()))?;
                    hint = Some(parsed.icon_url.clone());
                    let first_fetch = channel.last_checked_at.is_none();
                    let mut entries = parsed.entries.clone();
                    social::mark_feed_entries(&channel.feed_url, &parsed, &mut entries);
                    let outcome = self.ingest(channel, entries, first_fetch, false).await?;
                    self.store
                        .record_fetch_ok(
                            channel.id,
                            response.etag.as_deref(),
                            response.last_modified.as_deref(),
                            parsed.site_url.as_deref(),
                            parsed.title.as_deref(),
                            &self.next_check(channel, 0),
                        )
                        .await?;
                    Ok::<_, CheckError>(RefreshOutcome::Updated {
                        inserted: outcome.inserted,
                        updated: outcome.updated,
                    })
                }
            }
        }
        .await;

        match result {
            Ok(outcome) => {
                if let RefreshOutcome::Updated { inserted, updated } = outcome
                    && inserted + updated > 0
                {
                    tracing::info!(
                        channel_id = channel.id,
                        inserted,
                        updated,
                        "channel refreshed"
                    );
                    if inserted > 0 {
                        self.fetch_full_texts_for(channel).await;
                    }
                }
                (outcome, hint)
            }
            Err(CheckError::Store(err)) => (self.database_failed(channel, &err).await, None),
            Err(CheckError::Source(message)) => {
                tracing::warn!(channel_id = channel.id, url = %channel.feed_url, error = %message, "channel check failed");
                let next = self.next_check(channel, channel.error_count + 1);
                if let Err(e) = self
                    .store
                    .record_fetch_error(channel.id, &message, &next)
                    .await
                {
                    tracing::error!(channel_id = channel.id, error = %e, "could not record fetch error");
                }
                (RefreshOutcome::Failed(message), None)
            }
        }
    }

    /// Sluice's own database failed while storing a check's results (most
    /// likely busy). That says nothing about the channel: it isn't recorded
    /// as the channel's error, and the channel is tried again soon.
    async fn database_failed(&self, channel: &Channel, err: &StoreError) -> RefreshOutcome {
        tracing::warn!(channel_id = channel.id, busy = err.is_busy(), error = %err, "database error during channel check; retrying soon");
        let next =
            time::format(time::now() + chrono::Duration::from_std(DB_RETRY).unwrap_or_default());
        if let Err(e) = self.store.postpone_check(channel.id, &next).await {
            tracing::warn!(channel_id = channel.id, error = %e, "could not reschedule channel");
        }
        RefreshOutcome::Failed("database busy, try again shortly".into())
    }

    // ---- typed channels (sluice-channels) -------------------------------------

    /// Reddit credentials for `user_id`, when the spec is a Reddit channel
    /// and the user set a client id. The token cache lives as long as the
    /// client id stays the same.
    async fn reddit_auth(
        &self,
        user_id: i64,
        spec: &ChannelSpec,
    ) -> Result<Option<Arc<RedditAuth>>, StoreError> {
        if spec.kind() != ChannelKind::Reddit {
            return Ok(None);
        }
        let Some(client_id) = self
            .store
            .integration(user_id, sluice_store::REDDIT_CLIENT_ID)
            .await?
        else {
            self.lock_reddit().remove(&user_id);
            return Ok(None);
        };
        if let Some(auth) = self.lock_reddit().get(&user_id)
            && auth.client_id() == client_id
        {
            return Ok(Some(Arc::clone(auth)));
        }
        let device_id = self.store.reddit_device_id(user_id).await?;
        let auth = Arc::new(RedditAuth::new(client_id, device_id));
        self.lock_reddit().insert(user_id, Arc::clone(&auth));
        Ok(Some(auth))
    }

    fn lock_reddit(&self) -> std::sync::MutexGuard<'_, HashMap<i64, Arc<RedditAuth>>> {
        self.reddit_auth
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The user's api.nasa.gov key, for APOD channels.
    async fn nasa_key(&self, user_id: i64, spec: &ChannelSpec) -> Option<String> {
        if spec.kind() != ChannelKind::Apod {
            return None;
        }
        self.store
            .integration(user_id, sluice_store::NASA_API_KEY)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(user_id, error = %e, "could not read the NASA key; using DEMO_KEY");
                None
            })
    }

    /// Fetches a typed channel with the user's credentials (see
    /// [`Engine::reddit_auth`]).
    async fn fetch_typed(
        &self,
        auth: Option<&RedditAuth>,
        nasa_api_key: Option<&str>,
        spec: &ChannelSpec,
        state: &FetchState,
    ) -> Result<FetchOutcome, ChannelError> {
        let options = FetchOptions {
            reddit: auth,
            nasa_api_key,
        };
        sluice_channels::fetch_with(spec, &self.http, state, &options).await
    }

    /// The message stored for a failed check: blocked services get the
    /// friendly text, plus a hint when a Reddit client id would help.
    async fn typed_error_message(
        &self,
        user_id: i64,
        kind: ChannelKind,
        err: &ChannelError,
    ) -> String {
        if !err.is_blocked() {
            return err.to_string();
        }
        if kind == ChannelKind::Reddit {
            let has_client_id = self
                .store
                .integration(user_id, sluice_store::REDDIT_CLIENT_ID)
                .await
                .ok()
                .flatten()
                .is_some();
            if !has_client_id {
                return format!(
                    "{}. Adding a Reddit app client id (integrations) usually fixes this",
                    sluice_channels::REDDIT_BLOCKED_MESSAGE
                );
            }
        }
        match err {
            ChannelError::Blocked(message) => message.clone(),
            other => other.to_string(),
        }
    }

    /// When to try again after an error: the usual backoff, but at least
    /// six hours after a service refused Sluice.
    fn next_check_after_error(&self, channel: &Channel, blocked: bool) -> String {
        let usual = self.next_check(channel, channel.error_count + 1);
        if !blocked {
            return usual;
        }
        let floor = time::format(
            time::now() + chrono::Duration::from_std(BLOCKED_BACKOFF).unwrap_or_default(),
        );
        usual.max(floor)
    }

    /// Checks a channel that isn't a plain feed.
    async fn check_typed(&self, channel: &Channel) -> (RefreshOutcome, IconHint) {
        let spec = match typed::spec_of(channel) {
            Ok(spec) => spec,
            Err(e) => {
                let message = e.to_string();
                let next = self.next_check(channel, channel.error_count + 1);
                if let Err(e) = self
                    .store
                    .record_fetch_error(channel.id, &message, &next)
                    .await
                {
                    tracing::error!(channel_id = channel.id, error = %e, "could not record fetch error");
                }
                return (RefreshOutcome::Failed(message), None);
            }
        };
        let state: FetchState = channel
            .fetch_state
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        // Without the stored client id the fetch may be refused and that
        // recorded as the channel's error: a database failure here is
        // handled like one while storing.
        let auth = match self.reddit_auth(channel.user_id, &spec).await {
            Ok(auth) => auth,
            Err(e) => return (self.database_failed(channel, &e).await, None),
        };
        let nasa = self.nasa_key(channel.user_id, &spec).await;
        let fetched = if spec.config.broker().is_some() {
            match self
                .fetch_brokered(channel.user_id, Some(channel.id), &spec, "poll")
                .await
            {
                Ok(outcome) => Ok(outcome),
                Err(BrokeredError::Store(e)) => {
                    return (self.database_failed(channel, &e).await, None);
                }
                // A cap: nothing more until the month turns (or the cap moves).
                Err(BrokeredError::Cap(message)) => {
                    tracing::info!(channel_id = channel.id, %message, "data provider cap reached");
                    let next = next_month_start().max(self.next_check(channel, 0));
                    if let Err(e) = self
                        .store
                        .record_fetch_error(channel.id, &message, &next)
                        .await
                    {
                        tracing::error!(channel_id = channel.id, error = %e, "could not record fetch error");
                    }
                    return (RefreshOutcome::Failed(message), None);
                }
                Err(BrokeredError::Channel(e)) => Err(e),
            }
        } else {
            self.fetch_typed(auth.as_deref(), nasa.as_deref(), &spec, &state)
                .await
        };
        let result = match fetched {
            Ok(outcome) if outcome.not_modified => self
                .store
                .record_fetch_ok(
                    channel.id,
                    None,
                    None,
                    None,
                    None,
                    &self.next_check(channel, 0),
                )
                .await
                .map(|()| RefreshOutcome::NotModified),
            Ok(outcome) => {
                let first_fetch = channel.last_checked_at.is_none();
                async {
                    let stored = self
                        .ingest_typed(channel, &outcome.posts, first_fetch)
                        .await?;
                    let state = serde_json::to_string(&outcome.state).ok();
                    self.store
                        .set_fetch_state(channel.id, state.as_deref())
                        .await?;
                    self.store
                        .record_fetch_ok(
                            channel.id,
                            None,
                            None,
                            None,
                            outcome.title.as_deref(),
                            &self.next_check(channel, 0),
                        )
                        .await?;
                    Ok::<_, StoreError>(RefreshOutcome::Updated {
                        inserted: stored.inserted,
                        updated: stored.updated,
                    })
                }
                .await
            }
            Err(err) => {
                let message = self
                    .typed_error_message(channel.user_id, spec.kind(), &err)
                    .await;
                let next = self.next_check_after_error(channel, err.is_blocked());
                tracing::warn!(channel_id = channel.id, kind = %spec.kind(), error = %message, "channel check failed");
                if let Err(e) = self
                    .store
                    .record_fetch_error(channel.id, &message, &next)
                    .await
                {
                    tracing::error!(channel_id = channel.id, error = %e, "could not record fetch error");
                }
                return (RefreshOutcome::Failed(message), None);
            }
        };
        match result {
            Ok(outcome) => {
                if let RefreshOutcome::Updated { inserted, .. } = outcome
                    && inserted > 0
                {
                    tracing::info!(channel_id = channel.id, inserted, "channel refreshed");
                    self.fetch_full_texts_for(channel).await;
                }
                // Typed channels have no feed document with an icon element:
                // the lookup goes straight to the site.
                (outcome, Some(None))
            }
            Err(err) => (self.database_failed(channel, &err).await, None),
        }
    }

    /// Stores fetched posts of a typed channel. New posts go through the
    /// whole pipeline (sanitising, dedup, rules, full text, then AI triage);
    /// posts the channel already has only get their engagement refreshed
    /// (API kinds return a post again on every poll while it qualifies, so
    /// this is how scores move and thresholds are crossed). Feed-like kinds
    /// (YouTube, GitHub...) also refresh changed text, like rss channels.
    pub async fn ingest_typed(
        &self,
        channel: &Channel,
        posts: &[FetchedPost],
        first_fetch: bool,
    ) -> Result<UpsertOutcome, StoreError> {
        let kind = channel
            .channel_type
            .parse::<ChannelKind>()
            .unwrap_or(ChannelKind::Rss);
        // World news: articles become stories, one entry each.
        // The first fetch (subscribing) goes without the AI: it would keep
        // the person waiting, and the next check comes soon.
        if kind == ChannelKind::Worldnews {
            return self
                .ingest_worldnews_with(channel, posts, !first_fetch)
                .await;
        }
        // Media of data-provider posts expires: keep copies first.
        let localized;
        let posts = if kind.broker_platform().is_some() {
            let mut copy = posts.to_vec();
            self.localize_media(channel.user_id, &mut copy).await;
            localized = copy;
            &localized[..]
        } else {
            posts
        };
        let outcome = self.ingest_posts(channel, kind, posts, first_fetch).await?;
        self.store_extras(channel, kind, posts).await?;
        Ok(outcome)
    }

    /// Stores what posts carry beside their entry: kind-specific extras,
    /// and podcast durations (in `duration_seconds`, like videos').
    async fn store_extras(
        &self,
        channel: &Channel,
        kind: ChannelKind,
        posts: &[FetchedPost],
    ) -> Result<(), StoreError> {
        let extras: Vec<(&str, String)> = posts
            .iter()
            .filter_map(|p| {
                Some((
                    p.guid.as_str(),
                    serde_json::to_string(p.extra.as_ref()?).ok()?,
                ))
            })
            .collect();
        self.store.set_entry_extras(channel.id, &extras).await?;
        if kind == ChannelKind::Podcast {
            let durations: Vec<(&str, i64)> = posts
                .iter()
                .filter_map(|p| {
                    let d = p.extra.as_ref()?.get("duration")?.as_i64()?;
                    (d > 0).then_some((p.guid.as_str(), d))
                })
                .collect();
            self.store.set_durations(channel.id, &durations).await?;
        }
        Ok(())
    }

    /// [`Engine::ingest_typed`] for kinds whose posts are entries.
    async fn ingest_posts(
        &self,
        channel: &Channel,
        kind: ChannelKind,
        posts: &[FetchedPost],
        first_fetch: bool,
    ) -> Result<UpsertOutcome, StoreError> {
        let api = typed::is_api_kind(kind);
        let mut seen = HashSet::new();
        let entries: Vec<NewEntry> = posts
            .iter()
            .filter(|p| !p.guid.is_empty() && seen.insert(p.guid.clone()))
            .map(|p| typed::to_entry_of(kind, p))
            .collect();
        let guids: Vec<&str> = entries.iter().map(|e| e.guid.as_str()).collect();
        let known = self.store.known_guids(channel.id, &guids).await?;
        let refreshed: Vec<(&str, f64)> = entries
            .iter()
            .filter(|e| known.contains(&e.guid))
            .filter_map(|e| Some((e.guid.as_str(), e.engagement?)))
            .collect();
        self.store.update_engagement(channel.id, &refreshed).await?;
        let comments: Vec<(&str, i64)> = entries
            .iter()
            .filter(|e| known.contains(&e.guid))
            .filter_map(|e| Some((e.guid.as_str(), e.comment_count?)))
            .collect();
        self.store
            .update_comment_counts(channel.id, &comments)
            .await?;
        if api {
            // Posts stored before authors were kept get theirs; avatars move.
            let authors: Vec<(&str, Option<&str>, Option<&str>)> = entries
                .iter()
                .filter(|e| e.social && known.contains(&e.guid))
                .map(|e| {
                    (
                        e.guid.as_str(),
                        e.author_avatar.as_deref(),
                        e.author_handle.as_deref(),
                    )
                })
                .collect();
            self.store.update_authors(channel.id, &authors).await?;
        }
        let to_store: Vec<NewEntry> = if api {
            entries
                .iter()
                .filter(|e| !known.contains(&e.guid))
                .cloned()
                .collect()
        } else {
            entries.clone()
        };
        if to_store.is_empty() {
            return Ok(UpsertOutcome::default());
        }
        let outcome = self.ingest(channel, to_store, first_fetch, false).await?;
        // Shorts the feed links as such leave right away; the lookup catches the rest.
        if kind == ChannelKind::Youtube && hides_shorts(channel) {
            self.store
                .filter_shorts(channel.id, sluice_store::ShortsScope::New)
                .await?;
        }
        Ok(outcome)
    }

    /// Resolves and fetches a channel without storing anything. Kept a few
    /// minutes (by the config asked for and by the resolved one) so that a
    /// subscribe right after reuses it. A service refusing Sluice is not an
    /// error here: the preview says so in `blocked`.
    pub async fn preview(
        &self,
        user_id: i64,
        spec: &ChannelSpec,
    ) -> Result<Arc<Preview>, ChannelError> {
        let mut spec = sluice_channels::canonical(spec);
        // A subreddit is read through the user's data provider, when they have one.
        if let sluice_channels::ChannelConfig::Reddit(r) = &mut spec.config
            && r.broker.is_none()
            && sluice_channels::brokered::subreddit(r).is_some()
            && self
                .has_broker_for(user_id, sluice_brokers::Platform::Reddit)
                .await
        {
            r.broker = Some(sluice_channels::brokered::AUTO.into());
        }
        let spec = &spec;
        // Keyed by user and config: everything else in a spec is derived
        // from those (Reddit credentials are per user).
        let cache_key = |spec: &ChannelSpec| {
            format!(
                "{user_id}:{}",
                serde_json::to_string(&spec.config).unwrap_or_default()
            )
        };
        let key = cache_key(spec);
        if let Some(found) = self.cached_preview(&key) {
            return Ok(found);
        }
        let candidate = sluice_channels::Candidate {
            spec: spec.clone(),
            label: String::new(),
            confidence: sluice_channels::Confidence::High,
        };
        let resolved = sluice_channels::resolve(&candidate, &self.http).await?;
        if resolved.config.broker().is_some() {
            let outcome = self
                .fetch_brokered(user_id, None, &resolved, "preview")
                .await
                .map_err(ChannelError::from)?;
            let preview = Arc::new(Preview {
                spec: resolved,
                posts: outcome.posts,
                title: outcome.title,
                note: outcome.note,
                blocked: None,
                state: outcome.state,
            });
            self.cache_preview(key, &preview);
            return Ok(preview);
        }
        let auth = self
            .reddit_auth(user_id, &resolved)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(user_id, error = %e, "could not read Reddit credentials; previewing without");
                None
            });
        let nasa = self.nasa_key(user_id, &resolved).await;
        let preview = match self
            .fetch_typed(
                auth.as_deref(),
                nasa.as_deref(),
                &resolved,
                &FetchState::default(),
            )
            .await
        {
            Ok(outcome) => Preview {
                spec: resolved,
                posts: outcome.posts,
                title: outcome.title,
                note: outcome.note,
                blocked: None,
                state: outcome.state,
            },
            Err(e) if e.is_blocked() => Preview {
                blocked: Some(self.typed_error_message(user_id, resolved.kind(), &e).await),
                spec: resolved,
                posts: Vec::new(),
                title: None,
                note: None,
                state: FetchState::default(),
            },
            Err(e) => return Err(e),
        };
        let preview = Arc::new(preview);
        self.cache_preview(key, &preview);
        Ok(preview)
    }

    /// Keeps a preview by the config asked for and by the resolved one.
    fn cache_preview(&self, key: String, preview: &Arc<Preview>) {
        let resolved_key = format!(
            "{}:{}",
            key.split(':').next().unwrap_or_default(),
            serde_json::to_string(&preview.spec.config).unwrap_or_default()
        );
        let mut cache = self
            .previews
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = tokio::time::Instant::now();
        cache.retain(|_, (at, _)| now.duration_since(*at) < PREVIEW_TTL);
        if cache.len() >= PREVIEW_CACHE_MAX {
            cache.clear();
        }
        cache.insert(key, (now, Arc::clone(preview)));
        cache.insert(resolved_key, (now, Arc::clone(preview)));
    }

    fn cached_preview(&self, key: &str) -> Option<Arc<Preview>> {
        let cache = self
            .previews
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache
            .get(key)
            .filter(|(at, _)| at.elapsed() < PREVIEW_TTL)
            .map(|(_, p)| Arc::clone(p))
    }

    /// Subscribes to whatever the user typed or pasted: a feed or site
    /// address goes through feed discovery like [`Engine::subscribe`] (and
    /// becomes a `website` channel when the page has no feed); anything else
    /// (`r/rust`, `hn 100`, `@user@host`...) is recognised and resolved.
    pub async fn subscribe_input(
        self: &Arc<Self>,
        user_id: i64,
        input: &str,
        feed_ids: &[i64],
        title: Option<&str>,
        weight: Option<f64>,
    ) -> Result<Channel, SubscribeError> {
        let candidates = sluice_channels::recognize(input);
        let Some(first) = candidates.first() else {
            return Err(SubscribeError::Channel(ChannelError::Unrecognized(
                input.trim().to_owned(),
            )));
        };
        if let sluice_channels::ChannelConfig::Rss(c) = &first.spec.config {
            match self.subscribe(user_id, &c.url, feed_ids, title).await {
                Err(SubscribeError::NoFeed(_)) | Err(SubscribeError::Fetch(_))
                    if candidates.len() > 1 => {}
                Ok(channel) => {
                    self.set_weights(user_id, channel.id, feed_ids, weight)
                        .await?;
                    return Ok(self.store.channel(user_id, channel.id).await?);
                }
                Err(e) => return Err(e),
            }
        }
        let mut first_error = None;
        for candidate in &candidates {
            if matches!(
                candidate.spec.config,
                sluice_channels::ChannelConfig::Rss(_)
            ) {
                continue;
            }
            match self
                .subscribe_spec(user_id, &candidate.spec, feed_ids, title, weight)
                .await
            {
                // Input naming Reddit doesn't fall through to a guess.
                Err(SubscribeError::Channel(e @ ChannelError::Unsupported(_))) => {
                    return Err(SubscribeError::Channel(e));
                }
                Err(SubscribeError::Channel(e)) => {
                    first_error.get_or_insert(e);
                }
                other => return other,
            }
        }
        Err(SubscribeError::Channel(first_error.unwrap_or_else(|| {
            ChannelError::Unrecognized(input.trim().to_owned())
        })))
    }

    /// Sets the weight of a new channel's memberships.
    async fn set_weights(
        &self,
        user_id: i64,
        channel_id: i64,
        feed_ids: &[i64],
        weight: Option<f64>,
    ) -> Result<(), StoreError> {
        if let Some(weight) = weight {
            for feed_id in feed_ids {
                self.store
                    .set_membership(
                        user_id,
                        *feed_id,
                        channel_id,
                        MembershipUpdate {
                            weight: Some(weight),
                            ..MembershipUpdate::default()
                        },
                    )
                    .await?;
            }
        }
        Ok(())
    }

    /// Subscribes to a channel spec (from `recognize`, a search result or a
    /// preview). Plain feeds use [`Engine::subscribe`]; other kinds are
    /// resolved and fetched (or taken from a recent preview), stored as a
    /// typed channel with their posts. When the service refuses Sluice
    /// (Reddit's block) the channel is still created, with the error
    /// recorded, and retried later.
    pub async fn subscribe_spec(
        self: &Arc<Self>,
        user_id: i64,
        spec: &ChannelSpec,
        feed_ids: &[i64],
        title: Option<&str>,
        weight: Option<f64>,
    ) -> Result<Channel, SubscribeError> {
        if let Some(w) = weight
            && !(w.is_finite() && w > 0.0)
        {
            return Err(SubscribeError::Store(StoreError::Conflict(
                "weight must be a number above 0".into(),
            )));
        }
        for id in feed_ids {
            self.store.feed(user_id, *id).await?;
        }
        // What the config says, never the client's fetch_url or a title
        // derived from an earlier config.
        let spec = &sluice_channels::canonical(spec);
        let rss_url = |spec: &ChannelSpec| match &spec.config {
            sluice_channels::ChannelConfig::Rss(c) => Some(c.url.clone()),
            _ => None,
        };
        if let Some(url) = rss_url(spec) {
            let channel = self.subscribe(user_id, &url, feed_ids, title).await?;
            self.set_weights(user_id, channel.id, feed_ids, weight)
                .await?;
            return Ok(self.store.channel(user_id, channel.id).await?);
        }
        let preview = self
            .preview(user_id, spec)
            .await
            .map_err(SubscribeError::Channel)?;
        // A watched page may turn out to have a feed after all.
        if let Some(url) = rss_url(&preview.spec) {
            let channel = self.subscribe(user_id, &url, feed_ids, title).await?;
            self.set_weights(user_id, channel.id, feed_ids, weight)
                .await?;
            return Ok(self.store.channel(user_id, channel.id).await?);
        }
        let resolved = &preview.spec;
        let identity = typed::spec_identity(resolved);
        if let Some(existing) = self.store.channel_by_url(user_id, &identity).await? {
            return Err(SubscribeError::AlreadySubscribed(existing.id));
        }
        let title = title
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .or_else(|| resolved.title.clone())
            .or_else(|| preview.title.clone());
        let config = resolved.config.config_json().to_string();
        let channel = self
            .store
            .create_typed_channel(
                user_id,
                &identity,
                title.as_deref(),
                resolved.site_url.as_deref(),
                resolved.kind().as_str(),
                Some(&config),
            )
            .await
            .map_err(|e| match e {
                StoreError::Conflict(_) => SubscribeError::AlreadySubscribed(0),
                other => SubscribeError::Store(other),
            })?;
        let stored = async {
            for id in feed_ids {
                self.store.add_to_feed(user_id, *id, channel.id).await?;
            }
            self.set_weights(user_id, channel.id, feed_ids, weight)
                .await?;
            // What the user asked for finds the channel in lookups even
            // when it resolved to another config (a YouTube @handle).
            self.store
                .add_lookup_keys(channel.id, &extra_keys(&spec.config, &resolved.config))
                .await?;
            if let Some(message) = &preview.blocked {
                let next = self.next_check_after_error(&channel, true);
                self.store
                    .record_fetch_error(channel.id, message, &next)
                    .await?;
                return Ok(());
            }
            self.ingest_typed(&channel, &preview.posts, true).await?;
            let state = serde_json::to_string(&preview.state).ok();
            self.store
                .set_fetch_state(channel.id, state.as_deref())
                .await?;
            // World news stored its first stories without the AI: the
            // next check, in two minutes, writes the syntheses.
            let next = if resolved.kind() == ChannelKind::Worldnews {
                time::format(time::now() + chrono::Duration::minutes(2))
            } else {
                self.next_check(&channel, 0)
            };
            self.store
                .record_fetch_ok(channel.id, None, None, None, None, &next)
                .await
        }
        .await;
        if let Err(err) = stored {
            if let Err(cleanup) = self.store.delete_channel(user_id, channel.id).await {
                tracing::error!(channel_id = channel.id, error = %cleanup, "could not remove partly created channel");
            }
            return Err(err.into());
        }
        tracing::info!(channel_id = channel.id, kind = %resolved.kind(), posts = preview.posts.len(), "subscribed");
        self.spawn_icon_lookup(channel.id, Some(resolved.icon_url.clone()));
        self.spawn_video_lookups();
        self.fetch_full_texts_for(&channel).await;
        Ok(self.store.channel(user_id, channel.id).await?)
    }

    /// Changes a typed channel's configuration (validated against its kind),
    /// forgets the fetch state and checks it again soon.
    pub async fn set_channel_config(
        &self,
        user_id: i64,
        channel_id: i64,
        config: serde_json::Value,
    ) -> Result<Channel, SubscribeError> {
        let channel = self.store.channel(user_id, channel_id).await?;
        let kind: ChannelKind = channel
            .channel_type
            .parse()
            .map_err(SubscribeError::Channel)?;
        if kind == ChannelKind::Rss || !channel.is_fetched() {
            return Err(SubscribeError::Channel(ChannelError::InvalidConfig(
                "this channel has no config; change its url instead".into(),
            )));
        }
        let parsed = sluice_channels::ChannelConfig::from_parts(kind, config)
            .map_err(SubscribeError::Channel)?;
        // Reddit is set aside unless read through a data provider.
        if let Some(message) = kind.unsupported()
            && parsed.broker().is_none()
        {
            return Err(SubscribeError::Channel(ChannelError::Unsupported(
                message.to_owned(),
            )));
        }
        if let sluice_channels::ChannelConfig::Worldnews(c) = &parsed {
            c.validate().map_err(SubscribeError::Channel)?;
        }
        let base = channel.site_url.as_deref().unwrap_or(&channel.feed_url);
        let identity = match &parsed {
            // A watched page is identified by its address.
            sluice_channels::ChannelConfig::Website(c) => c.url.clone(),
            other => typed::identity_url(base, other),
        };
        let mut updated = self
            .store
            .set_channel_config(
                user_id,
                channel_id,
                &identity,
                &parsed.config_json().to_string(),
            )
            .await?;
        if let sluice_channels::ChannelConfig::Youtube(c) = &parsed {
            self.apply_shorts_setting(channel_id, c.include_shorts)
                .await?;
        }
        // A title Sluice made from the old config follows the new one; a
        // title the user chose stays.
        let auto = match (&channel.title, typed::spec_of(&channel)) {
            (None, _) => true,
            (Some(title), Ok(old)) => sluice_channels::is_auto_title(&old.config, title),
            (Some(_), Err(_)) => false,
        };
        if auto
            && let Some(title) = sluice_channels::auto_title(&parsed)
            && channel.title.as_deref() != Some(title.as_str())
        {
            updated = self
                .store
                .update_channel(
                    user_id,
                    channel_id,
                    sluice_store::ChannelUpdate {
                        title: Some(title),
                        ..sluice_store::ChannelUpdate::default()
                    },
                )
                .await?;
        }
        self.wake();
        Ok(updated)
    }

    /// Marks `channel_id` as having an icon lookup under way; false if it already has.
    fn claim_icon_lookup(&self, channel_id: i64) -> bool {
        self.icons_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(channel_id)
    }

    fn release_icon_lookup(&self, channel_id: i64) {
        self.icons_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&channel_id);
    }

    /// Looks for the channel's icon in the background, a few channels at a time.
    fn spawn_icon_lookup(self: &Arc<Self>, channel_id: i64, hint: IconHint) {
        if !self.claim_icon_lookup(channel_id) {
            return;
        }
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            if let Ok(_permit) = engine.icon_permits.acquire().await {
                engine.update_icon(channel_id, hint).await;
            }
            engine.release_icon_lookup(channel_id);
        });
    }

    /// Looks for the channel's icon and stores it. Never fails: when nothing is
    /// found the channel keeps the icon it had, and the lookup is recorded so it
    /// isn't repeated for 30 days. Returns the channel's icon id.
    async fn update_icon(&self, channel_id: i64, hint: IconHint) -> Option<i64> {
        let channel = match self.store.channel_any_user(channel_id).await {
            Ok(channel) if channel.is_fetched() => channel,
            _ => return None,
        };
        let mut icon_id = None;
        if let Some((mime_type, data)) = self.find_icon(&channel, hint).await {
            let hash = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&data));
            match self.store.save_icon(&hash, mime_type, &data).await {
                Ok(id) => icon_id = Some(id),
                Err(e) => tracing::debug!(channel_id, error = %e, "could not store icon"),
            }
        }
        if let Err(e) = self.store.record_icon_check(channel.id, icon_id).await {
            tracing::debug!(channel_id, error = %e, "could not record icon check");
        }
        icon_id.or(channel.icon_id)
    }

    /// The feed's own icon element, else the best icon its site's home page
    /// links to, else `/favicon.ico`.
    async fn find_icon(
        &self,
        channel: &Channel,
        hint: IconHint,
    ) -> Option<(&'static str, Vec<u8>)> {
        let feed_icon = match hint {
            Some(url) => url,
            // A newsletter's address isn't fetchable: go to its site.
            None if channel.is_newsletter() => None,
            None => match self.fetcher.get(&channel.feed_url, None, None).await {
                Ok(Fetched::Body(r)) => parse::parse_feed(&r.body, &r.url)
                    .ok()
                    .and_then(|p| p.icon_url),
                _ => None,
            },
        };
        let mut tried: Vec<String> = Vec::new();
        if let Some(url) = feed_icon {
            if let Some(found) = self.fetch_icon(&url).await {
                return Some(found);
            }
            tried.push(url);
        }

        let feed_url = Url::parse(&channel.feed_url).ok();
        let site = channel
            .site_url
            .as_deref()
            .and_then(|s| Url::parse(s).ok())
            .filter(|u| matches!(u.scheme(), "http" | "https"))
            .or_else(|| feed_url.as_ref().and_then(|u| u.join("/").ok()))?;
        match self
            .fetcher
            .get_small(
                site.as_str(),
                "text/html,application/xhtml+xml;q=0.9,*/*;q=0.5",
                icon::MAX_PAGE_BYTES,
                true,
            )
            .await
        {
            Ok(page) if page.looks_like_html() => {
                for url in icon::find_icon_links(&page.body, &page.url)
                    .into_iter()
                    .take(ICON_LINKS_TRIED)
                {
                    if tried.contains(&url) {
                        continue;
                    }
                    if let Some(found) = self.fetch_icon(&url).await {
                        return Some(found);
                    }
                    tried.push(url);
                }
            }
            Ok(_) => {}
            Err(e) => {
                tracing::debug!(channel_id = channel.id, url = %site, error = %e, "site page fetch for icon failed")
            }
        }

        for base in std::iter::once(&site).chain(feed_url.as_ref()) {
            let Ok(url) = base.join("/favicon.ico") else {
                continue;
            };
            let url = url.to_string();
            if tried.contains(&url) {
                continue;
            }
            if let Some(found) = self.fetch_icon(&url).await {
                return Some(found);
            }
            tried.push(url);
        }
        tracing::debug!(channel_id = channel.id, "no icon found");
        None
    }

    /// Downloads one icon candidate; `None` unless it's an image Sluice accepts.
    async fn fetch_icon(&self, url: &str) -> Option<(&'static str, Vec<u8>)> {
        match self
            .fetcher
            .get_small(
                url,
                "image/avif;q=0.1, image/webp, image/png, image/svg+xml, image/*;q=0.8, */*;q=0.5",
                icon::MAX_ICON_BYTES,
                false,
            )
            .await
        {
            Ok(r) => match icon::icon_type(r.content_type.as_deref(), &r.body) {
                Some(mime_type) => Some((mime_type, r.body)),
                None => {
                    tracing::debug!(url, content_type = ?r.content_type, "icon candidate is not an accepted image");
                    None
                }
            },
            Err(e) => {
                tracing::debug!(url, error = %e, "icon fetch failed");
                None
            }
        }
    }

    /// Runs until `shutdown` turns true: checks due channels, at most
    /// `concurrency` at a time, sleeping when none are due.
    pub async fn run(self: Arc<Self>, mut shutdown: watch::Receiver<bool>) {
        tracing::info!(
            poll_minutes = self.poll_interval.as_secs() / 60,
            concurrency = self.concurrency,
            "scheduler started"
        );
        let permits = Arc::new(Semaphore::new(self.concurrency));
        // First pass a minute after startup, then every few hours.
        let mut next_maintenance = tokio::time::Instant::now() + Duration::from_secs(60);
        // Thin entries: once at startup, then every few minutes.
        let mut next_backfill = tokio::time::Instant::now();
        // Discover's pool: a tick every few minutes, pruning once a day.
        let mut next_discover = tokio::time::Instant::now() + Duration::from_secs(90);
        let mut next_discover_daily = next_discover + Duration::from_secs(600);
        loop {
            if *shutdown.borrow() {
                break;
            }
            if tokio::time::Instant::now() >= next_backfill {
                next_backfill = tokio::time::Instant::now() + THIN_BACKFILL_EVERY;
                self.spawn_backfill();
                self.spawn_video_lookups();
            }
            if tokio::time::Instant::now() >= next_discover {
                next_discover = tokio::time::Instant::now() + discovery::TICK;
                let daily = tokio::time::Instant::now() >= next_discover_daily;
                if daily {
                    next_discover_daily =
                        tokio::time::Instant::now() + Duration::from_secs(24 * 3600);
                }
                self.spawn_discover_tick(daily);
            }
            if tokio::time::Instant::now() >= next_maintenance {
                next_maintenance = tokio::time::Instant::now() + MAINTENANCE_EVERY;
                match self.maintain().await {
                    Ok(r) => tracing::info!(
                        channels = r.channels,
                        removed = r.prune.removed,
                        cleared = r.prune.cleared,
                        log_rows_compacted = r.log_rows_compacted,
                        icons_removed = r.icons_removed,
                        "maintenance done"
                    ),
                    Err(e) => tracing::error!(error = %e, "maintenance failed"),
                }
            }
            let due = match self.store.due_channels(200).await {
                Ok(due) => due,
                Err(e) => {
                    tracing::error!(error = %e, "could not list due channels");
                    vec![]
                }
            };

            if due.is_empty() {
                let until_maintenance = next_maintenance
                    .min(next_backfill)
                    .min(next_discover)
                    .saturating_duration_since(tokio::time::Instant::now());
                tokio::select! {
                    () = tokio::time::sleep(IDLE_TICK.min(until_maintenance)) => {}
                    () = self.wake.notified() => {}
                    _ = shutdown.changed() => break,
                }
                continue;
            }

            let mut tasks = JoinSet::new();
            for channel in due {
                let engine = Arc::clone(&self);
                let permits = Arc::clone(&permits);
                tasks.spawn(async move {
                    let _permit = permits.acquire_owned().await;
                    engine.refresh(&channel).await
                });
            }
            tokio::select! {
                () = async { while tasks.join_next().await.is_some() {} } => {}
                _ = shutdown.changed() => {
                    tasks.abort_all();
                    break;
                }
            }
            // Guards against a hot loop if a channel can't be rescheduled.
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        tracing::info!("scheduler stopped");
    }

    /// Adds every feed in an OPML document as a channel, without fetching
    /// them; the scheduler picks them up right away. Each outline folder is a
    /// Feed (found by title or created) that the channel joins; a feed listed
    /// in several folders joins each, and one already subscribed to joins the
    /// folder's Feed too.
    pub async fn import_opml(
        &self,
        user_id: i64,
        text: &str,
    ) -> Result<ImportReport, SubscribeError> {
        let outlines = opml::parse(text).map_err(|e| SubscribeError::NoFeed(e.to_string()))?;
        let mut report = ImportReport::default();
        for f in outlines {
            let Ok(url) = Fetcher::parse_url(&f.feed_url) else {
                report.invalid.push(f.feed_url);
                continue;
            };
            let channel = match self
                .store
                .create_channel(
                    user_id,
                    url.as_str(),
                    f.title.as_deref(),
                    f.site_url.as_deref(),
                )
                .await
            {
                Ok(channel) => {
                    report.created += 1;
                    channel
                }
                Err(StoreError::Conflict(_)) => {
                    report.already_subscribed += 1;
                    match self.store.channel_by_url(user_id, url.as_str()).await? {
                        Some(channel) => channel,
                        None => continue,
                    }
                }
                Err(e) => return Err(e.into()),
            };
            if let Some(name) = f.folder.as_deref().filter(|n| !n.trim().is_empty()) {
                let feed = self.store.feed_by_title_or_create(user_id, name).await?;
                self.store.add_to_feed(user_id, feed.id, channel.id).await?;
            }
        }
        self.wake();
        Ok(report)
    }

    /// OPML of the user's fetched channels. Feeds are folders; a channel in
    /// several Feeds is listed in each, one in none at the top level.
    pub async fn export_opml(&self, user_id: i64) -> Result<String, StoreError> {
        let feeds = self.store.feeds(user_id).await?;
        let channels = self.store.channels(user_id).await?;
        let memberships = self.store.feed_ids_by_channel(user_id).await?;
        let outline = |c: &Channel, folder: Option<String>| OpmlFeed {
            feed_url: c.feed_url.clone(),
            title: Some(c.display_title().to_owned()),
            site_url: c.site_url.clone(),
            folder,
        };
        let mut list = Vec::new();
        for feed in &feeds {
            for c in channels.iter().filter(|c| c.is_fetched() && c.is_rss()) {
                if memberships
                    .get(&c.id)
                    .is_some_and(|ids| ids.contains(&feed.id))
                {
                    list.push(outline(c, Some(feed.title.clone())));
                }
            }
        }
        for c in channels.iter().filter(|c| c.is_fetched() && c.is_rss()) {
            if memberships.get(&c.id).is_none_or(Vec::is_empty) {
                list.push(outline(c, None));
            }
        }
        Ok(opml::export(&list))
    }
}

/// An rss config for an address, for lookup keys.
fn rss_config(url: &str) -> sluice_channels::ChannelConfig {
    sluice_channels::ChannelConfig::Rss(sluice_channels::RssConfig {
        url: url.to_owned(),
    })
}

/// The lookup keys of `asked` that `resolved` doesn't already have.
fn extra_keys(
    asked: &sluice_channels::ChannelConfig,
    resolved: &sluice_channels::ChannelConfig,
) -> Vec<String> {
    let have = sluice_channels::lookup_keys(resolved);
    sluice_channels::lookup_keys(asked)
        .into_iter()
        .filter(|k| !have.contains(k))
        .collect()
}

/// Whether the channel's icon is due a look: never looked for, or not for 30 days.
fn icon_due(channel: &Channel) -> bool {
    channel
        .icon_checked_at
        .as_deref()
        .and_then(time::parse)
        .is_none_or(|checked| checked < time::now() - chrono::Duration::days(icon::RECHECK_DAYS))
}
