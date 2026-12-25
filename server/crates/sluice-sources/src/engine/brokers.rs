//! Channels read through a data provider ("broker"): choosing the user's
//! provider and key, keeping every call within the user's caps, recording
//! usage, the Reddit budget plan, and keeping copies of expiring media.

use std::collections::HashMap;
use std::sync::Arc;

use futures_util::StreamExt;
use serde_json::Value;
use sluice_brokers::planner::{self, Budget, Plan, Pricing, Wanted};
use sluice_brokers::{Billing, Broker, BrokerError, Call, Data, Outcome, Platform, Request};
use sluice_channels::{
    ChannelConfig, ChannelError, ChannelKind, ChannelSpec, FetchOutcome, FetchState, FetchedPost,
};
use sluice_core::time;
use sluice_store::{Channel, NewBrokerCall, StoreError};

use super::Engine;
use crate::media::{self, MEDIA_PATH, MediaKind, MediaStore};

/// Default monthly spend cap for paid providers, in US dollars.
pub const DEFAULT_SPEND_CAP_USD: f64 = 2.0;
/// Default share of a free tier's monthly records Sluice may use.
pub const DEFAULT_RECORD_SHARE: f64 = 0.9;
/// Media downloads running at once for one poll.
const MEDIA_CONCURRENCY: usize = 4;
/// How long a provider's video address is assumed to work.
const VIDEO_URL_HOURS: i64 = 20;

/// Why a broker-read fetch failed.
#[derive(Debug)]
pub enum BrokeredError {
    /// The channel's or the provider's fault (recorded on the channel).
    Channel(ChannelError),
    /// A monthly cap was reached: nothing is fetched until next month or
    /// until the user raises the cap.
    Cap(String),
    Store(StoreError),
}

impl From<StoreError> for BrokeredError {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

impl From<BrokeredError> for ChannelError {
    fn from(e: BrokeredError) -> Self {
        match e {
            BrokeredError::Channel(c) => c,
            BrokeredError::Cap(m) => ChannelError::Blocked(m),
            BrokeredError::Store(s) => ChannelError::Network(format!("database: {s}")),
        }
    }
}

/// A provider with the user's key.
#[derive(Clone)]
pub struct Chosen {
    pub broker: Arc<dyn Broker>,
    pub key: String,
}

/// The user's caps and use this month.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct BrokerBudget {
    /// Monthly spend cap for paid providers.
    pub spend_cap_usd: f64,
    /// Spent (reported, else estimated) this month on paid providers.
    pub spent_usd: f64,
}

/// The message for a reached spend cap.
fn spend_cap_message(cap: f64, spent: f64) -> String {
    format!(
        "Monthly data-provider spend cap reached (${spent:.2} of ${cap:.2}): Sluice stops calling paid providers until the 1st, or raise the cap in Settings → Data providers"
    )
}

fn record_cap_message(name: &str, cap: u32, used: i64) -> String {
    format!(
        "{name}: this month's record cap is used up ({used} of {cap}): Sluice stops until the 1st, when the free tier renews, or raise the cap in Settings → Data providers"
    )
}

/// The start of next month (UTC), as stored.
pub fn next_month_start() -> String {
    let now = time::now();
    use chrono::Datelike;
    let (y, m) = if now.month() == 12 {
        (now.year() + 1, 1)
    } else {
        (now.year(), now.month() + 1)
    };
    format!("{y:04}-{m:02}-01T00:00:05.000Z")
}

impl Engine {
    /// The providers Sluice offers.
    pub fn brokers(&self) -> Arc<sluice_brokers::Registry> {
        Arc::clone(
            &self
                .brokers
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// Replaces the providers (their addresses: tests, a fake broker).
    pub fn set_brokers(&self, registry: sluice_brokers::Registry) {
        *self
            .brokers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(registry);
    }

    /// Where copies of expiring media are kept; without one, posts keep
    /// their providers' addresses.
    pub fn set_media(&self, media: MediaStore) {
        *self
            .media
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(media));
    }

    pub fn media(&self) -> Option<Arc<MediaStore>> {
        self.media
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The user's key for a provider.
    pub async fn broker_key(
        &self,
        user_id: i64,
        broker: &str,
    ) -> Result<Option<String>, StoreError> {
        Ok(self
            .store
            .integration(user_id, &sluice_store::broker_key_name(broker))
            .await?
            .filter(|k| !k.is_empty()))
    }

    /// The provider (with the user's key) that reads `platform` for a
    /// channel asking for `wanted` (`auto` or a broker id). `auto` takes
    /// the user's preference for the platform, else a free-tier provider,
    /// else the first with a key.
    pub async fn choose_broker(
        &self,
        user_id: i64,
        platform: Platform,
        wanted: &str,
    ) -> Result<Option<Chosen>, StoreError> {
        let registry = self.brokers();
        let mut order: Vec<Arc<dyn Broker>> = Vec::new();
        if wanted != sluice_channels::brokered::AUTO {
            if let Some(b) = registry.get(wanted).filter(|b| b.supports(platform)) {
                order.push(Arc::clone(b));
            }
        } else {
            if let Some(pref) = self
                .store
                .integration(
                    user_id,
                    &sluice_store::broker_preference_name(platform.as_str()),
                )
                .await?
                && let Some(b) = registry.get(&pref).filter(|b| b.supports(platform))
            {
                order.push(Arc::clone(b));
            }
            let mut rest: Vec<Arc<dyn Broker>> =
                registry.for_platform(platform).map(Arc::clone).collect();
            rest.sort_by_key(|b| b.info().billing != Billing::FreeTier);
            order.extend(rest);
        }
        for broker in order {
            if let Some(key) = self.broker_key(user_id, broker.id()).await? {
                return Ok(Some(Chosen { broker, key }));
            }
        }
        Ok(None)
    }

    /// Whether the user has a provider for `platform`.
    pub async fn has_broker_for(&self, user_id: i64, platform: Platform) -> bool {
        matches!(
            self.choose_broker(user_id, platform, sluice_channels::brokered::AUTO)
                .await,
            Ok(Some(_))
        )
    }

    /// The user's monthly spend cap and what paid providers cost this month.
    pub async fn broker_budget(&self, user_id: i64) -> Result<BrokerBudget, StoreError> {
        let spend_cap_usd = self
            .store
            .integration(user_id, sluice_store::BROKER_SPEND_CAP)
            .await?
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(DEFAULT_SPEND_CAP_USD);
        let registry = self.brokers();
        let spent_usd = self
            .store
            .broker_usage_since(user_id, &sluice_store::month_start())
            .await?
            .iter()
            .filter(|u| {
                registry
                    .get(&u.broker)
                    .is_some_and(|b| b.info().billing == Billing::Paid)
            })
            .map(|u| u.cost_usd)
            .sum();
        Ok(BrokerBudget {
            spend_cap_usd,
            spent_usd,
        })
    }

    /// The user's monthly record cap for a free-tier provider: their
    /// setting, else [`DEFAULT_RECORD_SHARE`] of the allowance; never above
    /// the allowance.
    pub async fn record_cap(&self, user_id: i64, broker: &dyn Broker) -> Result<u32, StoreError> {
        let allowance = match broker.info().allowance {
            Some(sluice_brokers::Allowance::RecordsPerMonth { records }) => records,
            _ => return Ok(0),
        };
        let set = self
            .store
            .integration(user_id, &sluice_store::broker_record_cap_name(broker.id()))
            .await?
            .and_then(|v| v.parse::<u32>().ok());
        Ok(set
            .unwrap_or((f64::from(allowance) * DEFAULT_RECORD_SHARE) as u32)
            .min(allowance))
    }

    async fn records_used(&self, user_id: i64, broker: &str) -> Result<i64, StoreError> {
        Ok(self
            .store
            .broker_usage_since(user_id, &sluice_store::month_start())
            .await?
            .iter()
            .filter(|u| u.broker == broker)
            .map(|u| u.records)
            .sum())
    }

    /// Makes one call within the user's caps and records it. `purpose`:
    /// poll, preview, test or refresh. A record-priced request is cut to
    /// what is left of the record cap.
    pub async fn broker_call(
        &self,
        user_id: i64,
        channel_id: Option<i64>,
        purpose: &str,
        chosen: &Chosen,
        mut request: Request,
    ) -> Result<Outcome, BrokeredError> {
        let broker = &chosen.broker;
        let info = broker.info();
        let estimate = broker.estimate_usd(&request);
        let mut max_cost = estimate;
        match info.billing {
            Billing::Paid => {
                let budget = self.broker_budget(user_id).await?;
                if budget.spent_usd + estimate > budget.spend_cap_usd + 1e-9 {
                    return Err(BrokeredError::Cap(spend_cap_message(
                        budget.spend_cap_usd,
                        budget.spent_usd,
                    )));
                }
                max_cost = estimate
                    .min(budget.spend_cap_usd - budget.spent_usd)
                    .max(0.0);
            }
            Billing::FreeTier => {
                let cap = self.record_cap(user_id, broker.as_ref()).await?;
                let used = self.records_used(user_id, broker.id()).await?;
                let left = i64::from(cap) - used;
                if let Request::SubredditPosts { limit, .. } = &mut request {
                    if left < i64::from(planner::MIN_LIMIT.min(*limit)) {
                        return Err(BrokeredError::Cap(record_cap_message(info.name, cap, used)));
                    }
                    *limit = (*limit).min(u32::try_from(left).unwrap_or(u32::MAX));
                } else if left <= 0 {
                    return Err(BrokeredError::Cap(record_cap_message(info.name, cap, used)));
                }
            }
        }
        let sku = broker
            .capability(request.platform(), request.operation())
            .map_or("unknown", |c| c.sku);
        let description = request.describe();
        let call = Call {
            request,
            max_cost_usd: max_cost,
        };
        let result = broker.run(&self.http, &chosen.key, &call).await;
        let (items, records, cost, error) = match &result {
            Ok(o) => (o.items, o.records, o.cost_usd, None),
            Err(e) => (0, 0, None, Some(e.to_string())),
        };
        // A failed call usually costs nothing; count the estimate only for
        // successes that didn't report a cost.
        let est = if result.is_ok() { estimate } else { 0.0 };
        if let Err(e) = self
            .store
            .record_broker_call(
                user_id,
                &NewBrokerCall {
                    broker: broker.id(),
                    sku,
                    purpose,
                    channel_id,
                    request: &description,
                    items: i64::from(items),
                    records: i64::from(records),
                    cost_usd: cost,
                    est_cost_usd: est,
                    ok: result.is_ok(),
                    error: error.as_deref(),
                },
            )
            .await
        {
            tracing::error!(user_id, error = %e, "could not record a data provider call");
        }
        result.map_err(|e| {
            if let BrokerError::CostCeiling { .. } = e {
                BrokeredError::Channel(ChannelError::Blocked(format!(
                    "{}: no source could serve this within the cost ceiling (${max_cost:.4})",
                    info.name
                )))
            } else {
                BrokeredError::Channel(e.into_channel_error())
            }
        })
    }

    /// Polls a broker-read channel (or previews one: `channel_id` `None`).
    pub async fn fetch_brokered(
        &self,
        user_id: i64,
        channel_id: Option<i64>,
        spec: &ChannelSpec,
        purpose: &str,
    ) -> Result<FetchOutcome, BrokeredError> {
        let platform = spec
            .kind()
            .broker_platform()
            .and_then(Platform::parse)
            .ok_or_else(|| {
                BrokeredError::Channel(ChannelError::InvalidConfig(
                    "not a data-provider channel".into(),
                ))
            })?;
        let wanted = spec
            .config
            .broker()
            .unwrap_or(sluice_channels::brokered::AUTO);
        let Some(chosen) = self.choose_broker(user_id, platform, wanted).await? else {
            return Err(BrokeredError::Channel(ChannelError::Unsupported(format!(
                "{} channels are read through a data provider: add your own key in Settings → Data providers",
                platform.name()
            ))));
        };
        // Reddit follows the budget plan.
        let mut limit = None;
        if let (ChannelConfig::Reddit(_), Some(id)) = (&spec.config, channel_id) {
            let plan = self.reddit_plan(user_id, &chosen, None).await?;
            if let Some(p) = plan.channels.iter().find(|c| c.channel_id == Some(id)) {
                self.lock_planned().insert(id, p.interval_hours);
                if p.paused {
                    return Err(BrokeredError::Cap(format!(
                        "Paused by the Reddit budget plan: {}",
                        p.note.clone().unwrap_or_else(|| plan.summary.clone())
                    )));
                }
                limit = Some(p.limit);
            }
        }
        let request = sluice_brokers::request_for(&spec.config, limit)
            .map_err(|m| BrokeredError::Channel(ChannelError::Unsupported(m)))?;
        let estimate = chosen.broker.estimate_usd(&request);
        let outcome = self
            .broker_call(user_id, channel_id, purpose, &chosen, request)
            .await?;
        let posts = match &outcome.data {
            Data::InstagramPosts { posts, .. } => {
                let handle = match &spec.config {
                    ChannelConfig::Instagram(c) => c.handle.as_str(),
                    _ => "",
                };
                sluice_brokers::convert::instagram(posts, handle)
            }
            Data::TiktokVideos { videos, .. } => {
                let handle = match &spec.config {
                    ChannelConfig::Tiktok(c) => c.handle.as_str(),
                    _ => "",
                };
                sluice_brokers::convert::tiktok(videos, handle)
            }
            Data::RedditPosts { posts, .. } => {
                sluice_brokers::convert::reddit(posts, spec.config.min_score())
            }
            Data::Profile(_) => Vec::new(),
            Data::NotFound { reason } => {
                return Err(BrokeredError::Channel(ChannelError::NotFound(format!(
                    "{} on {} ({reason})",
                    spec.title.as_deref().unwrap_or("this account"),
                    platform.name()
                ))));
            }
        };
        let note = match chosen.broker.info().billing {
            Billing::Paid => Some(format!(
                "Read through {}: this call cost ${:.4}",
                chosen.broker.info().name,
                outcome.cost_usd.unwrap_or(estimate)
            )),
            Billing::FreeTier => Some(format!(
                "Read through {}'s free tier: {} records",
                chosen.broker.info().name,
                outcome.records
            )),
        };
        let mut fetched = FetchOutcome {
            posts,
            state: FetchState::default(),
            not_modified: false,
            title: None,
            note,
        };
        if let Some(first) = fetched.posts.first()
            && matches!(platform, Platform::Instagram | Platform::Tiktok)
            && let (Some(name), Some(handle)) = (&first.author, &first.author_handle)
            && name.trim_start_matches('@') != handle.trim_start_matches('@')
        {
            fetched.title = Some(format!("{name} ({handle})"));
        }
        Ok(fetched)
    }

    pub(super) fn lock_planned(&self) -> std::sync::MutexGuard<'_, HashMap<i64, u32>> {
        self.planned_intervals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Hours until the next poll of a broker-read channel: the user's
    /// interval, else the Reddit plan's, else the kind's default.
    pub(super) fn broker_interval_hours(&self, channel: &Channel) -> Option<u32> {
        let spec = crate::typed::spec_of(channel).ok()?;
        spec.config.broker()?;
        Some(
            spec.config
                .interval_hours()
                .or_else(|| self.lock_planned().get(&channel.id).copied())
                .unwrap_or_else(|| sluice_channels::brokered::default_interval_hours(&spec.config))
                .clamp(1, 720),
        )
    }

    /// The Reddit budget plan of `user_id`'s broker-read subreddits on
    /// `chosen`'s provider, with `adding` (a channel being added) last.
    pub async fn reddit_plan(
        &self,
        user_id: i64,
        chosen: &Chosen,
        adding: Option<&sluice_channels::RedditConfig>,
    ) -> Result<Plan, StoreError> {
        let channels = self.store.channels(user_id).await?;
        let mut wanted: Vec<Wanted> = channels
            .iter()
            .filter(|c| {
                c.channel_type == ChannelKind::Reddit.as_str()
                    && !c.disabled
                    && c.is_fetched()
                    && c.has_broker()
            })
            .filter_map(|c| {
                let spec = crate::typed::spec_of(c).ok()?;
                let ChannelConfig::Reddit(r) = &spec.config else {
                    return None;
                };
                // Channels pinned to another provider are planned there.
                if r.broker.as_deref().is_some_and(|b| {
                    b != sluice_channels::brokered::AUTO && b != chosen.broker.id()
                }) {
                    return None;
                }
                wanted_of(r, Some(c.id))
            })
            .collect();
        if let Some(r) = adding {
            wanted.extend(wanted_of(r, None));
        }
        let info = chosen.broker.info();
        let budget = match info.billing {
            Billing::FreeTier => {
                let cap = self.record_cap(user_id, chosen.broker.as_ref()).await?;
                let used = self.records_used(user_id, info.id).await?;
                Budget {
                    pricing: Pricing::Records,
                    monthly: f64::from(cap),
                    used: used as f64,
                    allowance: match info.allowance {
                        Some(sluice_brokers::Allowance::RecordsPerMonth { records }) => {
                            Some(f64::from(records))
                        }
                        _ => None,
                    },
                }
            }
            Billing::Paid => {
                let budget = self.broker_budget(user_id).await?;
                let cap = chosen
                    .broker
                    .capability(Platform::Reddit, sluice_brokers::Operation::SubredditPosts);
                Budget {
                    pricing: Pricing::UsdPerPage {
                        usd_per_page: cap.map_or(0.0012, |c| c.est_cost_usd),
                        page_size: cap.map_or(100, |c| c.items_per_call),
                    },
                    monthly: budget.spend_cap_usd,
                    used: budget.spent_usd,
                    allowance: None,
                }
            }
        };
        // The plan is a monthly rhythm, planned against the whole month;
        // what this month has already used is enforced call by call
        // (`broker_call` cuts or refuses a request past the cap).
        let budget = Budget {
            used: 0.0,
            ..budget
        };
        Ok(planner::plan(&wanted, budget))
    }

    /// Copies the media of broker-read posts (images, posters, small
    /// videos, avatars) into Sluice's own storage, rewriting the posts to
    /// point there. Copies made by an earlier poll are reused; a failed
    /// download keeps the provider's address.
    pub async fn localize_media(&self, user_id: i64, posts: &mut [FetchedPost]) {
        let Some(store) = self.media() else { return };
        let week = time::now().format("%G-%V").to_string();
        let mut jobs: Vec<Job> = Vec::new();
        for (i, post) in posts.iter().enumerate() {
            let Some(extra) = &post.extra else { continue };
            let kind = extra.get("type").and_then(Value::as_str).unwrap_or("");
            let id = extra
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or(&post.guid);
            let prefix = match kind {
                "instagram_post" => "ig",
                "tiktok_video" => "tt",
                "reddit_post" => "rd",
                _ => continue,
            };
            let mut push =
                |path: Vec<PathPart>, url: Option<&str>, key: String, kind: MediaKind| {
                    if let Some(url) = url.filter(|u| u.starts_with("http")) {
                        jobs.push(Job {
                            post: i,
                            path,
                            url: url.to_owned(),
                            key,
                            kind,
                        });
                    }
                };
            if let Some(media) = extra.get("media").and_then(Value::as_array) {
                for (m, item) in media.iter().enumerate() {
                    push(
                        vec![
                            PathPart::Key("media"),
                            PathPart::Index(m),
                            PathPart::Key("url"),
                        ],
                        item.get("url").and_then(Value::as_str),
                        format!("{prefix}:{id}:{m}"),
                        MediaKind::Image,
                    );
                    push(
                        vec![
                            PathPart::Key("media"),
                            PathPart::Index(m),
                            PathPart::Key("video_url"),
                        ],
                        item.get("video_url").and_then(Value::as_str),
                        format!("{prefix}:{id}:{m}:video"),
                        MediaKind::Video,
                    );
                }
            }
            push(
                vec![PathPart::Key("cover")],
                extra.get("cover").and_then(Value::as_str),
                format!("{prefix}:{id}:cover"),
                MediaKind::Image,
            );
            push(
                vec![PathPart::Key("video_url")],
                extra.get("video_url").and_then(Value::as_str),
                format!("{prefix}:{id}:video"),
                MediaKind::Video,
            );
            if let (Some(avatar), Some(handle)) = (
                &post.author_avatar,
                post.author_handle.as_deref().or(post.author.as_deref()),
            ) {
                push(
                    vec![PathPart::Avatar],
                    Some(avatar.as_str()),
                    format!("{prefix}:avatar:{}:{week}", handle.to_lowercase()),
                    MediaKind::Image,
                );
            }
        }
        if jobs.is_empty() {
            return;
        }
        // One download per key (an avatar is shared by every post of the
        // account): concurrent copies of one key would replace each other.
        let mut unique: Vec<Job> = Vec::new();
        for job in &jobs {
            if !unique.iter().any(|u| u.key == job.key) {
                unique.push(job.clone());
            }
        }
        let copies: std::collections::HashMap<String, Option<String>> =
            futures_util::stream::iter(unique)
                .map(|job| {
                    let store = Arc::clone(&store);
                    async move {
                        let local = self.cache_one(user_id, &store, &job).await;
                        (job.key, local)
                    }
                })
                .buffer_unordered(MEDIA_CONCURRENCY)
                .collect()
                .await;
        let results = jobs.into_iter().map(|job| {
            let local = copies.get(&job.key).cloned().flatten();
            (job, local)
        });
        let expires = time::format(time::now() + chrono::Duration::hours(VIDEO_URL_HOURS));
        for (job, local) in results {
            let post = &mut posts[job.post];
            match (&job.path[..], local) {
                ([PathPart::Avatar], Some(local)) => post.author_avatar = Some(local),
                (_, Some(local)) => {
                    if let Some(slot) = post.extra.as_mut().and_then(|e| locate(e, &job.path)) {
                        *slot = Value::String(local);
                    }
                }
                // A video kept at the provider: say when its address expires.
                (_, None) if job.kind == MediaKind::Video => {
                    let mut parent_path = job.path.clone();
                    parent_path.pop();
                    if let Some(Value::Object(parent)) =
                        post.extra.as_mut().and_then(|e| locate(e, &parent_path))
                    {
                        parent.insert("video_remote".into(), Value::Bool(true));
                        parent.insert("video_expires_at".into(), Value::String(expires.clone()));
                    }
                }
                _ => {}
            }
        }
        self.enforce_media_quota(user_id, &store).await;
    }

    /// One copy: an earlier one by its key, else a download.
    async fn cache_one(&self, user_id: i64, store: &MediaStore, job: &Job) -> Option<String> {
        if let Ok(Some(row)) = self.store.media_by_key(user_id, &job.key).await
            && store.path(&row.token).is_some_and(|p| p.exists())
        {
            return Some(format!("{MEDIA_PATH}{}", row.token));
        }
        let max = match job.kind {
            MediaKind::Image => store.limits.max_image_bytes,
            MediaKind::Video => store.limits.max_video_bytes,
        };
        if max == 0 {
            return None;
        }
        let (mime, bytes) = match self.download(&job.url, job.kind, max).await {
            Ok(got) => got,
            Err(reason) => {
                tracing::debug!(url = %job.url, %reason, "media not copied");
                return None;
            }
        };
        let token = media::new_token();
        if let Err(e) = store.write(&token, &bytes).await {
            tracing::warn!(error = %e, "could not write a media copy");
            return None;
        }
        match self
            .store
            .insert_media(
                user_id,
                &token,
                &job.key,
                &mime,
                i64::try_from(bytes.len()).unwrap_or(i64::MAX),
            )
            .await
        {
            Ok(old) => {
                if let Some(old) = old {
                    store.remove(&old).await;
                }
                Some(format!("{MEDIA_PATH}{token}"))
            }
            Err(e) => {
                tracing::warn!(error = %e, "could not record a media copy");
                store.remove(&token).await;
                None
            }
        }
    }

    /// Downloads a file of `kind` no bigger than `max` bytes, through the
    /// guarded client.
    async fn download(
        &self,
        url: &str,
        kind: MediaKind,
        max: u64,
    ) -> Result<(String, Vec<u8>), String> {
        let mut response = self
            .http
            .get(url)
            .timeout(std::time::Duration::from_secs(120))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !response.status().is_success() {
            return Err(format!("HTTP {}", response.status()));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let mime = media::accepted_mime(content_type.as_deref(), url, kind)
            .ok_or_else(|| format!("not an {kind:?}: {content_type:?}"))?;
        if response.content_length().is_some_and(|n| n > max) {
            return Err("too big".into());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
            bytes.extend_from_slice(&chunk);
            if bytes.len() as u64 > max {
                return Err("too big".into());
            }
        }
        if bytes.is_empty() {
            return Err("empty".into());
        }
        Ok((mime, bytes))
    }

    /// Drops a user's least recently used copies while over quota (down to
    /// 90 % of it, so it doesn't run on every poll).
    pub async fn enforce_media_quota(&self, user_id: i64, store: &MediaStore) {
        let max = i64::try_from(store.limits.max_bytes_per_user).unwrap_or(i64::MAX);
        let Ok(mut total) = self.store.media_total(user_id).await else {
            return;
        };
        if total <= max {
            return;
        }
        let target = max / 10 * 9;
        while total > target {
            let Ok(batch) = self.store.media_lru(user_id, 200).await else {
                return;
            };
            if batch.is_empty() {
                return;
            }
            let mut ids = Vec::new();
            for row in &batch {
                if total <= target {
                    break;
                }
                total -= row.bytes;
                ids.push(row.id);
                store.remove(&row.token).await;
            }
            if self.store.delete_media(&ids).await.is_err() {
                return;
            }
        }
    }

    /// Quotas for every user, and files no copy names any more.
    pub async fn maintain_media(&self) -> u64 {
        let Some(store) = self.media() else { return 0 };
        if let Ok(totals) = self.store.media_totals().await {
            for (user_id, _) in totals {
                self.enforce_media_quota(user_id, &store).await;
            }
        }
        let mut removed = 0;
        let Ok(mut dirs) = tokio::fs::read_dir(store.dir()).await else {
            return 0;
        };
        while let Ok(Some(dir)) = dirs.next_entry().await {
            let Ok(mut files) = tokio::fs::read_dir(dir.path()).await else {
                continue;
            };
            while let Ok(Some(file)) = files.next_entry().await {
                let name = file.file_name().to_string_lossy().into_owned();
                let stray = name.ends_with(".part")
                    || !matches!(self.store.media_token_exists(&name).await, Ok(true));
                if stray && tokio::fs::remove_file(file.path()).await.is_ok() {
                    removed += 1;
                }
            }
        }
        removed
    }

    /// Reads a Reddit channel set aside through the user's data provider again.
    pub async fn reactivate_reddit(
        &self,
        user_id: i64,
        channel_id: i64,
    ) -> Result<Channel, crate::SubscribeError> {
        use crate::SubscribeError;
        let channel = self.store.channel(user_id, channel_id).await?;
        let spec = crate::typed::spec_of(&channel).map_err(SubscribeError::Channel)?;
        let ChannelConfig::Reddit(mut config) = spec.config else {
            return Err(SubscribeError::Channel(ChannelError::InvalidConfig(
                "only Reddit channels can be re-activated".into(),
            )));
        };
        if sluice_channels::brokered::subreddit(&config).is_none() {
            return Err(SubscribeError::Channel(ChannelError::Unsupported(
                sluice_channels::brokered::REDDIT_USERS_UNSUPPORTED.into(),
            )));
        }
        if !self.has_broker_for(user_id, Platform::Reddit).await {
            return Err(SubscribeError::Channel(ChannelError::Unsupported(
                "Add a data provider for Reddit in Settings → Data providers first".into(),
            )));
        }
        if config.broker.is_none() {
            config.broker = Some(sluice_channels::brokered::AUTO.into());
        }
        let parsed = ChannelConfig::Reddit(config);
        let base = channel.site_url.as_deref().unwrap_or(&channel.feed_url);
        let identity = crate::typed::identity_url(base, &parsed);
        let updated = self
            .store
            .set_channel_config(
                user_id,
                channel_id,
                &identity,
                &parsed.config_json().to_string(),
            )
            .await?;
        self.wake();
        Ok(updated)
    }
}

#[derive(Debug, Clone, PartialEq)]
enum PathPart {
    Key(&'static str),
    Index(usize),
    Avatar,
}

#[derive(Clone)]
struct Job {
    post: usize,
    path: Vec<PathPart>,
    url: String,
    key: String,
    kind: MediaKind,
}

fn locate<'a>(value: &'a mut Value, path: &[PathPart]) -> Option<&'a mut Value> {
    let mut v = value;
    for part in path {
        v = match part {
            PathPart::Key(k) => v.get_mut(*k)?,
            PathPart::Index(i) => v.get_mut(*i)?,
            PathPart::Avatar => return None,
        };
    }
    Some(v)
}

fn wanted_of(r: &sluice_channels::RedditConfig, channel_id: Option<i64>) -> Option<Wanted> {
    let Request::SubredditPosts {
        subreddit,
        sort,
        timeframe,
        limit,
    } = sluice_brokers::request_for(&ChannelConfig::Reddit(r.clone()), None).ok()?
    else {
        return None;
    };
    Some(Wanted {
        channel_id,
        subreddit,
        sort,
        timeframe,
        limit,
        interval_hours: r.interval_hours,
    })
}
