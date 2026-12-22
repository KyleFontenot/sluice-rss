//! HTTP helpers shared by every kind.

use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{
    ACCEPT, CONTENT_TYPE, COOKIE, ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED,
};
use serde::de::DeserializeOwned;
use url::Url;

use crate::{ChannelError, FetchState};

/// User-Agent for [`default_client`]. Reddit, Mastodon and others ask for a
/// descriptive one; generic library agents are throttled or refused.
pub const USER_AGENT: &str = concat!(
    "Sluice/",
    env!("CARGO_PKG_VERSION"),
    " (self-hosted feed reader; channel fetcher)"
);

/// Largest body read from any response.
pub(crate) const MAX_BODY: usize = 8 * 1024 * 1024;

pub(crate) const ACCEPT_FEED: &str = "application/rss+xml, application/atom+xml, application/feed+json, application/xml;q=0.9, text/xml;q=0.9, text/html;q=0.8, */*;q=0.5";
pub(crate) const ACCEPT_HTML: &str = "text/html,application/xhtml+xml;q=0.9,*/*;q=0.5";
pub(crate) const ACCEPT_JSON: &str = "application/json";

/// A client with [`USER_AGENT`], sensible timeouts and a redirect limit.
pub fn default_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::limited(8))
        .build()
        .expect("reqwest client builds")
}

pub(crate) enum Got {
    NotModified,
    Body(Body),
}

pub(crate) struct Body {
    /// URL after redirects.
    pub url: Url,
    pub content_type: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub bytes: Vec<u8>,
}

impl Body {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }

    pub fn looks_like_html(&self) -> bool {
        let declared = self.content_type.as_deref().is_some_and(|ct| {
            let ct = ct.to_ascii_lowercase();
            ct.contains("text/html") || ct.contains("xhtml")
        });
        let head =
            String::from_utf8_lossy(&self.bytes[..self.bytes.len().min(1024)]).to_ascii_lowercase();
        let sniffed = head.trim_start().starts_with("<!doctype html") || head.contains("<html");
        // An XML feed declared as text/html still starts with <?xml or <rss.
        let feedish = head.contains("<rss") || head.contains("<feed") || head.contains("<rdf:rdf");
        (declared || sniffed) && !feedish
    }

    /// Validators to store for the next conditional GET.
    pub fn state(&self, base: &FetchState) -> FetchState {
        FetchState {
            etag: self.etag.clone(),
            last_modified: self.last_modified.clone(),
            seen: base.seen.clone(),
        }
    }
}

pub(crate) fn parse_url(input: &str) -> Result<Url, ChannelError> {
    let url =
        Url::parse(input.trim()).map_err(|e| ChannelError::InvalidUrl(format!("{input}: {e}")))?;
    if !matches!(url.scheme(), "http" | "https") || url.host().is_none() {
        return Err(ChannelError::InvalidUrl(input.to_owned()));
    }
    Ok(url)
}

/// GETs `url`. With `state`, sends its validators and may return
/// [`Got::NotModified`]. One retry after a short pause on 5xx/429.
pub(crate) async fn get(
    http: &reqwest::Client,
    url: &str,
    accept: &str,
    state: Option<&FetchState>,
) -> Result<Got, ChannelError> {
    get_with(http, url, accept, state, true).await
}

/// [`get`], choosing whether to retry once on 5xx/429.
pub(crate) async fn get_with(
    http: &reqwest::Client,
    url: &str,
    accept: &str,
    state: Option<&FetchState>,
    retry_once: bool,
) -> Result<Got, ChannelError> {
    let parsed = parse_url(url)?;
    let mut request = http.get(parsed.clone()).header(ACCEPT, accept);
    if parsed
        .host_str()
        .is_some_and(|h| h.ends_with("youtube.com"))
    {
        // Skips the EU cookie-consent interstitial.
        request = request.header(COOKIE, "SOCS=CAI; CONSENT=YES+");
    }
    if let Some(state) = state {
        if let Some(etag) = &state.etag {
            request = request.header(IF_NONE_MATCH, etag);
        }
        if let Some(lm) = &state.last_modified {
            request = request.header(IF_MODIFIED_SINCE, lm);
        }
    }
    let retry = if retry_once {
        request.try_clone()
    } else {
        None
    };
    let mut response = request.send().await.map_err(network)?;
    if (response.status().is_server_error() || response.status() == StatusCode::TOO_MANY_REQUESTS)
        && let Some(retry) = retry
    {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        response = retry.send().await.map_err(network)?;
    }
    let status = response.status();
    if status == StatusCode::NOT_MODIFIED {
        return Ok(Got::NotModified);
    }
    let final_url = response.url().clone();
    if !status.is_success() {
        return Err(ChannelError::Status {
            status: status.as_u16(),
            url: final_url.to_string(),
        });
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
    if response
        .content_length()
        .is_some_and(|n| n > MAX_BODY as u64)
    {
        return Err(ChannelError::Network(format!("{url}: response too large")));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network)? {
        if bytes.len() + chunk.len() > MAX_BODY {
            return Err(ChannelError::Network(format!("{url}: response too large")));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Got::Body(Body {
        url: final_url,
        content_type,
        etag,
        last_modified,
        bytes,
    }))
}

/// GETs `url` unconditionally and returns the body.
pub(crate) async fn get_body(
    http: &reqwest::Client,
    url: &str,
    accept: &str,
) -> Result<Body, ChannelError> {
    match get(http, url, accept, None).await? {
        Got::Body(b) => Ok(b),
        Got::NotModified => Err(ChannelError::Status {
            status: 304,
            url: url.to_owned(),
        }),
    }
}

/// GETs and decodes a JSON document.
pub(crate) async fn get_json<T: DeserializeOwned>(
    http: &reqwest::Client,
    url: &str,
) -> Result<T, ChannelError> {
    let body = get_body(http, url, ACCEPT_JSON).await?;
    if body.looks_like_html() {
        // Reddit's block page and login walls answer 200 with HTML sometimes.
        return Err(ChannelError::Blocked(format!(
            "{} answered with a web page instead of JSON",
            body.url.host_str().unwrap_or("server")
        )));
    }
    serde_json::from_slice(&body.bytes).map_err(|e| ChannelError::Parse(format!("{url}: {e}")))
}

fn network(err: reqwest::Error) -> ChannelError {
    let mut text = if err.is_timeout() {
        "timed out".to_owned()
    } else if err.is_connect() {
        "could not connect".to_owned()
    } else {
        err.to_string()
    };
    let mut source = std::error::Error::source(&err);
    while let Some(s) = source {
        text.push_str(": ");
        text.push_str(&s.to_string());
        source = s.source();
    }
    ChannelError::Network(text)
}

/// Percent-encodes one query value.
pub(crate) fn enc(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

/// Escapes text for inclusion in HTML.
pub(crate) fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// Plain text as HTML paragraphs.
pub(crate) fn text_to_html(text: &str) -> String {
    text.split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| format!("<p>{}</p>", escape_html(p).replace('\n', "<br>")))
        .collect()
}

/// A short title from free text: the first line, cut at ~`max` chars on a
/// word boundary.
pub(crate) fn title_from_text(text: &str, max: usize) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    if line.chars().count() <= max {
        return Some(line.to_owned());
    }
    let cut: String = line.chars().take(max).collect();
    let cut = match cut.rfind(' ') {
        Some(i) if i > max / 2 => &cut[..i],
        _ => &cut,
    };
    Some(format!("{}…", cut.trim_end()))
}

/// Text content of an HTML fragment, whitespace collapsed.
pub(crate) fn html_to_text(html: &str) -> String {
    let frag = scraper::Html::parse_fragment(html);
    let mut out = String::new();
    for t in frag.root_element().text() {
        out.push_str(t);
        out.push(' ');
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_from_text() {
        assert_eq!(
            title_from_text("\n  hello world \nmore", 80).unwrap(),
            "hello world"
        );
        assert_eq!(
            title_from_text("one two three four five six", 12).unwrap(),
            "one two…"
        );
        assert_eq!(title_from_text("   ", 10), None);
    }

    #[test]
    fn html_text() {
        assert_eq!(html_to_text("<p>a <b>b</b></p><p>c</p>"), "a b c");
        assert_eq!(text_to_html("a<b\n\nc"), "<p>a&lt;b</p><p>c</p>");
    }
}
