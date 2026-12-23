//! HTTP for card sources: one client with Sluice's user agent, short
//! timeouts, and a minimum gap between requests to each host so that many
//! card channels refreshing together stay well inside each source's limits.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use serde::de::DeserializeOwned;
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::CardError;

/// Identifies Sluice to data sources (api.weather.gov requires a user
/// agent). It names the software only: nothing about the user or server.
pub const USER_AGENT: &str = concat!(
    "Sluice/",
    env!("CARGO_PKG_VERSION"),
    " (self-hosted feed reader; dashboard cards)"
);

/// Largest response read (the NOAA station list is about 2 MB).
const MAX_BODY: usize = 8 * 1024 * 1024;

/// A shared client with the fetch policy from the environment
/// (`SLUICE_ALLOW_PRIVATE_FETCH`, `SLUICE_FETCH_ALLOWLIST`; strict when
/// unset or invalid). The server uses [`client_for`] with its own policy.
pub fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| client_for(&sluice_net::FetchPolicy::from_env().unwrap_or_default()))
}

/// A client for card sources, guarded by `policy` against fetches into the
/// private network (a calendar address is the user's to choose).
pub fn client_for(policy: &sluice_net::FetchPolicy) -> reqwest::Client {
    sluice_net::client_builder(policy, 5)
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .build()
        .expect("reqwest client builds")
}

/// Minimum time between two requests to a host.
fn gap(host: &str) -> Duration {
    match host {
        // Keyless public API: about 5-15 calls a minute.
        "api.coingecko.com" => Duration::from_secs(7),
        // Free key: 30 a minute.
        "www.thesportsdb.com" => Duration::from_millis(2500),
        "www.alphavantage.co" => Duration::from_secs(2),
        // Free tier: 60 a minute.
        "finnhub.io" => Duration::from_millis(1100),
        _ => Duration::from_millis(250),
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
pub(crate) fn host_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| "the source".to_owned())
}

/// GETs `url` and returns the body. Errors name the host only.
pub(crate) async fn get_text(
    http: &reqwest::Client,
    url: &str,
    accept: &str,
) -> Result<String, CardError> {
    let host = host_of(url);
    wait_turn(&host).await;
    let response = http
        .get(url)
        .header(reqwest::header::ACCEPT, accept)
        .send()
        .await
        .map_err(|e| {
            if sluice_net::is_refused(&e) {
                return CardError::invalid(sluice_net::BLOCKED_MESSAGE);
            }
            let e = e.without_url();
            let why = if e.is_timeout() {
                "timed out".to_owned()
            } else if e.is_connect() {
                "could not connect".to_owned()
            } else {
                "request failed".to_owned()
            };
            CardError::source(format!("{host}: {why}"))
        })?;
    let status = response.status();
    if status.as_u16() == 429 {
        return Err(CardError::RateLimited(host));
    }
    if status.as_u16() == 404 {
        return Err(CardError::NotFound(format!(
            "{host} has nothing at that address (404)"
        )));
    }
    if !status.is_success() {
        return Err(CardError::source(format!("{host} answered {status}")));
    }
    if response
        .content_length()
        .is_some_and(|n| n as usize > MAX_BODY)
    {
        return Err(CardError::source(format!("{host} sent too much")));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|_| CardError::source(format!("{host}: the answer was cut off")))?;
    if bytes.len() > MAX_BODY {
        return Err(CardError::source(format!("{host} sent too much")));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// [`get_text`] parsed as JSON.
pub(crate) async fn get_json<T: DeserializeOwned>(
    http: &reqwest::Client,
    url: &str,
) -> Result<T, CardError> {
    let body = get_text(http, url, "application/json").await?;
    parse_json(&body, &host_of(url))
}

pub(crate) fn parse_json<T: DeserializeOwned>(body: &str, host: &str) -> Result<T, CardError> {
    serde_json::from_str(body)
        .map_err(|e| CardError::source(format!("{host} sent an unexpected answer ({e})")))
}
