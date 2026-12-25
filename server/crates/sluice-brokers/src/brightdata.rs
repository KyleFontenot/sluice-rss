//! Bright Data's Reddit scraper (<https://brightdata.com>), for subreddits
//! within a free tier that renews every month.
//!
//! Terms as documented on 2026-12-25
//! (<https://docs.brightdata.com/general/account/billing-and-pricing/free-tier>,
//! <https://brightdata.com/pricing/web-scraper>): 5,000 free credits a
//! month, renewed on the 1st, no rollover, no card needed for the Scraper
//! API; one credit per delivered record (one Reddit post); $1.50 per 1,000
//! records past that. **Usage does not stop by itself at the allowance** (an
//! account without funds goes negative and is suspended), so Sluice counts
//! records and refuses to ask for more than the user's cap, which can't be
//! set above the allowance; every request also carries `limit_per_input`.
//!
//! API: the posts dataset `gd_lvz8ah06191smkebj4`, "discover by subreddit
//! URL". `POST {base}/datasets/v3/scrape?dataset_id=…&type=discover_new&discover_by=subreddit_url&format=json`
//! with `Authorization: Bearer <key>` and
//! `{"input": [{"url": "https://www.reddit.com/r/x/", "sort_by": "Hot"}], "limit_per_input": N}`
//! answers the records within a minute, else `202 {"snapshot_id"}`; then
//! `GET /datasets/v3/progress/{id}` until `ready` and
//! `GET /datasets/v3/snapshot/{id}?format=json`.

use std::time::Duration;

use serde::Deserialize;

use crate::model::{Media, RedditPost};
use crate::{
    AccountStatus, Allowance, Billing, BoxFuture, Broker, BrokerError, BrokerInfo, Call,
    Capability, Data, Operation, Outcome, Platform, RedditSort, Request,
};

pub const BASE_URL: &str = "https://api.brightdata.com";
/// Reddit posts dataset.
pub const DATASET_ID: &str = "gd_lvz8ah06191smkebj4";
/// Free records each calendar month.
pub const FREE_RECORDS_PER_MONTH: u32 = 5_000;
/// Price per record past the free tier (pay as you go).
pub const USD_PER_RECORD: f64 = 0.0015;
const ID: &str = "brightdata";
const CALL_TIMEOUT: Duration = Duration::from_secs(90);
/// Progress checks of a snapshot before leaving it to the next poll.
const PROGRESS_POLLS: u32 = 18;
const PROGRESS_WAIT: Duration = Duration::from_secs(10);

static INFO: BrokerInfo = BrokerInfo {
    id: ID,
    name: "Bright Data",
    homepage: "https://brightdata.com/products/web-scraper/reddit",
    signup_url: "https://brightdata.com/cp/start",
    docs_url: "https://docs.brightdata.com/products/scrapers/reddit/introduction",
    key_help: "After signing up, create an API key under Account settings → API keys (the Scraper API needs no card). Sluice uses the Reddit posts scraper.",
    billing: Billing::FreeTier,
    pricing: "5,000 free records (Reddit posts) every month, renewed on the 1st, no card needed. Past that $1.50 per 1,000 records, which Sluice never asks for: it stops at your cap.",
    allowance: Some(Allowance::RecordsPerMonth {
        records: FREE_RECORDS_PER_MONTH,
    }),
    usd_per_record: Some(USD_PER_RECORD),
};

static CAPABILITIES: [Capability; 1] = [Capability {
    platform: Platform::Reddit,
    operation: Operation::SubredditPosts,
    sku: "reddit_posts.discover_by_subreddit_url",
    est_cost_usd: 0.0,
    items_per_call: 25,
}];

pub struct BrightData {
    base: String,
    poll_wait: Duration,
}

impl BrightData {
    pub fn new(base: Option<String>) -> Self {
        Self {
            base: base.unwrap_or_else(|| BASE_URL.to_owned()),
            poll_wait: PROGRESS_WAIT,
        }
    }

    /// Waits `wait` between progress checks of a snapshot (tests).
    #[must_use]
    pub fn with_poll_wait(mut self, wait: Duration) -> Self {
        self.poll_wait = wait;
        self
    }

    /// The request body for a subreddit request.
    pub fn body(request: &Request) -> Option<serde_json::Value> {
        let Request::SubredditPosts {
            subreddit,
            sort,
            timeframe,
            limit,
        } = request
        else {
            return None;
        };
        let mut input = serde_json::json!({
            "url": format!("https://www.reddit.com/r/{}/", subreddit.trim_start_matches("r/")),
            // Capitalised: the docs say lowercase is refused.
            "sort_by": match sort {
                RedditSort::Hot => "Hot",
                RedditSort::New => "New",
                RedditSort::Top => "Top",
            },
            "num_of_posts": limit,
        });
        if let (RedditSort::Top, Some(t)) = (sort, timeframe) {
            input["sort_by_time"] = serde_json::json!(match t {
                sluice_channels::RedditTimeframe::Hour => "Now",
                sluice_channels::RedditTimeframe::Day => "Today",
                sluice_channels::RedditTimeframe::Week => "This Week",
                sluice_channels::RedditTimeframe::Month => "This Month",
                sluice_channels::RedditTimeframe::Year => "This Year",
                sluice_channels::RedditTimeframe::All => "All Time",
            });
        }
        Some(serde_json::json!({ "input": [input], "limit_per_input": limit }))
    }

    async fn call(
        &self,
        http: &reqwest::Client,
        key: &str,
        call: &Call,
    ) -> Result<Outcome, BrokerError> {
        let Some(body) = Self::body(&call.request) else {
            return Err(BrokerError::Unsupported {
                broker: ID.into(),
                what: call.request.describe(),
            });
        };
        let limit = call.request.max_items() as usize;
        let url = format!(
            "{}/datasets/v3/scrape?dataset_id={DATASET_ID}&format=json&type=discover_new&discover_by=subreddit_url&include_errors=true",
            self.base
        );
        let response = http
            .post(&url)
            .bearer_auth(key)
            .timeout(CALL_TIMEOUT)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(&body).unwrap_or_default())
            .send()
            .await
            .map_err(network)?;
        let status = response.status().as_u16();
        let bytes = response.bytes().await.map_err(network)?;
        let records = match status {
            200 => parse_records(&bytes)?,
            202 => {
                let snapshot: Snapshot = serde_json::from_slice(&bytes).map_err(parse)?;
                self.wait_for(http, key, &snapshot.snapshot_id).await?
            }
            _ => return Err(error_for(status, &bytes)),
        };
        let billed = records.len();
        let mut posts: Vec<RedditPost> =
            records.into_iter().filter_map(Record::into_post).collect();
        posts.truncate(limit);
        let records = u32::try_from(billed).unwrap_or(u32::MAX);
        Ok(Outcome {
            items: u32::try_from(posts.len()).unwrap_or(u32::MAX),
            records,
            cost_usd: None,
            provider: Some("Bright Data".into()),
            data: if posts.is_empty() && billed == 0 {
                Data::NotFound {
                    reason: "no_posts".into(),
                }
            } else {
                Data::RedditPosts {
                    posts,
                    next_cursor: None,
                }
            },
        })
    }

    /// Polls a snapshot until it is ready, then downloads it.
    async fn wait_for(
        &self,
        http: &reqwest::Client,
        key: &str,
        snapshot_id: &str,
    ) -> Result<Vec<Record>, BrokerError> {
        if snapshot_id.is_empty()
            || !snapshot_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(BrokerError::Parse {
                broker: ID.into(),
                message: "bad snapshot id".into(),
            });
        }
        for _ in 0..PROGRESS_POLLS {
            tokio::time::sleep(self.poll_wait).await;
            let response = http
                .get(format!("{}/datasets/v3/progress/{snapshot_id}", self.base))
                .bearer_auth(key)
                .timeout(Duration::from_secs(30))
                .send()
                .await
                .map_err(network)?;
            let status = response.status().as_u16();
            let bytes = response.bytes().await.map_err(network)?;
            if status != 200 {
                return Err(error_for(status, &bytes));
            }
            let progress: Progress = serde_json::from_slice(&bytes).map_err(parse)?;
            match progress.status.as_str() {
                "ready" => {
                    let response = http
                        .get(format!(
                            "{}/datasets/v3/snapshot/{snapshot_id}?format=json",
                            self.base
                        ))
                        .bearer_auth(key)
                        .timeout(CALL_TIMEOUT)
                        .send()
                        .await
                        .map_err(network)?;
                    let status = response.status().as_u16();
                    let bytes = response.bytes().await.map_err(network)?;
                    if status != 200 {
                        return Err(error_for(status, &bytes));
                    }
                    return parse_records(&bytes);
                }
                "failed" | "canceled" => {
                    return Err(BrokerError::Status {
                        broker: ID.into(),
                        status: 200,
                        message: progress
                            .error_message
                            .unwrap_or_else(|| format!("the scrape {}", progress.status)),
                    });
                }
                _ => {}
            }
        }
        Err(BrokerError::Pending { broker: ID.into() })
    }
}

#[derive(Deserialize)]
struct Snapshot {
    #[serde(default)]
    snapshot_id: String,
}

#[derive(Deserialize)]
struct Progress {
    #[serde(default)]
    status: String,
    #[serde(default)]
    error_message: Option<String>,
}

fn network(e: reqwest::Error) -> BrokerError {
    BrokerError::Network {
        broker: ID.into(),
        message: if e.is_timeout() {
            "timed out".into()
        } else {
            e.to_string()
        },
    }
}

fn parse(e: serde_json::Error) -> BrokerError {
    BrokerError::Parse {
        broker: ID.into(),
        message: e.to_string(),
    }
}

/// One record of the posts dataset (the fields Sluice uses).
#[derive(Debug, Deserialize)]
pub struct Record {
    #[serde(default)]
    post_id: Option<serde_json::Value>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    user_posted: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    num_upvotes: Option<serde_json::Value>,
    #[serde(default)]
    num_comments: Option<serde_json::Value>,
    #[serde(default)]
    date_posted: Option<String>,
    #[serde(default)]
    tag: Option<String>,
    #[serde(default)]
    community_name: Option<String>,
    #[serde(default)]
    community_members_num: Option<serde_json::Value>,
    #[serde(default)]
    photos: Option<serde_json::Value>,
    #[serde(default)]
    videos: Option<serde_json::Value>,
    #[serde(default)]
    embedded_links: Option<serde_json::Value>,
    #[serde(default)]
    author_icon: Option<String>,
    /// Records that failed carry an error instead of a post.
    #[serde(default)]
    error: Option<serde_json::Value>,
}

fn number(v: &Option<serde_json::Value>) -> Option<i64> {
    match v.as_ref()? {
        serde_json::Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        serde_json::Value::String(s) => s.trim().replace(',', "").parse().ok(),
        _ => None,
    }
}

fn urls(v: &Option<serde_json::Value>) -> Vec<String> {
    match v.as_ref() {
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(|i| match i {
                serde_json::Value::String(s) => Some(s.clone()),
                serde_json::Value::Object(o) => o
                    .get("url")
                    .or_else(|| o.get("video_url"))
                    .and_then(|u| u.as_str())
                    .map(str::to_owned),
                _ => None,
            })
            .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
            .collect(),
        Some(serde_json::Value::String(s)) if s.starts_with("http") => vec![s.clone()],
        _ => Vec::new(),
    }
}

impl Record {
    /// The post, or `None` for an error record.
    pub fn into_post(self) -> Option<RedditPost> {
        if self.error.as_ref().is_some_and(|e| !e.is_null()) {
            return None;
        }
        let id = match self.post_id.as_ref()? {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Number(n) => n.to_string(),
            _ => return None,
        };
        let permalink = self
            .url
            .as_deref()
            .and_then(|u| url::Url::parse(u).ok())
            .map(|u| u.path().to_owned());
        let mut media: Vec<Media> = urls(&self.photos)
            .into_iter()
            .map(|url| Media {
                kind: "photo".into(),
                url: Some(url),
                video_url: None,
                width: None,
                height: None,
                duration_seconds: None,
            })
            .collect();
        media.extend(urls(&self.videos).into_iter().map(|video| Media {
            kind: "video".into(),
            url: None,
            video_url: Some(video),
            width: None,
            height: None,
            duration_seconds: None,
        }));
        // A link post's destination.
        let link = urls(&self.embedded_links)
            .into_iter()
            .find(|u| !u.contains("reddit.com/") && !u.contains("redd.it/"));
        Some(RedditPost {
            id,
            title: self.title.unwrap_or_default(),
            selftext: self.description.filter(|d| !d.trim().is_empty()),
            url: link.or(self.url),
            permalink,
            author: self.user_posted,
            author_avatar: self.author_icon,
            created_utc: self
                .date_posted
                .as_deref()
                .and_then(|d| chrono::DateTime::parse_from_rfc3339(d.trim()).ok())
                .map(|d| d.timestamp()),
            score: number(&self.num_upvotes),
            num_comments: number(&self.num_comments).and_then(|n| u64::try_from(n).ok()),
            upvote_ratio: None,
            subreddit: self
                .community_name
                .map(|c| c.trim_start_matches("r/").to_owned()),
            subreddit_subscribers: number(&self.community_members_num)
                .and_then(|n| u64::try_from(n).ok()),
            flair: self.tag.filter(|t| !t.trim().is_empty()),
            nsfw: None,
            media,
        })
    }
}

/// Parses a JSON array of records (an object with an error is an error).
pub fn parse_records(body: &[u8]) -> Result<Vec<Record>, BrokerError> {
    let value: serde_json::Value = serde_json::from_slice(body).map_err(parse)?;
    match value {
        serde_json::Value::Array(_) => serde_json::from_value(value).map_err(parse),
        serde_json::Value::Object(ref o) if o.contains_key("error") => Err(BrokerError::Status {
            broker: ID.into(),
            status: 200,
            message: o
                .get("error")
                .and_then(|e| e.as_str())
                .unwrap_or("error")
                .to_owned(),
        }),
        _ => Err(BrokerError::Parse {
            broker: ID.into(),
            message: "expected a list of records".into(),
        }),
    }
}

fn error_for(status: u16, body: &[u8]) -> BrokerError {
    let message = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| {
            v.get("error")
                .or_else(|| v.get("message"))
                .and_then(|e| e.as_str())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| format!("HTTP {status}"));
    let broker = ID.to_owned();
    match status {
        401 | 403 => BrokerError::Unauthorized { broker, message },
        402 => BrokerError::InsufficientFunds { broker, message },
        429 => BrokerError::RateLimited { broker },
        _ => BrokerError::Status {
            broker,
            status,
            message,
        },
    }
}

impl Broker for BrightData {
    fn info(&self) -> &BrokerInfo {
        &INFO
    }

    fn capabilities(&self) -> &[Capability] {
        &CAPABILITIES
    }

    /// Nothing within the free tier, which Sluice never leaves.
    fn estimate_usd(&self, _request: &Request) -> f64 {
        0.0
    }

    fn run<'a>(
        &'a self,
        http: &'a reqwest::Client,
        key: &'a str,
        call: &'a Call,
    ) -> BoxFuture<'a, Result<Outcome, BrokerError>> {
        Box::pin(self.call(http, key, call))
    }

    /// The free-tier status call costs nothing and proves the key.
    fn test_request(&self) -> Option<Request> {
        None
    }

    fn account<'a>(
        &'a self,
        http: &'a reqwest::Client,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<AccountStatus>, BrokerError>> {
        Box::pin(async move {
            let response = http
                .get(format!("{}/trials/free_tier", self.base))
                .bearer_auth(key)
                .timeout(Duration::from_secs(15))
                .send()
                .await
                .map_err(network)?;
            let status = response.status().as_u16();
            let bytes = response.bytes().await.map_err(network)?;
            if status != 200 {
                return Err(error_for(status, &bytes));
            }
            let detail: serde_json::Value = serde_json::from_slice(&bytes).map_err(parse)?;
            // The shape isn't documented in detail: look for a remaining count.
            let free_remaining = ["remaining", "remaining_credits", "credits_left", "balance"]
                .iter()
                .find_map(|k| detail.get(*k).and_then(serde_json::Value::as_f64));
            Ok(Some(AccountStatus {
                balance_usd: None,
                free_remaining,
                detail: Some(detail),
            }))
        })
    }
}
