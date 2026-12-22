//! Subscribing, refreshing and the background scheduler.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use sluice_core::time;
use sluice_store::{
    Channel, Entry, EntryStatus, NewEntry, NewPage, Retention, Store, StoreError, UpsertOutcome,
};
use tokio::sync::{Notify, Semaphore, watch};
use tokio::task::JoinSet;
use url::Url;

use crate::discover::{self, Candidate};
use crate::fetch::{FetchError, Fetched, Fetcher, Response};
use crate::opml::{self, OpmlFeed};
use crate::parse::{self, ParsedFeed};
use crate::{dedup, extract, icon, rules};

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

#[derive(Debug, thiserror::Error)]
pub enum FullTextError {
    #[error(transparent)]
    Fetch(#[from] FetchError),
    #[error("no article found on the page")]
    NothingFound,
    #[error("the entry has no web address")]
    NoUrl,
    #[error(transparent)]
    Store(#[from] StoreError),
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
}

#[derive(Debug, thiserror::Error)]
pub enum SubscribeError {
    #[error(transparent)]
    Fetch(#[from] FetchError),
    #[error("no feed found at {0}")]
    NoFeed(String),
    #[error("already subscribed to this feed")]
    AlreadySubscribed(i64),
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

pub struct Engine {
    store: Store,
    fetcher: Fetcher,
    poll_interval: Duration,
    concurrency: usize,
    wake: Notify,
    /// Entry ids waiting for full-text extraction, by channel.
    pending_full_text: tokio::sync::Mutex<HashMap<i64, Vec<i64>>>,
    /// Limits background icon lookups.
    icon_permits: Semaphore,
    /// Channels with an icon lookup queued or running.
    icons_pending: std::sync::Mutex<HashSet<i64>>,
}

/// What a check learned about the feed's own icon element: `None` when the
/// feed wasn't parsed (304 or failure), else the icon URL it gives, if any.
type IconHint = Option<Option<String>>;

/// A feed resolved from user input: where it lives and what's in it.
struct Resolved {
    url: Url,
    response: Response,
    parsed: ParsedFeed,
}

impl Engine {
    pub fn new(
        store: Store,
        poll_interval_minutes: u32,
        concurrency: usize,
    ) -> Result<Arc<Self>, FetchError> {
        Ok(Arc::new(Self {
            store,
            fetcher: Fetcher::new()?,
            poll_interval: Duration::from_secs(u64::from(poll_interval_minutes) * 60),
            concurrency: concurrency.max(1),
            wake: Notify::new(),
            pending_full_text: tokio::sync::Mutex::default(),
            icon_permits: Semaphore::new(ICON_CONCURRENCY),
            icons_pending: std::sync::Mutex::default(),
        }))
    }

    pub fn store(&self) -> &Store {
        &self.store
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
            self.ingest(&channel, resolved.parsed.entries.clone(), true)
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
        self.fetch_full_texts_for(&channel).await;
        Ok(self.store.channel(user_id, channel.id).await?)
    }

    fn next_check(&self, channel: &Channel, error_count: i64) -> String {
        let base = if error_count <= 0 {
            self.poll_interval
        } else {
            let factor = 1u32 << u32::try_from(error_count.min(6)).unwrap_or(6);
            (self.poll_interval * factor).min(MAX_BACKOFF)
        };
        // Spread channels over five minutes so they don't all fire together.
        let jitter = Duration::from_secs(u64::try_from(channel.id.rem_euclid(300)).unwrap_or(0));
        let delta = chrono::Duration::from_std(base + jitter).unwrap_or(chrono::Duration::hours(1));
        time::format(time::now() + delta)
    }

    /// Runs new entries through the pipeline (stale-on-arrival, dedup,
    /// rules) and stores them. Entries the channel already had are only refreshed.
    async fn ingest(
        &self,
        channel: &Channel,
        mut entries: Vec<NewEntry>,
        first_fetch: bool,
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

        for (index, e) in entries.iter_mut().enumerate() {
            if known.contains(&e.guid) {
                continue;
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
                e.ingest.duplicate_of = Some(dup);
                e.ingest.status = Some(EntryStatus::Removed);
                continue;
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
        // Rule-requested full text is remembered as pending on the entry list;
        // channels with full text on get it for every new entry.
        let mut pending = self.pending_full_text.lock().await;
        for (index, id) in inserted {
            let removed = entries[index].ingest.status == Some(EntryStatus::Removed);
            if !removed && (channel.full_text || wants_full_text.contains(&index)) {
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
        for id in ids.into_iter().take(FULL_TEXT_PER_REFRESH) {
            if let Err(e) = self.full_text(channel.user_id, id).await {
                tracing::debug!(entry_id = id, error = %e, "full text extraction failed");
            }
        }
    }

    /// Fetches the entry's web page, extracts the article and stores it in
    /// place of the feed's content when it has more to say.
    pub async fn full_text(&self, user_id: i64, entry_id: i64) -> Result<Entry, FullTextError> {
        let entry = self.store.entry(user_id, entry_id).await?;
        let channel = self.store.channel(user_id, entry.channel_id).await?;
        let page_url = Url::parse(&entry.url).map_err(|_| FullTextError::NoUrl)?;
        let response = match self.fetcher.get(page_url.as_str(), None, None).await? {
            Fetched::Body(r) => r,
            Fetched::NotModified => return Err(FullTextError::NothingFound),
        };
        let html = String::from_utf8_lossy(&response.body);
        let article =
            extract::extract_article(&html, &response.url, channel.scraper_selector.as_deref())
                .ok_or(FullTextError::NothingFound)?;
        // Keep the channel's own text when the page yields less (a paywall stub,
        // a cookie wall). A second extraction always replaces the first.
        if entry.full_text_at.is_none()
            && extract::word_count(&article) <= extract::word_count(&entry.content)
        {
            return Err(FullTextError::NothingFound);
        }
        self.store.set_full_content(entry.id, &article).await?;
        Ok(self.store.entry(user_id, entry_id).await?)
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
        self.store.optimize().await?;
        Ok(report)
    }

    /// Checks one channel for new entries. Looks for the channel's icon in
    /// the background when it's due (never looked for, or not for 30 days).
    pub async fn refresh(self: &Arc<Self>, channel: &Channel) -> RefreshOutcome {
        let (outcome, hint) = self.check(channel).await;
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
        if !channel.is_fetched() {
            return (RefreshOutcome::NotModified, None);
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
                .await?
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
                        .await
                        .map_err(|e| FetchError::Network(e.to_string()))?;
                    Ok(RefreshOutcome::NotModified)
                }
                Fetched::Body(response) => {
                    let parsed = parse::parse_feed(&response.body, &response.url)
                        .map_err(|e| FetchError::Network(e.to_string()))?;
                    hint = Some(parsed.icon_url.clone());
                    let first_fetch = channel.last_checked_at.is_none();
                    let outcome = self
                        .ingest(channel, parsed.entries.clone(), first_fetch)
                        .await
                        .map_err(|e| FetchError::Network(e.to_string()))?;
                    self.store
                        .record_fetch_ok(
                            channel.id,
                            response.etag.as_deref(),
                            response.last_modified.as_deref(),
                            parsed.site_url.as_deref(),
                            parsed.title.as_deref(),
                            &self.next_check(channel, 0),
                        )
                        .await
                        .map_err(|e| FetchError::Network(e.to_string()))?;
                    Ok::<_, FetchError>(RefreshOutcome::Updated {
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
            Err(err) => {
                let message = err.to_string();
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
        loop {
            if *shutdown.borrow() {
                break;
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
                let until_maintenance =
                    next_maintenance.saturating_duration_since(tokio::time::Instant::now());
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
            for c in channels.iter().filter(|c| c.is_fetched()) {
                if memberships
                    .get(&c.id)
                    .is_some_and(|ids| ids.contains(&feed.id))
                {
                    list.push(outline(c, Some(feed.title.clone())));
                }
            }
        }
        for c in channels.iter().filter(|c| c.is_fetched()) {
            if memberships.get(&c.id).is_none_or(Vec::is_empty) {
                list.push(outline(c, None));
            }
        }
        Ok(opml::export(&list))
    }
}

/// Whether the channel's icon is due a look: never looked for, or not for 30 days.
fn icon_due(channel: &Channel) -> bool {
    channel
        .icon_checked_at
        .as_deref()
        .and_then(time::parse)
        .is_none_or(|checked| checked < time::now() - chrono::Duration::days(icon::RECHECK_DAYS))
}
