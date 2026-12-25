//! AnyAPI (<https://getanyapi.com>): one endpoint per SKU,
//! `POST {base}/v1/run/{sku}` with a JSON body and `X-API-Key`, answering
//! `{output: {found, data, reason?}, provider, costUsd, items, ...}`.
//!
//! Prepaid wallet, no subscription; new accounts get a small starting
//! balance once. Every call passes `max_cost_usd`: when no source can serve
//! it at or under that, AnyAPI refuses before running and charges nothing.
//! A miss (`found: false`) is a success that is billed only if a source
//! charged. Calls that take longer than about a minute answer `202` with a
//! request id, polled at `GET /v1/requests/{id}`. `GET /v1/balance` is free.
//!
//! Schemas: <https://getanyapi.com/docs> (OpenAPI at
//! <https://getanyapi.com/docs/openapi.json>), read 2026-12-25.

use std::time::Duration;

use serde::Deserialize;

use crate::model::{InstagramPost, RedditPost, TiktokVideo};
use crate::{
    AccountStatus, Allowance, Billing, BoxFuture, Broker, BrokerError, BrokerInfo, Call,
    Capability, Data, Operation, Outcome, Platform, Request,
};

pub const BASE_URL: &str = "https://api.getanyapi.com";
const ID: &str = "anyapi";
/// Most posts one page of `reddit.subreddit_posts` returns.
pub const REDDIT_PAGE: u32 = 100;
/// Most pages one call may ask for.
pub const MAX_PAGES: u32 = 10;
/// How long one call may take (AnyAPI waits up to a minute before
/// answering 202).
const CALL_TIMEOUT: Duration = Duration::from_secs(75);
/// Polls of a 202 request before giving up until the next check.
const PENDING_POLLS: u32 = 6;

static INFO: BrokerInfo = BrokerInfo {
    id: ID,
    name: "AnyAPI",
    homepage: "https://getanyapi.com",
    signup_url: "https://getanyapi.com/sign-up",
    docs_url: "https://getanyapi.com/docs",
    key_help: "After signing up, create a key under Dashboard → API keys. A key that can also read the balance lets Sluice show what's left in your wallet.",
    billing: Billing::Paid,
    pricing: "Prepaid wallet, no subscription. Instagram posts from $0.26 per 1,000 requests (about 12 posts each, at most about $0.003 a request); TikTok videos from $0.25 per 1,000; subreddit posts from $0.29 per 1,000 (up to 100 posts a page, at most about $0.0012). New accounts start with $0.10 once.",
    allowance: Some(Allowance::OneTimeUsd { usd: 0.10 }),
    usd_per_record: None,
};

/// Worst-case per-call prices used for caps and estimates (AnyAPI routes
/// to the cheapest source that answers; these are the dearest lanes or a
/// conservative guess where the docs give only a floor).
static CAPABILITIES: [Capability; 5] = [
    Capability {
        platform: Platform::Instagram,
        operation: Operation::UserPosts,
        sku: "instagram.user_posts",
        est_cost_usd: 0.0032,
        items_per_call: 12,
    },
    Capability {
        platform: Platform::Instagram,
        operation: Operation::Profile,
        sku: "instagram.profile",
        est_cost_usd: 0.002,
        items_per_call: 1,
    },
    Capability {
        platform: Platform::Tiktok,
        operation: Operation::ProfileVideos,
        sku: "tiktok.profile_videos",
        est_cost_usd: 0.003,
        items_per_call: 30,
    },
    Capability {
        platform: Platform::Tiktok,
        operation: Operation::Profile,
        sku: "tiktok.profile",
        est_cost_usd: 0.002,
        items_per_call: 1,
    },
    Capability {
        platform: Platform::Reddit,
        operation: Operation::SubredditPosts,
        sku: "reddit.subreddit_posts",
        est_cost_usd: 0.0012,
        items_per_call: REDDIT_PAGE,
    },
];

pub struct AnyApi {
    base: String,
}

impl AnyApi {
    /// `base`: the API's address (`None`: [`BASE_URL`]).
    pub fn new(base: Option<String>) -> Self {
        Self {
            base: base.unwrap_or_else(|| BASE_URL.to_owned()),
        }
    }

    fn sku(request: &Request) -> &'static str {
        match request {
            Request::InstagramPosts { .. } => "instagram.user_posts",
            Request::InstagramProfile { .. } => "instagram.profile",
            Request::TiktokVideos { .. } => "tiktok.profile_videos",
            Request::TiktokProfile { .. } => "tiktok.profile",
            Request::SubredditPosts { .. } => "reddit.subreddit_posts",
        }
    }

    /// The JSON body for a request.
    pub fn body(request: &Request) -> serde_json::Value {
        use serde_json::json;
        match request {
            Request::InstagramPosts { handle, cursor }
            | Request::TiktokVideos { handle, cursor } => {
                let mut b = json!({ "handle": handle.trim_start_matches('@') });
                if let Some(c) = cursor {
                    b["cursor"] = json!(c);
                }
                b
            }
            Request::InstagramProfile { handle } | Request::TiktokProfile { handle } => {
                json!({ "handle": handle.trim_start_matches('@') })
            }
            Request::SubredditPosts {
                subreddit,
                sort,
                timeframe,
                limit,
            } => {
                let mut b = json!({
                    "subreddit": subreddit.trim_start_matches("r/"),
                    "sort": sort.as_str(),
                    "limit": (*limit).clamp(1, REDDIT_PAGE),
                });
                let pages = pages_for(*limit);
                if pages > 1 {
                    b["pages"] = json!(pages);
                }
                if let Some(t) = timeframe {
                    b["timeframe"] = json!(t.as_str());
                }
                b
            }
        }
    }

    async fn call(
        &self,
        http: &reqwest::Client,
        key: &str,
        call: &Call,
    ) -> Result<Outcome, BrokerError> {
        let sku = Self::sku(&call.request);
        let url = format!(
            "{}/v1/run/{sku}?max_cost_usd={:.4}",
            self.base,
            call.max_cost_usd.max(0.0)
        );
        let response = http
            .post(&url)
            .header("X-API-Key", key)
            .header(reqwest::header::ACCEPT, "application/json")
            .timeout(CALL_TIMEOUT)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(&Self::body(&call.request)).unwrap_or_default())
            .send()
            .await
            .map_err(network)?;
        let status = response.status().as_u16();
        let body = response.bytes().await.map_err(network)?;
        match status {
            200 => parse_envelope(&call.request, &body),
            202 => {
                let pending: Pending = serde_json::from_slice(&body).map_err(parse)?;
                self.poll(http, key, &call.request, &pending).await
            }
            _ => Err(error_for(status, &body)),
        }
    }

    /// Waits for a request that answered 202.
    async fn poll(
        &self,
        http: &reqwest::Client,
        key: &str,
        request: &Request,
        pending: &Pending,
    ) -> Result<Outcome, BrokerError> {
        let Some(id) = pending.request_id.as_deref() else {
            return Err(BrokerError::Pending { broker: ID.into() });
        };
        let wait = Duration::from_secs(pending.retry_after_seconds.unwrap_or(5).clamp(1, 30));
        for _ in 0..PENDING_POLLS {
            tokio::time::sleep(wait).await;
            let response = http
                .get(format!("{}/v1/requests/{id}", self.base))
                .header("X-API-Key", key)
                .header(reqwest::header::ACCEPT, "application/json")
                .timeout(CALL_TIMEOUT)
                .send()
                .await
                .map_err(network)?;
            let status = response.status().as_u16();
            let body = response.bytes().await.map_err(network)?;
            if status != 200 && status != 202 {
                return Err(error_for(status, &body));
            }
            let value: serde_json::Value = serde_json::from_slice(&body).map_err(parse)?;
            // The finished request carries the run's envelope, at the top
            // level or under `result`/`response`.
            for candidate in [Some(&value), value.get("result"), value.get("response")]
                .into_iter()
                .flatten()
            {
                if candidate.get("output").is_some() {
                    let bytes = serde_json::to_vec(candidate).map_err(parse)?;
                    return parse_envelope(request, &bytes);
                }
            }
            match value.get("status").and_then(|s| s.as_str()) {
                Some("failed") | Some("expired") => {
                    return Err(BrokerError::Status {
                        broker: ID.into(),
                        status,
                        message: value
                            .get("error")
                            .and_then(|e| e.as_str())
                            .unwrap_or("the request failed")
                            .to_owned(),
                    });
                }
                _ => {}
            }
        }
        Err(BrokerError::Pending { broker: ID.into() })
    }
}

/// Pages a subreddit request of `limit` posts takes.
pub fn pages_for(limit: u32) -> u32 {
    limit.div_ceil(REDDIT_PAGE).clamp(1, MAX_PAGES)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pending {
    #[serde(default)]
    request_id: Option<String>,
    #[serde(default)]
    retry_after_seconds: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Envelope {
    #[serde(default)]
    output: Option<Output>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    cost_usd: Option<f64>,
    #[serde(default)]
    items: Option<u32>,
}

#[derive(Deserialize)]
struct Output {
    #[serde(default)]
    found: bool,
    #[serde(default)]
    data: Option<serde_json::Value>,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PostsData<T> {
    #[serde(default = "Vec::new")]
    posts: Vec<T>,
    #[serde(default)]
    next_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VideosData {
    #[serde(default)]
    videos: Vec<TiktokVideo>,
    #[serde(default)]
    next_cursor: Option<String>,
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

/// Parses a 200 answer for `request`.
pub fn parse_envelope(request: &Request, body: &[u8]) -> Result<Outcome, BrokerError> {
    let env: Envelope = serde_json::from_slice(body).map_err(parse)?;
    let base = |data: Data| Outcome {
        items: env.items.unwrap_or(0),
        cost_usd: env.cost_usd,
        records: 0,
        provider: env.provider.clone(),
        data,
    };
    let Some(output) = env.output.as_ref() else {
        return Ok(base(Data::NotFound {
            reason: "empty".into(),
        }));
    };
    let data = match (&output.data, output.found) {
        (Some(d), true) if !d.is_null() => d.clone(),
        _ => {
            return Ok(base(Data::NotFound {
                reason: output.reason.clone().unwrap_or_else(|| "not_found".into()),
            }));
        }
    };
    let data = match request {
        Request::InstagramPosts { .. } => {
            let d: PostsData<InstagramPost> = serde_json::from_value(data).map_err(parse)?;
            Data::InstagramPosts {
                posts: d.posts,
                next_cursor: d.next_cursor,
            }
        }
        Request::TiktokVideos { .. } => {
            let d: VideosData = serde_json::from_value(data).map_err(parse)?;
            Data::TiktokVideos {
                videos: d.videos.into_iter().map(TiktokVideo::normalise).collect(),
                next_cursor: d.next_cursor,
            }
        }
        Request::SubredditPosts { .. } => {
            let d: PostsData<RedditPost> = serde_json::from_value(data).map_err(parse)?;
            Data::RedditPosts {
                posts: d.posts,
                next_cursor: d.next_cursor,
            }
        }
        Request::InstagramProfile { .. } | Request::TiktokProfile { .. } => {
            Data::Profile(serde_json::from_value(data).map_err(parse)?)
        }
    };
    Ok(base(data))
}

#[derive(Deserialize)]
struct ErrorBody {
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    code: Option<String>,
}

/// The error for a non-2xx answer.
pub fn error_for(status: u16, body: &[u8]) -> BrokerError {
    let parsed: Option<ErrorBody> = serde_json::from_slice(body).ok();
    let code = parsed
        .as_ref()
        .and_then(|b| b.code.clone())
        .unwrap_or_default();
    let message = parsed
        .as_ref()
        .and_then(|b| b.error.clone().or_else(|| b.message.clone()))
        .unwrap_or_else(|| format!("HTTP {status}"));
    // Messages may run long (with links to top up): keep the first sentence.
    let short = message
        .split(". ")
        .next()
        .unwrap_or(&message)
        .chars()
        .take(200)
        .collect::<String>();
    let broker = ID.to_owned();
    match (status, code.as_str()) {
        (_, "max_cost_exceeded") => BrokerError::CostCeiling {
            broker,
            ceiling: 0.0,
        },
        (401 | 403, _) => BrokerError::Unauthorized {
            broker,
            message: short,
        },
        (402, _) => BrokerError::InsufficientFunds {
            broker,
            message: short,
        },
        (404 | 422, _) => BrokerError::Unsupported {
            broker,
            what: short,
        },
        (429, _) => BrokerError::RateLimited { broker },
        _ => BrokerError::Status {
            broker,
            status,
            message: short,
        },
    }
}

impl Broker for AnyApi {
    fn info(&self) -> &BrokerInfo {
        &INFO
    }

    fn capabilities(&self) -> &[Capability] {
        &CAPABILITIES
    }

    fn pages(&self, request: &Request) -> u32 {
        match request {
            Request::SubredditPosts { limit, .. } => pages_for(*limit),
            _ => 1,
        }
    }

    fn estimate_usd(&self, request: &Request) -> f64 {
        let per = self
            .capability(request.platform(), request.operation())
            .map_or(0.005, |c| c.est_cost_usd);
        per * f64::from(self.pages(request))
    }

    fn run<'a>(
        &'a self,
        http: &'a reqwest::Client,
        key: &'a str,
        call: &'a Call,
    ) -> BoxFuture<'a, Result<Outcome, BrokerError>> {
        Box::pin(self.call(http, key, call))
    }

    fn test_request(&self) -> Option<Request> {
        Some(Request::InstagramProfile {
            handle: "nasa".into(),
        })
    }

    fn account<'a>(
        &'a self,
        http: &'a reqwest::Client,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<AccountStatus>, BrokerError>> {
        Box::pin(async move {
            let response = http
                .get(format!("{}/v1/balance", self.base))
                .header("X-API-Key", key)
                .header(reqwest::header::ACCEPT, "application/json")
                .timeout(Duration::from_secs(15))
                .send()
                .await
                .map_err(network)?;
            let status = response.status().as_u16();
            let body = response.bytes().await.map_err(network)?;
            match status {
                200 => {
                    let v: serde_json::Value = serde_json::from_slice(&body).map_err(parse)?;
                    Ok(Some(AccountStatus {
                        balance_usd: v.get("usd").and_then(serde_json::Value::as_f64),
                        free_remaining: None,
                        detail: None,
                    }))
                }
                // A "Run APIs" key can't read the balance: not an error.
                403 => Ok(None),
                _ => Err(error_for(status, &body)),
            }
        })
    }
}
