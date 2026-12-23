//! NASA's Astronomy Picture of the Day.
//!
//! Read from `api.nasa.gov/planetary/apod` (the last week, `thumbs=true`)
//! with the user's api.nasa.gov key, or `DEMO_KEY` (30 requests an hour and
//! 50 a day per server address; one poll is one request). When the API
//! fails or is slow (it answered 503 for days in December 2026, after APOD
//! moved to science.nasa.gov), the official keyless feed
//! `science.nasa.gov/feed/apod-basic/` is read instead; it carries the same
//! fields (`apod:hdurl`, `apod:credit`, `apod:explanation`, `apod:alt`) and
//! the classic page with a video's embed.
//!
//! Every post carries `extra = {"type": "apod", "date", "media_type":
//! "image"|"video"|"other", "image", "hd_image", "video_url", "video_id"
//! (YouTube), "credit", "alt", "source": "api"|"feed"}`.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::http::{self, escape_html, html_to_text};
use crate::{
    ChannelConfig, ChannelError, ChannelSpec, FetchOutcome, FetchState, FetchedPost, xmlbits,
};

/// APOD has nothing to configure; the key is a per-user integration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApodConfig {}

pub const DEMO_KEY: &str = "DEMO_KEY";
const API: &str = "https://api.nasa.gov/planetary/apod";
pub const FEED: &str = "https://science.nasa.gov/feed/apod-basic/";
const SITE: &str = "https://science.nasa.gov/apod/";
/// How long the API gets before the feed is read instead.
const API_TIMEOUT: Duration = Duration::from_secs(12);

pub(crate) fn api_url(key: &str, today: chrono::NaiveDate) -> String {
    let start = today - chrono::Duration::days(6);
    format!(
        "{API}?api_key={}&start_date={}&thumbs=true",
        http::enc(key),
        start.format("%Y-%m-%d")
    )
}

pub(crate) fn resolve(c: &ApodConfig) -> ChannelSpec {
    ChannelSpec {
        fetch_url: Some(FEED.into()),
        title: Some("Astronomy Picture of the Day".into()),
        site_url: Some(SITE.into()),
        icon_url: Some("https://apod.nasa.gov/favicon.ico".into()),
        config: ChannelConfig::Apod(c.clone()),
    }
}

/// The YouTube id in an embed or watch address.
fn youtube_id(url: &str) -> Option<String> {
    if let Some(rest) = url.strip_prefix("//") {
        return crate::video::video_id(&format!("https://{rest}"));
    }
    crate::video::video_id(url)
}

/// A displayable size of a science.nasa.gov image (the originals can be
/// tens of megabytes).
fn display_image(url: &str) -> String {
    let resized = url.replacen(
        "assets.science.nasa.gov/content/dam/",
        "assets.science.nasa.gov/dynamicimage/assets/",
        1,
    );
    if resized.contains("/dynamicimage/") && !resized.contains('?') {
        format!("{resized}?w=1200&fit=clip")
    } else {
        resized
    }
}

#[allow(clippy::too_many_arguments)] // one call per source, each naming every part
fn post_of(
    date: &str,
    title: &str,
    page: &str,
    explanation_html: &str,
    media: Media,
    credit: Option<String>,
    alt: Option<String>,
    source: &str,
) -> FetchedPost {
    let mut post = FetchedPost::new(format!("apod:{date}"), page);
    post.title = Some(title.trim().to_owned());
    post.published = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(12, 0, 0))
        .map(|d| d.and_utc());
    let credit_text = credit
        .as_deref()
        .map(html_to_text)
        .filter(|c| !c.is_empty());
    post.author = credit_text.clone();
    let mut html = String::new();
    match (&media.kind[..], &media.video_url, &media.image) {
        ("video", Some(v), thumb) => {
            if let Some(t) = thumb {
                html.push_str(&format!(
                    r#"<p><a href="{}"><img src="{}" alt="{}"></a></p>"#,
                    escape_html(v),
                    escape_html(t),
                    escape_html(alt.as_deref().unwrap_or(title))
                ));
            }
            html.push_str(&format!(
                r#"<p><a href="{}">Watch the video</a></p>"#,
                escape_html(v)
            ));
        }
        (_, _, Some(img)) => html.push_str(&format!(
            r#"<p><img src="{}" alt="{}"></p>"#,
            escape_html(img),
            escape_html(alt.as_deref().unwrap_or(title))
        )),
        _ => {}
    }
    html.push_str(explanation_html);
    if let Some(c) = &credit {
        html.push_str(&format!("<p><small>Credit: {c}</small></p>"));
    }
    post.content_html = Some(html);
    post.image = media.image.clone();
    post.extra = Some(json!({
        "type": "apod",
        "date": date,
        "media_type": media.kind,
        "image": media.image,
        "hd_image": media.hd_image,
        "video_url": media.video_url,
        "video_id": media.video_url.as_deref().and_then(youtube_id),
        "credit": credit_text,
        "alt": alt,
        "source": source,
    }));
    post
}

struct Media {
    kind: String,
    image: Option<String>,
    hd_image: Option<String>,
    video_url: Option<String>,
}

/// Parses the API's answer (an array for a date range, one object for a day).
pub fn parse_api(json: &[u8]) -> Result<Vec<FetchedPost>, ChannelError> {
    let doc: Value =
        serde_json::from_slice(json).map_err(|e| ChannelError::Parse(e.to_string()))?;
    let days: Vec<Value> = match doc {
        Value::Array(a) => a,
        obj @ Value::Object(_) => vec![obj],
        _ => return Err(ChannelError::Parse("unexpected APOD answer".into())),
    };
    let mut posts: Vec<FetchedPost> = days
        .iter()
        .filter_map(|d| {
            let s = |k: &str| {
                d.get(k)
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .filter(|v| !v.is_empty())
            };
            let date = s("date")?;
            let title = s("title")?;
            let kind = s("media_type").unwrap_or_else(|| "image".into());
            let url = s("url");
            let media = if kind == "video" {
                Media {
                    kind,
                    image: s("thumbnail_url"),
                    hd_image: None,
                    video_url: url.map(|u| {
                        if u.starts_with("//") {
                            format!("https:{u}")
                        } else {
                            u
                        }
                    }),
                }
            } else {
                Media {
                    kind,
                    image: url,
                    hd_image: s("hdurl"),
                    video_url: None,
                }
            };
            let explanation = s("explanation")
                .map(|e| format!("<p>{}</p>", escape_html(&e)))
                .unwrap_or_default();
            let page = format!(
                "https://apod.nasa.gov/apod/ap{}.html",
                date.replace('-', "").get(2..).unwrap_or("")
            );
            Some(post_of(
                &date,
                &title,
                &page,
                &explanation,
                media,
                s("copyright").map(|c| escape_html(c.trim())),
                None,
                "api",
            ))
        })
        .collect();
    posts.sort_by_key(|p| std::cmp::Reverse(p.published));
    Ok(posts)
}

/// Parses science.nasa.gov's `apod-basic` feed.
pub fn parse_feed(xml: &[u8]) -> Result<Vec<FetchedPost>, ChannelError> {
    let text = String::from_utf8_lossy(xml);
    if !text.contains("<rss") {
        return Err(ChannelError::Parse("the APOD feed is not RSS".into()));
    }
    let mut posts = Vec::new();
    for item in xmlbits::items(&text) {
        let Some(title) = xmlbits::text(item, "title") else {
            continue;
        };
        let Some(page) = xmlbits::text(item, "link") else {
            continue;
        };
        let Some(published) = xmlbits::text(item, "pubDate")
            .and_then(|d| chrono::DateTime::parse_from_rfc2822(&d).ok())
            .map(|d| d.with_timezone(&chrono::Utc))
        else {
            continue;
        };
        // Days start at 05:05 UTC (midnight US Eastern).
        let date = (published - chrono::Duration::hours(5))
            .format("%Y-%m-%d")
            .to_string();
        let encoded = xmlbits::text(item, "content:encoded").unwrap_or_default();
        let video = find_attr_ci(&encoded, "<iframe", "src").map(|u| {
            if u.starts_with("//") {
                format!("https:{u}")
            } else {
                u
            }
        });
        let hd = xmlbits::text(item, "apod:hdurl");
        let page_img = find_attr_ci(&encoded, "<img", "src");
        let media = match video {
            Some(v) => {
                let thumb = youtube_id(&v)
                    .map(|id| format!("https://img.youtube.com/vi/{id}/hqdefault.jpg"));
                Media {
                    kind: "video".into(),
                    image: thumb,
                    hd_image: None,
                    video_url: Some(watch_url(&v)),
                }
            }
            None => Media {
                kind: if hd.is_some() || page_img.is_some() {
                    "image".into()
                } else {
                    "other".into()
                },
                image: page_img.as_deref().or(hd.as_deref()).map(display_image),
                hd_image: hd.clone(),
                video_url: None,
            },
        };
        let explanation = xmlbits::text(item, "apod:explanation").unwrap_or_default();
        // "Explanation:" leads every one; "Tomorrow's picture: …" ends it.
        let explanation = explanation
            .replacen("<strong>Explanation:</strong>", "", 1)
            .split("<br><br><strong>Tomorrow")
            .next()
            .unwrap_or("")
            .trim()
            .to_owned();
        let explanation = if explanation.is_empty() {
            String::new()
        } else {
            format!("<p>{explanation}</p>")
        };
        posts.push(post_of(
            &date,
            &title,
            &page,
            &explanation,
            media,
            xmlbits::text(item, "apod:credit"),
            xmlbits::text(item, "apod:alt"),
            "feed",
        ));
    }
    if posts.is_empty() {
        return Err(ChannelError::Parse("no pictures in the APOD feed".into()));
    }
    Ok(posts)
}

/// A YouTube embed as a watch address (other video hosts as they are).
fn watch_url(embed: &str) -> String {
    match youtube_id(embed) {
        Some(id) => format!("https://www.youtube.com/watch?v={id}"),
        None => embed.to_owned(),
    }
}

/// `attr` of the first `tag` element in `html`, tag and attribute names in
/// any case.
fn find_attr_ci(html: &str, tag: &str, attr: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find(&tag.to_ascii_lowercase())?;
    let end = lower[start..].find('>')? + start;
    let tag_lower = &lower[start..end];
    let key = format!("{}=\"", attr.to_ascii_lowercase());
    let at = tag_lower.find(&key)? + key.len();
    let value_end = tag_lower[at..].find('"')? + at;
    let value = &html[start + at..start + value_end];
    Some(xmlbits::decode(value)).filter(|v| !v.is_empty())
}

pub(crate) async fn fetch(
    http: &reqwest::Client,
    _c: &ApodConfig,
    api_key: Option<&str>,
) -> Result<FetchOutcome, ChannelError> {
    let key = api_key.map(str::trim).filter(|k| !k.is_empty());
    let url = api_url(key.unwrap_or(DEMO_KEY), chrono::Utc::now().date_naive());
    let api = tokio::time::timeout(
        API_TIMEOUT,
        http::get_with(http, &url, http::ACCEPT_JSON, None, false),
    )
    .await;
    let api_error = match api {
        Ok(Ok(http::Got::Body(b))) => match parse_api(&b.bytes) {
            Ok(posts) if !posts.is_empty() => {
                return Ok(FetchOutcome::posts(posts, FetchState::default()));
            }
            Ok(_) => "no pictures".to_owned(),
            Err(e) => e.to_string(),
        },
        Ok(Ok(http::Got::NotModified)) => "not modified".to_owned(),
        Ok(Err(e)) => e.to_string(),
        Err(_) => "timed out".to_owned(),
    };
    let body = http::get_body(http, FEED, http::ACCEPT_FEED).await?;
    let posts = parse_feed(&body.bytes)?;
    let mut outcome = FetchOutcome::posts(posts, FetchState::default());
    // A user's own key that fails is worth saying; DEMO_KEY's limits aren't.
    if key.is_some() {
        outcome.note = Some(format!(
            "api.nasa.gov didn't answer ({api_error}); read NASA's APOD feed instead"
        ));
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_ids_and_images() {
        assert_eq!(
            youtube_id("https://www.youtube.com/embed/_3pqiS2mtrI?rel=0").as_deref(),
            Some("_3pqiS2mtrI")
        );
        assert_eq!(
            display_image(
                "https://assets.science.nasa.gov/content/dam/science/cds/apod/apod/2026/december/x.jpg"
            ),
            "https://assets.science.nasa.gov/dynamicimage/assets/science/cds/apod/apod/2026/december/x.jpg?w=1200&fit=clip"
        );
        assert_eq!(
            api_url("K", chrono::NaiveDate::from_ymd_opt(2026, 12, 22).unwrap()),
            "https://api.nasa.gov/planetary/apod?api_key=K&start_date=2026-12-16&thumbs=true"
        );
    }
}
