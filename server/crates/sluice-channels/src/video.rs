//! YouTube videos, without an API key: the id of a link, whether a video is
//! a Short, how long it is and whether it is (or will be) a live stream.
//!
//! - **Shorts.** The channel feed links a Short as `/shorts/<id>` (and a
//!   plain video as `/watch?v=<id>`). The watch page says
//!   `"isShortsEligible":true` for a Short. Failing both, `HEAD
//!   /shorts/<id>` answers 200 for a Short and redirects (303) to
//!   `/watch` for anything else; that request is only made for videos of
//!   three minutes or less (the longest a Short can be).
//! - **Duration.** The watch page's `<meta itemprop="duration"
//!   content="PT4M13S">`, else `"lengthSeconds"` in its
//!   `ytInitialPlayerResponse`.
//! - **Live.** The player response's `liveBroadcastDetails.isLiveNow`, and
//!   `videoDetails.isUpcoming` for a scheduled stream or premiere. A stream
//!   that ended is a plain video with a duration.
//!
//! The watch page is about 1.5 MB; it is read only up to the player
//! response (what's needed sits in its first ~1 MB).

use std::time::Duration;

use reqwest::header::{ACCEPT, COOKIE};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::ChannelError;
use crate::http::ACCEPT_HTML;

/// The longest a Short can be.
pub const SHORT_MAX_SECONDS: u32 = 180;
/// Most of a watch page read.
const PAGE_MAX: usize = 4 * 1024 * 1024;
/// Read this far past `"isShortsEligible"` before stopping.
const PAGE_MARGIN: usize = 4 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);
/// Skips the EU cookie-consent interstitial.
const CONSENT: &str = "SOCS=CAI; CONSENT=YES+";

/// What kind of video an entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoKind {
    Video,
    Short,
    /// Streaming now.
    Live,
    /// A scheduled stream or premiere.
    Upcoming,
}

impl VideoKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Short => "short",
            Self::Live => "live",
            Self::Upcoming => "upcoming",
        }
    }
}

/// What a lookup learned about a video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoInfo {
    pub kind: VideoKind,
    /// `None` for live streams and premieres (and when the page didn't say).
    pub duration_seconds: Option<u32>,
}

/// What the watch page says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WatchPage {
    pub duration_seconds: Option<u32>,
    /// `None` when the page doesn't say.
    pub shorts_eligible: Option<bool>,
    pub live_now: bool,
    pub upcoming: bool,
}

/// The id of a YouTube video link (`watch?v=`, `youtu.be/`, `/shorts/`,
/// `/live/`, `/embed/`), or `None`.
pub fn video_id(url: &str) -> Option<String> {
    let u = Url::parse(url.trim()).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    let host = u.host_str()?.to_ascii_lowercase();
    let host = host
        .strip_prefix("www.")
        .or_else(|| host.strip_prefix("m."))
        .or_else(|| host.strip_prefix("music."))
        .unwrap_or(&host);
    let mut segs = u.path_segments()?.filter(|s| !s.is_empty());
    let id = match host {
        "youtu.be" => segs.next().map(str::to_owned),
        "youtube.com" | "youtube-nocookie.com" => match segs.next() {
            Some("watch") => u
                .query_pairs()
                .find(|(k, _)| k == "v")
                .map(|(_, v)| v.into_owned()),
            Some("shorts" | "live" | "embed" | "v") => segs.next().map(str::to_owned),
            _ => None,
        },
        _ => None,
    }?;
    let valid = (6..=20).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    valid.then_some(id)
}

/// Whether the link is a Short's (`youtube.com/shorts/<id>`).
pub fn is_shorts_url(url: &str) -> bool {
    Url::parse(url.trim()).is_ok_and(|u| {
        u.host_str().is_some_and(|h| h.ends_with("youtube.com")) && u.path().starts_with("/shorts/")
    })
}

/// An ISO 8601 duration as YouTube writes it (`PT1H2M3S`, `PT81M21S`,
/// `P1DT2H`), in seconds.
pub fn parse_iso_duration(s: &str) -> Option<u32> {
    let rest = s.trim().strip_prefix('P')?;
    let mut total: u64 = 0;
    let mut number = String::new();
    let mut in_time = false;
    let mut any = false;
    for c in rest.chars() {
        match c {
            'T' if number.is_empty() => in_time = true,
            '0'..='9' => number.push(c),
            unit => {
                let n: u64 = number.parse().ok()?;
                number.clear();
                let factor = match (in_time, unit) {
                    (false, 'D') => 86_400,
                    (false, 'W') => 604_800,
                    (true, 'H') => 3_600,
                    (true, 'M') => 60,
                    (true, 'S') => 1,
                    _ => return None,
                };
                total += n * factor;
                any = true;
            }
        }
    }
    (any && number.is_empty())
        .then(|| u32::try_from(total).ok())
        .flatten()
}

/// The text right after `key` in `hay`, if `key` occurs.
fn after<'a>(hay: &'a str, key: &str) -> Option<&'a str> {
    hay.find(key).map(|i| &hay[i + key.len()..])
}

/// `"key":true` / `"key":false` in `hay`.
fn json_bool(hay: &str, key: &str) -> Option<bool> {
    let rest = after(hay, &format!("\"{key}\":"))?;
    if rest.starts_with("true") {
        Some(true)
    } else if rest.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

/// Reads a watch page. `None` when it isn't one (the video is private,
/// removed, or the page is a consent wall).
pub fn parse_watch_page(html: &str) -> Option<WatchPage> {
    // The player response is about this video; what follows it
    // (ytInitialData) is about others.
    let start = html.find("ytInitialPlayerResponse")?;
    let player = &html[start..];
    let player = player
        .find("ytInitialData")
        .map_or(player, |end| &player[..end]);
    let details = after(player, "\"videoDetails\":{")?;

    let meta = after(html, "<meta itemprop=\"duration\" content=\"")
        .and_then(|rest| rest.split('"').next())
        .and_then(parse_iso_duration);
    let length = after(details, "\"lengthSeconds\":\"")
        .and_then(|rest| rest.split('"').next())
        .and_then(|n| n.parse::<u32>().ok());
    let duration_seconds = meta.or(length).filter(|&n| n > 0);

    let live_now = after(player, "\"liveBroadcastDetails\":{")
        .and_then(|rest| json_bool(rest.split('}').next().unwrap_or(""), "isLiveNow"))
        .unwrap_or(false)
        || json_bool(details, "isLive") == Some(true);
    let upcoming = json_bool(details, "isUpcoming") == Some(true);
    Some(WatchPage {
        duration_seconds,
        shorts_eligible: json_bool(player, "isShortsEligible"),
        live_now,
        upcoming,
    })
}

/// What a lookup makes of the page; `short` is what's known otherwise (the
/// feed linked the video as a Short, or the HEAD request said so).
pub fn classify(page: &WatchPage, short: bool) -> VideoInfo {
    let kind = if page.upcoming {
        VideoKind::Upcoming
    } else if page.live_now {
        VideoKind::Live
    } else if short || page.shorts_eligible == Some(true) {
        VideoKind::Short
    } else {
        VideoKind::Video
    };
    let duration_seconds = match kind {
        VideoKind::Live | VideoKind::Upcoming => None,
        _ => page.duration_seconds,
    };
    VideoInfo {
        kind,
        duration_seconds,
    }
}

/// Whether the page leaves the Short question open, so that the HEAD
/// request is worth making.
fn needs_shorts_check(page: &WatchPage) -> bool {
    page.shorts_eligible.is_none()
        && !page.live_now
        && !page.upcoming
        && page
            .duration_seconds
            .is_some_and(|d| d <= SHORT_MAX_SECONDS)
}

/// Fetches the start of a watch page (up to the end of the player response).
async fn watch_page(http: &reqwest::Client, id: &str) -> Result<String, ChannelError> {
    let url = format!("https://www.youtube.com/watch?v={id}&hl=en");
    let mut response = http
        .get(&url)
        .header(ACCEPT, ACCEPT_HTML)
        .header(COOKIE, CONSENT)
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|e| ChannelError::Network(format!("{url}: {e}")))?;
    let status = response.status();
    if !status.is_success() {
        return Err(ChannelError::Status {
            status: status.as_u16(),
            url,
        });
    }
    let mut bytes: Vec<u8> = Vec::new();
    let mut stop_at = PAGE_MAX;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| ChannelError::Network(format!("{url}: {e}")))?
    {
        // Look for the marker in the new bytes (and a little before them).
        let from = bytes.len().saturating_sub(32);
        bytes.extend_from_slice(&chunk);
        if stop_at == PAGE_MAX
            && let Some(i) = find(&bytes[from..], b"\"isShortsEligible\"")
        {
            stop_at = from + i + PAGE_MARGIN;
        }
        if bytes.len() >= stop_at || find(&bytes[from..], b"ytInitialData").is_some() {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Whether `/shorts/<id>` stays put (a Short) or redirects to `/watch`.
pub async fn is_short(http: &reqwest::Client, id: &str) -> Result<bool, ChannelError> {
    let url = format!("https://www.youtube.com/shorts/{id}");
    let response = http
        .head(&url)
        .header(COOKIE, CONSENT)
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|e| ChannelError::Network(format!("{url}: {e}")))?;
    // The client follows redirects: where it ended up says it.
    let landed = response.url().path().to_owned();
    if response.status().is_redirection() {
        // A client that doesn't follow redirects: the Location says it.
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        return Ok(location.contains("/shorts/"));
    }
    if !response.status().is_success() {
        return Err(ChannelError::Status {
            status: response.status().as_u16(),
            url,
        });
    }
    Ok(landed.starts_with("/shorts/"))
}

/// Looks a video up. `linked_as_short`: the link was a `/shorts/` one.
/// `Ok(None)` when the page has no video (private, removed).
pub async fn probe(
    http: &reqwest::Client,
    id: &str,
    linked_as_short: bool,
) -> Result<Option<VideoInfo>, ChannelError> {
    let html = watch_page(http, id).await?;
    let Some(page) = parse_watch_page(&html) else {
        return Ok(None);
    };
    let short = linked_as_short || (needs_shorts_check(&page) && is_short(http, id).await?);
    Ok(Some(classify(&page, short)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_from_links() {
        for (url, id) in [
            (
                "https://www.youtube.com/watch?v=hUYP14z7zOQ",
                Some("hUYP14z7zOQ"),
            ),
            (
                "https://youtube.com/watch?feature=x&v=hUYP14z7zOQ&t=3",
                Some("hUYP14z7zOQ"),
            ),
            (
                "https://m.youtube.com/watch?v=hUYP14z7zOQ",
                Some("hUYP14z7zOQ"),
            ),
            ("https://youtu.be/hUYP14z7zOQ?si=abc", Some("hUYP14z7zOQ")),
            (
                "https://www.youtube.com/shorts/_ZUqEla8nko",
                Some("_ZUqEla8nko"),
            ),
            (
                "https://www.youtube.com/live/CkgYbtpew7E?feature=share",
                Some("CkgYbtpew7E"),
            ),
            (
                "https://www.youtube-nocookie.com/embed/hUYP14z7zOQ",
                Some("hUYP14z7zOQ"),
            ),
            ("https://www.youtube.com/@veritasium", None),
            (
                "https://www.youtube.com/channel/UCHnyfMqiRRG1u-2MsSQLbXA",
                None,
            ),
            ("https://www.youtube.com/watch?v=bad id!", None),
            ("https://example.com/watch?v=hUYP14z7zOQ", None),
        ] {
            assert_eq!(video_id(url).as_deref(), id, "{url}");
        }
        assert!(is_shorts_url("https://www.youtube.com/shorts/_ZUqEla8nko"));
        assert!(!is_shorts_url(
            "https://www.youtube.com/watch?v=_ZUqEla8nko"
        ));
        assert!(!is_shorts_url("https://example.com/shorts/x"));
    }

    #[test]
    fn iso_durations() {
        assert_eq!(parse_iso_duration("PT4M13S"), Some(253));
        assert_eq!(parse_iso_duration("PT23M6S"), Some(1386));
        assert_eq!(parse_iso_duration("PT81M21S"), Some(4881));
        assert_eq!(parse_iso_duration("PT1H2M3S"), Some(3723));
        assert_eq!(parse_iso_duration("PT0M54S"), Some(54));
        assert_eq!(parse_iso_duration("P1DT2H"), Some(93_600));
        assert_eq!(parse_iso_duration("PT0S"), Some(0));
        assert_eq!(parse_iso_duration("PT"), None);
        assert_eq!(parse_iso_duration("4:13"), None);
        assert_eq!(parse_iso_duration("PT4X"), None);
    }

    /// The parts of a watch page that matter, as YouTube serves them
    /// (trimmed from real pages, December 2026).
    fn page(meta: &str, details: &str, extra: &str) -> String {
        format!(
            r#"<html><head><meta itemprop="name" content="A video">{meta}</head><body>
<script>var ytInitialPlayerResponse = {{"responseContext":{{}},"playabilityStatus":{{"status":"OK"}},
"videoDetails":{{"videoId":"abc","title":"A video",{details}"channelId":"UCx","isOwnerViewing":false,
"shortDescription":"Links: https://example.com","isLiveContent":false}},"microformat":{{"playerMicroformatRenderer":{{
{extra}"lengthSeconds":"999"}}}}}};</script>
<script>var ytInitialData = {{"contents":{{"isUpcoming":true,"isLiveNow":true,"lengthSeconds":"5"}}}};</script>
</body></html>"#
        )
    }

    #[test]
    fn plain_video() {
        let html = page(
            r#"<meta itemprop="duration" content="PT23M6S">"#,
            r#""lengthSeconds":"1386","#,
            r#""isShortsEligible":false,"#,
        );
        let p = parse_watch_page(&html).unwrap();
        assert_eq!(
            p,
            WatchPage {
                duration_seconds: Some(1386),
                shorts_eligible: Some(false),
                live_now: false,
                upcoming: false
            }
        );
        assert_eq!(
            classify(&p, false),
            VideoInfo {
                kind: VideoKind::Video,
                duration_seconds: Some(1386)
            }
        );
        assert!(!needs_shorts_check(&p));
    }

    #[test]
    fn short_from_page_or_link() {
        let html = page(
            r#"<meta itemprop="duration" content="PT0M54S">"#,
            r#""lengthSeconds":"54","#,
            r#""isShortsEligible":true,"#,
        );
        let p = parse_watch_page(&html).unwrap();
        assert_eq!(classify(&p, false).kind, VideoKind::Short);
        assert_eq!(classify(&p, false).duration_seconds, Some(54));

        // A page that doesn't say: the link (or the HEAD request) decides.
        let html = page("", r#""lengthSeconds":"40","#, "");
        let p = parse_watch_page(&html).unwrap();
        assert_eq!(p.duration_seconds, Some(40));
        assert_eq!(p.shorts_eligible, None);
        assert!(needs_shorts_check(&p));
        assert_eq!(classify(&p, false).kind, VideoKind::Video);
        assert_eq!(classify(&p, true).kind, VideoKind::Short);
    }

    #[test]
    fn streams_and_premieres() {
        // Streaming now: no duration yet.
        let html = page(
            r#"<meta itemprop="duration" content="PT0S">"#,
            r#""lengthSeconds":"0","isLive":true,"#,
            r#""liveBroadcastDetails":{"isLiveNow":true,"startTimestamp":"2026-12-22T15:00:00+00:00"},"isShortsEligible":false,"#,
        );
        let p = parse_watch_page(&html).unwrap();
        assert!(p.live_now);
        assert_eq!(
            classify(&p, false),
            VideoInfo {
                kind: VideoKind::Live,
                duration_seconds: None
            }
        );

        // Scheduled.
        let html = page(
            "",
            r#""lengthSeconds":"0","isUpcoming":true,"#,
            r#""liveBroadcastDetails":{"isLiveNow":false,"startTimestamp":"2026-12-24T15:00:00+00:00"},"#,
        );
        let p = parse_watch_page(&html).unwrap();
        assert_eq!(classify(&p, false).kind, VideoKind::Upcoming);

        // A stream that ended is a video with a length.
        let html = page(
            r#"<meta itemprop="duration" content="PT81M21S">"#,
            r#""lengthSeconds":"4881","#,
            r#""liveBroadcastDetails":{"isLiveNow":false,"startTimestamp":"2026-12-21T15:29:18+00:00","endTimestamp":"2026-12-21T16:50:37+00:00"},"isShortsEligible":false,"#,
        );
        let p = parse_watch_page(&html).unwrap();
        assert_eq!(
            classify(&p, false),
            VideoInfo {
                kind: VideoKind::Video,
                duration_seconds: Some(4881)
            }
        );
    }

    #[test]
    fn not_a_watch_page() {
        assert_eq!(
            parse_watch_page("<html><body>Before you continue to YouTube</body></html>"),
            None
        );
        assert_eq!(
            parse_watch_page(
                r#"<script>var ytInitialPlayerResponse = {"playabilityStatus":{"status":"ERROR"}};</script>"#
            ),
            None
        );
    }
}
