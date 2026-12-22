//! Subscribing, refreshing and the background scheduler.

use std::sync::Arc;
use std::time::Duration;

use sluice_core::time;
use sluice_store::{Feed, Store, StoreError};
use tokio::sync::{Notify, Semaphore, watch};
use tokio::task::JoinSet;
use url::Url;

use crate::discover::{self, Candidate};
use crate::fetch::{FetchError, Fetched, Fetcher, Response};
use crate::opml::{self, OpmlFeed};
use crate::parse::{self, ParsedFeed};

/// Longest wait between checks of a failing feed.
const MAX_BACKOFF: Duration = Duration::from_secs(24 * 3600);
/// How often the scheduler looks for due feeds when nothing wakes it.
const IDLE_TICK: Duration = Duration::from_secs(60);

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
}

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
        }))
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Makes the scheduler look for due feeds now.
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

    /// Subscribes `user_id` to the feed at (or advertised by) `input`, and
    /// stores its current entries straight away.
    pub async fn subscribe(
        &self,
        user_id: i64,
        input: &str,
        category_id: Option<i64>,
        title: Option<&str>,
    ) -> Result<Feed, SubscribeError> {
        if let Ok(url) = Fetcher::parse_url(input)
            && let Some(existing) = self.store.feed_by_url(user_id, url.as_str()).await?
        {
            return Err(SubscribeError::AlreadySubscribed(existing.id));
        }
        let resolved = self.resolve(input).await?;
        if let Some(existing) = self
            .store
            .feed_by_url(user_id, resolved.url.as_str())
            .await?
        {
            return Err(SubscribeError::AlreadySubscribed(existing.id));
        }

        let title = title
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .or(resolved.parsed.title.clone());
        let feed = self
            .store
            .create_feed(
                user_id,
                resolved.url.as_str(),
                title.as_deref(),
                resolved.parsed.site_url.as_deref(),
                category_id,
            )
            .await
            .map_err(|e| match e {
                StoreError::Conflict(_) => SubscribeError::AlreadySubscribed(0),
                other => SubscribeError::Store(other),
            })?;
        // Don't leave a half-created feed behind if storing its entries fails.
        let stored = async {
            self.store
                .upsert_entries(user_id, feed.id, &resolved.parsed.entries)
                .await?;
            self.store
                .record_fetch_ok(
                    feed.id,
                    resolved.response.etag.as_deref(),
                    resolved.response.last_modified.as_deref(),
                    resolved.parsed.site_url.as_deref(),
                    None,
                    &self.next_check(&feed, 0),
                )
                .await
        }
        .await;
        if let Err(err) = stored {
            if let Err(cleanup) = self.store.delete_feed(user_id, feed.id).await {
                tracing::error!(feed_id = feed.id, error = %cleanup, "could not remove partly created feed");
            }
            return Err(err.into());
        }
        tracing::info!(feed_id = feed.id, url = %feed.feed_url, entries = resolved.parsed.entries.len(), "subscribed");
        Ok(self.store.feed(user_id, feed.id).await?)
    }

    fn next_check(&self, feed: &Feed, error_count: i64) -> String {
        let base = if error_count <= 0 {
            self.poll_interval
        } else {
            let factor = 1u32 << u32::try_from(error_count.min(6)).unwrap_or(6);
            (self.poll_interval * factor).min(MAX_BACKOFF)
        };
        // Spread feeds over five minutes so they don't all fire together.
        let jitter = Duration::from_secs(u64::try_from(feed.id.rem_euclid(300)).unwrap_or(0));
        let delta = chrono::Duration::from_std(base + jitter).unwrap_or(chrono::Duration::hours(1));
        time::format(time::now() + delta)
    }

    /// Checks one feed for new entries.
    pub async fn refresh(&self, feed: &Feed) -> RefreshOutcome {
        let result = async {
            match self
                .fetcher
                .get(
                    &feed.feed_url,
                    feed.etag.as_deref(),
                    feed.last_modified.as_deref(),
                )
                .await?
            {
                Fetched::NotModified => {
                    self.store
                        .record_fetch_ok(
                            feed.id,
                            feed.etag.as_deref(),
                            feed.last_modified.as_deref(),
                            None,
                            None,
                            &self.next_check(feed, 0),
                        )
                        .await
                        .map_err(|e| FetchError::Network(e.to_string()))?;
                    Ok(RefreshOutcome::NotModified)
                }
                Fetched::Body(response) => {
                    let parsed = parse::parse_feed(&response.body, &response.url)
                        .map_err(|e| FetchError::Network(e.to_string()))?;
                    let outcome = self
                        .store
                        .upsert_entries(feed.user_id, feed.id, &parsed.entries)
                        .await
                        .map_err(|e| FetchError::Network(e.to_string()))?;
                    self.store
                        .record_fetch_ok(
                            feed.id,
                            response.etag.as_deref(),
                            response.last_modified.as_deref(),
                            parsed.site_url.as_deref(),
                            parsed.title.as_deref(),
                            &self.next_check(feed, 0),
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
                    tracing::info!(feed_id = feed.id, inserted, updated, "feed refreshed");
                }
                outcome
            }
            Err(err) => {
                let message = err.to_string();
                tracing::warn!(feed_id = feed.id, url = %feed.feed_url, error = %message, "feed check failed");
                let next = self.next_check(feed, feed.error_count + 1);
                if let Err(e) = self
                    .store
                    .record_fetch_error(feed.id, &message, &next)
                    .await
                {
                    tracing::error!(feed_id = feed.id, error = %e, "could not record fetch error");
                }
                RefreshOutcome::Failed(message)
            }
        }
    }

    /// Runs until `shutdown` turns true: checks due feeds, at most
    /// `concurrency` at a time, sleeping when none are due.
    pub async fn run(self: Arc<Self>, mut shutdown: watch::Receiver<bool>) {
        tracing::info!(
            poll_minutes = self.poll_interval.as_secs() / 60,
            concurrency = self.concurrency,
            "scheduler started"
        );
        let permits = Arc::new(Semaphore::new(self.concurrency));
        loop {
            if *shutdown.borrow() {
                break;
            }
            let due = match self.store.due_feeds(200).await {
                Ok(due) => due,
                Err(e) => {
                    tracing::error!(error = %e, "could not list due feeds");
                    vec![]
                }
            };

            if due.is_empty() {
                tokio::select! {
                    () = tokio::time::sleep(IDLE_TICK) => {}
                    () = self.wake.notified() => {}
                    _ = shutdown.changed() => break,
                }
                continue;
            }

            let mut tasks = JoinSet::new();
            for feed in due {
                let engine = Arc::clone(&self);
                let permits = Arc::clone(&permits);
                tasks.spawn(async move {
                    let _permit = permits.acquire_owned().await;
                    engine.refresh(&feed).await
                });
            }
            tokio::select! {
                () = async { while tasks.join_next().await.is_some() {} } => {}
                _ = shutdown.changed() => {
                    tasks.abort_all();
                    break;
                }
            }
            // Guards against a hot loop if a feed can't be rescheduled.
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        tracing::info!("scheduler stopped");
    }

    /// Adds every feed in an OPML document without fetching them; the
    /// scheduler picks them up right away.
    pub async fn import_opml(
        &self,
        user_id: i64,
        text: &str,
    ) -> Result<ImportReport, SubscribeError> {
        let feeds = opml::parse(text).map_err(|e| SubscribeError::NoFeed(e.to_string()))?;
        let mut report = ImportReport::default();
        for f in feeds {
            let Ok(url) = Fetcher::parse_url(&f.feed_url) else {
                report.invalid.push(f.feed_url);
                continue;
            };
            let category_id = match &f.category {
                Some(name) => Some(
                    self.store
                        .category_by_title_or_create(user_id, name)
                        .await?
                        .id,
                ),
                None => None,
            };
            match self
                .store
                .create_feed(
                    user_id,
                    url.as_str(),
                    f.title.as_deref(),
                    f.site_url.as_deref(),
                    category_id,
                )
                .await
            {
                Ok(_) => report.created += 1,
                Err(StoreError::Conflict(_)) => report.already_subscribed += 1,
                Err(e) => return Err(e.into()),
            }
        }
        self.wake();
        Ok(report)
    }

    pub async fn export_opml(&self, user_id: i64) -> Result<String, StoreError> {
        let categories = self.store.categories(user_id).await?;
        let feeds = self.store.feeds(user_id).await?;
        let list: Vec<OpmlFeed> = feeds
            .iter()
            .map(|f| OpmlFeed {
                feed_url: f.feed_url.clone(),
                title: Some(f.display_title().to_owned()),
                site_url: f.site_url.clone(),
                category: f
                    .category_id
                    .and_then(|id| categories.iter().find(|c| c.id == id))
                    .map(|c| c.title.clone()),
            })
            .collect();
        Ok(opml::export(&list))
    }
}
