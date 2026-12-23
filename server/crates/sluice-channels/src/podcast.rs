//! Podcasts: an RSS feed of episodes, found by search (iTunes), by an
//! Apple Podcasts or Spotify show address, or by its feed URL.
//!
//! - Apple Podcasts (`podcasts.apple.com/…/id{n}`): `itunes.apple.com/lookup?id={n}`
//!   gives the feed URL.
//! - Spotify (`open.spotify.com/show/{id}`): Spotify publishes no feeds.
//!   The show page's `og:title` (and the publisher in `og:description`) is
//!   searched for on iTunes, and the show whose name matches is taken; a
//!   Spotify exclusive can't be followed.
//! - Podcast Index needs an API key and is not used.
//!
//! Episodes are read with feed-rs (`itunes:duration`, `itunes:image`,
//! `itunes:episode`/`season`, `podcast:transcript`) plus the raw item for
//! `podcast:chapters`. Only the newest 100 episodes are kept per poll.
//! Each post carries `extra = {"type": "podcast", "duration", "episode",
//! "season", "image", "chapters_url", "transcript_url", "audio_url",
//! "audio_type", "audio_size"}`; the episode's show notes are its content.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use crate::http::{self, ACCEPT_FEED, Got, enc, html_to_text};
use crate::{
    ChannelConfig, ChannelError, ChannelSpec, FetchOutcome, FetchState, FetchedPost, feed, xmlbits,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PodcastConfig {
    /// The feed's address; empty until resolved from `apple_id` or `spotify_id`.
    #[serde(default)]
    pub url: String,
    /// The Apple Podcasts id, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apple_id: Option<String>,
    /// The Spotify show id it was added from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spotify_id: Option<String>,
}

/// Episodes kept per poll, newest first.
const MAX_EPISODES: usize = 100;

pub(crate) fn lookup_url(apple_id: &str) -> String {
    format!(
        "https://itunes.apple.com/lookup?id={}&entity=podcast",
        enc(apple_id)
    )
}

/// The feed URL and show name in an iTunes lookup or search answer whose
/// name matches `name` (any, for a lookup).
pub fn itunes_feed(json: &[u8], name: Option<&str>) -> Option<(String, String, Option<String>)> {
    let doc: Value = serde_json::from_slice(json).ok()?;
    let norm = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let want = name.map(norm);
    doc.get("results")?.as_array()?.iter().find_map(|r| {
        let feed = r.get("feedUrl")?.as_str()?.to_owned();
        let title = r.get("collectionName")?.as_str()?.to_owned();
        if want.as_ref().is_some_and(|w| &norm(&title) != w) {
            return None;
        }
        let art = r
            .get("artworkUrl600")
            .or(r.get("artworkUrl100"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        Some((feed, title, art))
    })
}

/// The show name and publisher on a Spotify show page.
pub fn spotify_show(html: &str) -> Option<(String, Option<String>)> {
    let meta = |prop: &str| -> Option<String> {
        let key = format!("property=\"{prop}\" content=\"");
        let at = html.find(&key)? + key.len();
        let end = html[at..].find('"')? + at;
        Some(xmlbits::decode(&html[at..end]))
    };
    let title = meta("og:title")?.trim().to_owned();
    // "Podcast · NPR · …"
    let publisher = meta("og:description").and_then(|d| {
        let mut parts = d.split(" · ");
        (parts.next()? == "Podcast").then(|| parts.next().map(str::to_owned))?
    });
    (!title.is_empty()).then_some((title, publisher))
}

async fn feed_of(
    http: &reqwest::Client,
    c: &PodcastConfig,
) -> Result<(String, Option<String>), ChannelError> {
    if !c.url.trim().is_empty() {
        return Ok((c.url.trim().to_owned(), c.apple_id.clone()));
    }
    if let Some(id) = &c.apple_id {
        let body = http::get_body(http, &lookup_url(id), http::ACCEPT_JSON).await?;
        let (feed, _, _) = itunes_feed(&body.bytes, None).ok_or_else(|| {
            ChannelError::NotFound(format!("no podcast feed for Apple Podcasts id {id}"))
        })?;
        return Ok((feed, Some(id.clone())));
    }
    if let Some(id) = &c.spotify_id {
        let page = format!("https://open.spotify.com/show/{id}");
        let body = http::get_body(http, &page, http::ACCEPT_HTML).await?;
        let (title, publisher) = spotify_show(&body.text())
            .ok_or_else(|| ChannelError::NotFound(format!("no Spotify show {id}")))?;
        let term = match &publisher {
            Some(p) => format!("{title} {p}"),
            None => title.clone(),
        };
        let search = format!(
            "https://itunes.apple.com/search?media=podcast&entity=podcast&limit=10&term={}",
            enc(&term)
        );
        let mut found = http::get_body(http, &search, http::ACCEPT_JSON)
            .await
            .ok()
            .and_then(|b| itunes_feed(&b.bytes, Some(&title)));
        if found.is_none() && publisher.is_some() {
            let search = format!(
                "https://itunes.apple.com/search?media=podcast&entity=podcast&limit=10&term={}",
                enc(&title)
            );
            found = http::get_body(http, &search, http::ACCEPT_JSON)
                .await
                .ok()
                .and_then(|b| itunes_feed(&b.bytes, Some(&title)));
        }
        let (feed, _, _) = found.ok_or_else(|| {
            ChannelError::NotFound(format!(
                "Spotify doesn't publish feeds, and no podcast named “{title}” is listed elsewhere (it may be a Spotify exclusive)"
            ))
        })?;
        return Ok((feed, None));
    }
    Err(ChannelError::InvalidConfig(
        "a podcast needs a feed address".into(),
    ))
}

pub(crate) async fn resolve(
    http: &reqwest::Client,
    c: &PodcastConfig,
) -> Result<ChannelSpec, ChannelError> {
    let (url, apple_id) = feed_of(http, c).await?;
    let body = http::get_body(http, &url, ACCEPT_FEED).await?;
    if body.looks_like_html() {
        return Err(ChannelError::Parse(format!(
            "{url} is a web page, not a podcast feed"
        )));
    }
    let parsed = feed::parse(&body.bytes, &body.url, feed::Flavor::Plain)?;
    let has_audio = parsed.posts.iter().any(|p| {
        p.enclosures
            .iter()
            .any(|e| is_audio(e.mime_type.as_deref(), &e.url))
    });
    if !has_audio && !parsed.posts.is_empty() {
        return Err(ChannelError::Parse(format!("{url} has no audio episodes")));
    }
    Ok(ChannelSpec {
        fetch_url: Some(url.clone()),
        title: parsed.title,
        site_url: parsed.site_url,
        icon_url: parsed.icon_url,
        config: ChannelConfig::Podcast(PodcastConfig {
            url,
            apple_id,
            spotify_id: c.spotify_id.clone(),
        }),
    })
}

/// Whether a feed is a podcast: Apple's `itunes` namespace and an audio
/// episode, or audio in most of its items.
pub(crate) fn is_podcast_feed(bytes: &[u8], posts: &[FetchedPost]) -> bool {
    let audio = posts
        .iter()
        .filter(|p| {
            p.enclosures
                .iter()
                .any(|e| is_audio_only(e.mime_type.as_deref(), &e.url))
        })
        .count();
    if audio == 0 {
        return false;
    }
    let head = &bytes[..bytes.len().min(4096)];
    let itunes = String::from_utf8_lossy(head).contains("xmlns:itunes");
    itunes || audio * 2 > posts.len()
}

/// Audio, not video (a video feed with enclosures stays a feed).
fn is_audio_only(mime: Option<&str>, url: &str) -> bool {
    match mime {
        Some(m) if m.starts_with("audio/") => true,
        Some(m) if m.starts_with("video/") => false,
        _ => {
            let path = url.split('?').next().unwrap_or(url).to_ascii_lowercase();
            [".mp3", ".m4a", ".aac", ".ogg", ".opus", ".wav", ".flac"]
                .iter()
                .any(|ext| path.ends_with(ext))
        }
    }
}

fn is_audio(mime: Option<&str>, url: &str) -> bool {
    match mime {
        Some(m) if m.starts_with("audio/") => true,
        Some(m) if m.starts_with("video/") => true,
        _ => {
            let path = url.split('?').next().unwrap_or(url).to_ascii_lowercase();
            [
                ".mp3", ".m4a", ".aac", ".ogg", ".opus", ".mp4", ".wav", ".flac",
            ]
            .iter()
            .any(|ext| path.ends_with(ext))
        }
    }
}

/// Parses a podcast feed into episodes with their `extra`.
pub fn parse(bytes: &[u8], base: &Url) -> Result<(Option<String>, Vec<FetchedPost>), ChannelError> {
    let model = feed_rs::parser::Builder::new()
        .base_uri(Some(base.as_str()))
        .sanitize_content(false)
        .build()
        .parse(bytes)
        .map_err(|e| ChannelError::Parse(format!("not a feed: {e}")))?;
    let show_image = model
        .logo
        .as_ref()
        .or(model.icon.as_ref())
        .map(|i| i.uri.clone());
    // Episodes without their own author are by the show's.
    let show_author = model
        .authors
        .first()
        .and_then(|a| a.name.as_deref())
        .map(|n| n.trim().to_owned())
        .filter(|n| !n.is_empty());
    // What feed-rs reads into media objects, per entry.
    struct Media {
        duration: Option<u64>,
        image: Option<String>,
        episode: Option<f64>,
        season: Option<u64>,
        transcript: Option<String>,
    }
    let media: Vec<Media> = model
        .entries
        .iter()
        .map(|e| Media {
            duration: e.media.iter().find_map(|m| m.duration).map(|d| d.as_secs()),
            image: e
                .media
                .iter()
                .flat_map(|m| m.thumbnails.iter())
                .map(|t| t.image.uri.clone())
                .next(),
            episode: e
                .media
                .iter()
                .find_map(|m| m.episode.as_ref())
                .map(|ep| f64::from(ep.number)),
            season: e
                .media
                .iter()
                .find_map(|m| m.season.as_ref())
                .map(|se| u64::from(se.number)),
            transcript: e
                .media
                .iter()
                .flat_map(|m| m.transcripts.iter())
                .map(|t| t.url.to_string())
                .next(),
        })
        .collect();
    let parsed = feed::parse(bytes, base, feed::Flavor::Plain)?;
    let xml = String::from_utf8_lossy(bytes);
    let raw = xmlbits::items(&xml);
    let mut posts: Vec<FetchedPost> = parsed
        .posts
        .into_iter()
        .zip(media)
        .enumerate()
        .filter_map(|(i, (mut post, m))| {
            let audio = post
                .enclosures
                .iter()
                .find(|e| is_audio(e.mime_type.as_deref(), &e.url))?
                .clone();
            let item = raw.get(i).copied().unwrap_or("");
            let chapters = xmlbits::attr(item, "podcast:chapters", "url");
            // Feeds without a page per episode link the audio.
            if post.url.is_empty() {
                post.url = audio.url.clone();
            }
            let image = m.image.or_else(|| show_image.clone());
            if post.image.is_none() {
                post.image = image.clone();
            }
            if post.author.is_none() {
                post.author = show_author.clone();
            }
            if post
                .content_html
                .as_deref()
                .is_none_or(|h| html_to_text(h).is_empty())
            {
                post.content_html =
                    xmlbits::text(item, "itunes:summary").map(|s| crate::http::text_to_html(&s));
            }
            post.extra = Some(json!({
                "type": "podcast",
                "duration": m.duration.filter(|d| *d > 0),
                "episode": m.episode,
                "season": m.season,
                "image": image,
                "chapters_url": chapters,
                "transcript_url": m.transcript,
                "audio_url": audio.url,
                "audio_type": audio.mime_type,
                "audio_size": audio.size.filter(|s| *s > 0),
            }));
            Some(post)
        })
        .collect();
    posts.sort_by_key(|p| std::cmp::Reverse(p.published));
    posts.truncate(MAX_EPISODES);
    Ok((parsed.title, posts))
}

pub(crate) async fn fetch(
    http: &reqwest::Client,
    c: &PodcastConfig,
    state: &FetchState,
) -> Result<FetchOutcome, ChannelError> {
    let (url, _) = feed_of(http, c).await?;
    let body = match http::get(http, &url, ACCEPT_FEED, Some(state)).await? {
        Got::NotModified => return Ok(FetchOutcome::not_modified(state)),
        Got::Body(b) => b,
    };
    let (title, posts) = parse(&body.bytes, &body.url)?;
    let mut out = FetchOutcome::posts(posts, body.state(state));
    out.title = title;
    Ok(out)
}

/// One chapter of a Podcasting 2.0 chapters file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Chapter {
    /// Seconds from the start.
    pub start: f64,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Parses a JSON chapters file (`{"chapters": [{"startTime", "title", "img", "url", "toc"}]}`);
/// chapters marked `toc: false` (silent markers) are left out.
pub fn parse_chapters(json: &[u8]) -> Result<Vec<Chapter>, ChannelError> {
    let doc: Value =
        serde_json::from_slice(json).map_err(|e| ChannelError::Parse(e.to_string()))?;
    let list = doc
        .get("chapters")
        .and_then(Value::as_array)
        .ok_or_else(|| ChannelError::Parse("no chapters".into()))?;
    let mut out: Vec<Chapter> = list
        .iter()
        .filter(|c| c.get("toc").and_then(Value::as_bool) != Some(false))
        .filter_map(|c| {
            let start = c.get("startTime").and_then(Value::as_f64)?;
            let s = |k: &str| {
                c.get(k)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned)
            };
            Some(Chapter {
                start,
                title: s("title").unwrap_or_default(),
                image: s("img").filter(|u| u.starts_with("https://")),
                url: s("url").filter(|u| u.starts_with("http")),
            })
        })
        .collect();
    out.sort_by(|a, b| a.start.total_cmp(&b.start));
    Ok(out)
}

/// Fetches and parses an episode's chapters file.
pub async fn fetch_chapters(
    http: &reqwest::Client,
    url: &str,
) -> Result<Vec<Chapter>, ChannelError> {
    let body = http::get_body(http, url, http::ACCEPT_JSON).await?;
    parse_chapters(&body.bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn podcast_feeds_are_told_from_others() {
        let base = Url::parse("https://example.com/feed").unwrap();
        let pc20 = include_bytes!("../tests/fixtures/podcast_pc20.xml");
        let posts = feed::parse(pc20, &base, feed::Flavor::Plain).unwrap().posts;
        assert!(is_podcast_feed(pc20, &posts));
        // Letterboxd's feed has no enclosures: not a podcast.
        let lb = include_bytes!("../tests/fixtures/letterboxd_rss.xml");
        let posts = feed::parse(lb, &base, feed::Flavor::Plain).unwrap().posts;
        assert!(!is_podcast_feed(lb, &posts));
        // A video feed with enclosures stays a feed.
        let video = br#"<rss version="2.0"><channel><title>V</title><item><title>a</title><link>https://e.com/a</link><enclosure url="https://e.com/a.mp4" type="video/mp4" length="1"/></item></channel></rss>"#;
        let posts = feed::parse(video, &base, feed::Flavor::Plain)
            .unwrap()
            .posts;
        assert!(!is_podcast_feed(video, &posts));
    }

    #[test]
    fn chapters() {
        let json = br#"{"version":"1.2.0","chapters":[{"startTime":60.5,"title":"Two","img":"https://x/i.jpg"},{"startTime":0,"title":"Intro"},{"startTime":30,"title":"","toc":false}]}"#;
        let c = parse_chapters(json).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].title, "Intro");
        assert_eq!(c[1].start, 60.5);
        assert_eq!(c[1].image.as_deref(), Some("https://x/i.jpg"));
    }
}
