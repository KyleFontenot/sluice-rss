//! HTTP for event sources: one client with Sluice's user agent, short
//! timeouts, a body limit, and a minimum gap between requests to each host
//! (crates.io asks crawlers for at most one request a second).
//!
//! Sluice identifies itself honestly. It sends no browser user agent, no
//! cookies, and does not retry around robot checks: a site that refuses an
//! automated check gets [`EventError::Blocked`] and is asked again later.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::de::DeserializeOwned;
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::EventError;

/// Identifies Sluice (crates.io and others ask for a way to reach the
/// software's maintainers; this names the project, nothing about the user).
pub const USER_AGENT: &str = concat!(
    "Sluice/",
    env!("CARGO_PKG_VERSION"),
    " (self-hosted feed reader; event channels; +https://github.com/KyleFontenot/sluice-rss)"
);

/// Largest response read.
const MAX_BODY: usize = 6 * 1024 * 1024;

/// A shared client with the fetch policy from the environment
/// (`SLUICE_ALLOW_PRIVATE_FETCH`, `SLUICE_FETCH_ALLOWLIST`; strict when
/// unset or invalid). The server uses [`client_for`] with its own policy.
pub fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| client_for(&sluice_net::FetchPolicy::from_env().unwrap_or_default()))
}

/// A client for event sources, guarded by `policy` against fetches into
/// the private network (watched pages and prices are the user's to choose).
pub fn client_for(policy: &sluice_net::FetchPolicy) -> reqwest::Client {
    sluice_net::client_builder(policy, 6)
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(25))
        .build()
        .expect("reqwest client builds")
}

/// Minimum time between two requests to a host.
fn gap(host: &str) -> Duration {
    match host {
        // https://crates.io/data-access: at most 1 request per second.
        "crates.io" => Duration::from_millis(1100),
        "hub.docker.com" | "api.github.com" | "pypi.org" => Duration::from_millis(500),
        "earthquake.usgs.gov" => Duration::from_millis(500),
        "api.keepa.com" => Duration::from_secs(2),
        _ => Duration::from_millis(300),
    }
}

async fn wait_turn(host: &str) {
    static NEXT: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    let slots = NEXT.get_or_init(Mutex::default);
    let at = {
        let mut slots = slots.lock().await;
        let now = Instant::now();
        let at = slots.get(host).copied().unwrap_or(now).max(now);
        slots.insert(host.to_owned(), at + gap(host));
        at
    };
    tokio::time::sleep_until(at).await;
}

/// The host of an address, for messages (never the whole address).
pub fn host_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.host_str()
                .map(|h| h.trim_start_matches("www.").to_owned())
        })
        .unwrap_or_else(|| "the source".to_owned())
}

/// A response that was read.
#[derive(Debug, Clone)]
pub struct Got {
    pub status: u16,
    /// Address after redirects.
    pub url: String,
    pub etag: Option<String>,
    pub body: String,
    /// `Link: <...>; rel="next"`, for paginated registries.
    pub next_link: Option<String>,
    pub retry_after: Option<u64>,
}

/// A GET request.
#[derive(Debug, Clone, Default)]
pub struct Request<'a> {
    pub accept: &'a str,
    pub etag: Option<&'a str>,
    pub bearer: Option<&'a str>,
    pub headers: &'a [(&'static str, &'a str)],
}

/// GETs `url`. Any status is returned (the caller decides what a 403 or a
/// 404 means for its source); only transport failures and oversize bodies
/// are errors. Errors name the host only.
pub async fn get(http: &reqwest::Client, url: &str, req: &Request<'_>) -> Result<Got, EventError> {
    let host = host_of(url);
    wait_turn(&host).await;
    let mut headers = HeaderMap::new();
    if !req.accept.is_empty()
        && let Ok(v) = HeaderValue::from_str(req.accept)
    {
        headers.insert(reqwest::header::ACCEPT, v);
    }
    if let Some(etag) = req.etag
        && let Ok(v) = HeaderValue::from_str(etag)
    {
        headers.insert(reqwest::header::IF_NONE_MATCH, v);
    }
    if let Some(token) = req.bearer
        && let Ok(v) = HeaderValue::from_str(&format!("Bearer {token}"))
    {
        headers.insert(reqwest::header::AUTHORIZATION, v);
    }
    for (name, value) in req.headers {
        if let (Ok(n), Ok(v)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            headers.insert(n, v);
        }
    }
    let response = http.get(url).headers(headers).send().await.map_err(|e| {
        if sluice_net::is_refused(&e) {
            return EventError::invalid(sluice_net::BLOCKED_MESSAGE);
        }
        let e = e.without_url();
        let why = if e.is_timeout() {
            "timed out"
        } else if e.is_connect() {
            "could not connect"
        } else {
            "request failed"
        };
        EventError::source(format!("{host}: {why}"))
    })?;
    let status = response.status().as_u16();
    let final_url = response.url().to_string();
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    let etag = header("etag");
    let retry_after = header("retry-after").and_then(|v| v.trim().parse().ok());
    let next_link = header("link").and_then(|l| next_link(&l));
    if response
        .content_length()
        .is_some_and(|n| n as usize > MAX_BODY)
    {
        return Err(EventError::source(format!("{host} sent too much")));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|_| EventError::source(format!("{host}: the answer was cut off")))?;
    if bytes.len() > MAX_BODY {
        return Err(EventError::source(format!("{host} sent too much")));
    }
    Ok(Got {
        status,
        url: final_url,
        etag,
        body: String::from_utf8_lossy(&bytes).into_owned(),
        next_link,
        retry_after,
    })
}

/// The `rel="next"` target of a Link header.
fn next_link(header: &str) -> Option<String> {
    header.split(',').find_map(|part| {
        let (target, params) = part.split_once(';')?;
        params.contains("rel=\"next\"").then(|| {
            target
                .trim()
                .trim_start_matches('<')
                .trim_end_matches('>')
                .to_owned()
        })
    })
}

/// The usual reading of a status: 2xx fine, 404 not found, 429 slow down.
pub fn check_status(got: &Got, host: &str, what: &str) -> Result<(), EventError> {
    match got.status {
        200..=299 | 304 => Ok(()),
        404 | 410 => Err(EventError::NotFound(format!(
            "{host} has no {what} by that name"
        ))),
        429 => Err(EventError::RateLimited(host.to_owned())),
        s => Err(EventError::source(format!("{host} answered HTTP {s}"))),
    }
}

/// GETs JSON with the usual status reading.
pub async fn get_json<T: DeserializeOwned>(
    http: &reqwest::Client,
    url: &str,
    what: &str,
) -> Result<T, EventError> {
    let got = get(
        http,
        url,
        &Request {
            accept: "application/json",
            ..Request::default()
        },
    )
    .await?;
    let host = host_of(url);
    check_status(&got, &host, what)?;
    parse_json(&got.body, &host)
}

pub fn parse_json<T: DeserializeOwned>(body: &str, host: &str) -> Result<T, EventError> {
    serde_json::from_str(body)
        .map_err(|e| EventError::source(format!("{host} sent an unexpected answer ({e})")))
}

#[cfg(test)]
mod tests {
    #[test]
    fn link_header() {
        assert_eq!(
            super::next_link("</v2/x/tags/list?last=b&n=2>; rel=\"next\"").as_deref(),
            Some("/v2/x/tags/list?last=b&n=2")
        );
        assert_eq!(super::next_link("<a>; rel=\"prev\""), None);
        assert_eq!(
            super::host_of("https://www.example.com/x?secret=1"),
            "example.com"
        );
    }
}
