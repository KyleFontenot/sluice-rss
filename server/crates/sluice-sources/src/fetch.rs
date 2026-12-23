//! HTTP fetching with conditional GET and a size cap.

use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{CONTENT_TYPE, ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED};
use url::Url;

/// Largest response body accepted, to protect the server from huge or endless responses.
pub const MAX_BODY_BYTES: usize = 10 * 1024 * 1024;
/// Time limit for [`Fetcher::get_small`].
const SMALL_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    #[error("HTTP {0}")]
    Status(u16),
    #[error("network error: {0}")]
    Network(String),
    /// The address is, or leads to, a private or local address (see
    /// `sluice-net`).
    #[error("{}", sluice_net::BLOCKED_MESSAGE)]
    PrivateNetwork,
    #[error("response larger than {} MB", MAX_BODY_BYTES / 1024 / 1024)]
    TooLarge,
    #[error("response larger than {0} bytes")]
    LargerThan(usize),
}

#[derive(Debug)]
pub enum Fetched {
    NotModified,
    Body(Response),
}

#[derive(Debug)]
pub struct Response {
    /// URL after redirects.
    pub url: Url,
    pub content_type: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub body: Vec<u8>,
}

impl Response {
    /// True when the server says it's a web page rather than a feed.
    pub fn looks_like_html(&self) -> bool {
        let declared = self
            .content_type
            .as_deref()
            .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/html"));
        let head =
            String::from_utf8_lossy(&self.body[..self.body.len().min(512)]).to_ascii_lowercase();
        let sniffed = head.trim_start().starts_with("<!doctype html") || head.contains("<html");
        declared || sniffed
    }
}

#[derive(Clone)]
pub struct Fetcher {
    client: reqwest::Client,
}

impl Fetcher {
    /// A fetcher whose client is guarded by `policy` against fetches into
    /// the private network.
    pub fn new(policy: &sluice_net::FetchPolicy) -> Result<Self, FetchError> {
        let client = sluice_net::client_builder(policy, 8)
            .user_agent(sluice_core::USER_AGENT)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| FetchError::Network(e.to_string()))?;
        Ok(Self { client })
    }

    /// Parses and checks a user-supplied URL. A bare host gets `https://`.
    pub fn parse_url(input: &str) -> Result<Url, FetchError> {
        let input = input.trim();
        let with_scheme = if input.contains("://") {
            input.to_owned()
        } else {
            format!("https://{input}")
        };
        let url = Url::parse(&with_scheme)
            .map_err(|e| FetchError::InvalidUrl(format!("{input}: {e}")))?;
        if !matches!(url.scheme(), "http" | "https") || url.host().is_none() {
            return Err(FetchError::InvalidUrl(input.to_owned()));
        }
        Ok(url)
    }

    /// GETs a small resource (an icon, the top of a web page) with a short
    /// timeout and no retry. At most `max` bytes are read: past that,
    /// `truncate` keeps the first `max` bytes, else the fetch fails.
    pub async fn get_small(
        &self,
        url: &str,
        accept: &str,
        max: usize,
        truncate: bool,
    ) -> Result<Response, FetchError> {
        let url = Self::parse_url(url)?;
        let mut response = self
            .client
            .get(url)
            .header(reqwest::header::ACCEPT, accept)
            .timeout(SMALL_TIMEOUT)
            .send()
            .await
            .map_err(network)?;
        if !response.status().is_success() {
            return Err(FetchError::Status(response.status().as_u16()));
        }
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let final_url = response.url().clone();
        let body = read_body(&mut response, max, truncate).await?;
        Ok(Response {
            url: final_url,
            content_type,
            etag: None,
            last_modified: None,
            body,
        })
    }

    /// GETs `url`, sending the validators from the last fetch.
    pub async fn get(
        &self,
        url: &str,
        etag: Option<&str>,
        last_modified: Option<&str>,
    ) -> Result<Fetched, FetchError> {
        let url = Self::parse_url(url)?;
        let mut request = self.client.get(url).header(
            reqwest::header::ACCEPT,
            "application/rss+xml, application/atom+xml, application/feed+json, application/xml;q=0.9, text/xml;q=0.9, text/html;q=0.8, */*;q=0.5",
        );
        if let Some(etag) = etag {
            request = request.header(IF_NONE_MATCH, etag);
        }
        if let Some(lm) = last_modified {
            request = request.header(IF_MODIFIED_SINCE, lm);
        }

        // One quick retry on a temporary server error: some hosts (YouTube's
        // feed endpoint among them) answer 5xx intermittently.
        let retry = request.try_clone();
        let mut response = request.send().await.map_err(network)?;
        if (response.status().is_server_error()
            || response.status() == StatusCode::TOO_MANY_REQUESTS)
            && let Some(retry) = retry
        {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            response = retry.send().await.map_err(network)?;
        }
        let status = response.status();
        if status == StatusCode::NOT_MODIFIED {
            return Ok(Fetched::NotModified);
        }
        if !status.is_success() {
            return Err(FetchError::Status(status.as_u16()));
        }

        let header = |name| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let content_type = header(CONTENT_TYPE);
        let etag = header(ETAG);
        let last_modified = header(LAST_MODIFIED);
        let final_url = response.url().clone();

        let body = read_body(&mut response, MAX_BODY_BYTES, false).await?;

        Ok(Fetched::Body(Response {
            url: final_url,
            content_type,
            etag,
            last_modified,
            body,
        }))
    }
}

/// Reads a response body of at most `max` bytes. Past that, `truncate`
/// keeps the first `max` bytes; otherwise it's an error.
async fn read_body(
    response: &mut reqwest::Response,
    max: usize,
    truncate: bool,
) -> Result<Vec<u8>, FetchError> {
    let too_large = || {
        if max == MAX_BODY_BYTES {
            FetchError::TooLarge
        } else {
            FetchError::LargerThan(max)
        }
    };
    if !truncate && response.content_length().is_some_and(|n| n > max as u64) {
        return Err(too_large());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network)? {
        if body.len() + chunk.len() > max {
            if truncate {
                body.extend_from_slice(&chunk[..max - body.len()]);
                break;
            }
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn network(err: reqwest::Error) -> FetchError {
    if sluice_net::is_refused(&err) {
        FetchError::PrivateNetwork
    } else {
        FetchError::Network(describe(&err))
    }
}

/// reqwest errors hide the useful part in their source chain.
fn describe(err: &reqwest::Error) -> String {
    let mut text = if err.is_timeout() {
        "timed out".to_owned()
    } else if err.is_connect() {
        "could not connect".to_owned()
    } else {
        err.to_string()
    };
    let mut source = std::error::Error::source(err);
    while let Some(s) = source {
        text.push_str(": ");
        text.push_str(&s.to_string());
        source = s.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_parsing() {
        assert_eq!(
            Fetcher::parse_url(" example.com/feed ").unwrap().as_str(),
            "https://example.com/feed"
        );
        assert_eq!(
            Fetcher::parse_url("http://example.com").unwrap().scheme(),
            "http"
        );
        assert!(Fetcher::parse_url("ftp://example.com").is_err());
        assert!(Fetcher::parse_url("not a url at all").is_err());
    }
}
