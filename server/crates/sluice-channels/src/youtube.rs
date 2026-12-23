//! YouTube channels and playlists, through their Atom feeds:
//! `https://www.youtube.com/feeds/videos.xml?channel_id=UC…` and
//! `…?playlist_id=…`.
//!
//! An `@handle` or legacy `/c/`, `/user/` URL is resolved by fetching the
//! channel page and reading its `<link rel="alternate" type="application/rss+xml">`
//! (falling back to `<link rel="canonical" href="…/channel/UC…">`); the page
//! mentions other channels' ids too, so the id is never pattern-matched out
//! of the page body. A consent cookie skips the EU interstitial.
//!
//! The feed holds the latest 15 uploads (Shorts and live streams included)
//! with `media:community`: the like count (`starRating count`) becomes the
//! engagement, or views ÷ 50 when likes are hidden.

use url::Url;

use crate::feed::{self, Flavor, PageMeta};
use crate::http::{self, ACCEPT_HTML};
use crate::{
    ChannelConfig, ChannelError, ChannelSpec, FetchOutcome, FetchState, YoutubeConfig,
    YoutubeTarget,
};

const FEEDS: &str = "https://www.youtube.com/feeds/videos.xml";

pub(crate) fn feed_url(target: &YoutubeTarget) -> Option<String> {
    match target {
        YoutubeTarget::Channel { id } => Some(format!("{FEEDS}?channel_id={id}")),
        YoutubeTarget::Playlist { id } => Some(format!("{FEEDS}?playlist_id={}", http::enc(id))),
        _ => None,
    }
}

fn page_url(target: &YoutubeTarget) -> Option<String> {
    match target {
        YoutubeTarget::Handle { handle } => Some(format!("https://www.youtube.com/@{handle}")),
        YoutubeTarget::Custom { path } => Some(format!("https://www.youtube.com/{path}")),
        _ => None,
    }
}

/// The channel id a channel page declares for itself.
pub(crate) fn channel_id_from_page(meta: &PageMeta) -> Option<String> {
    let from_feed = meta.feeds.iter().find_map(|f| {
        Url::parse(f)
            .ok()?
            .query_pairs()
            .find(|(k, _)| k == "channel_id")
            .map(|(_, v)| v.into_owned())
    });
    from_feed.or_else(|| {
        let canonical = Url::parse(meta.canonical.as_deref()?).ok()?;
        let mut segs = canonical.path_segments()?;
        (segs.next() == Some("channel"))
            .then(|| segs.next().map(str::to_owned))
            .flatten()
    })
}

async fn channel_from_page(
    http: &reqwest::Client,
    url: &str,
) -> Result<(String, PageMeta), ChannelError> {
    let body = http::get_body(http, url, ACCEPT_HTML).await?;
    let meta = PageMeta::read(&body);
    let id = channel_id_from_page(&meta)
        .ok_or_else(|| ChannelError::NotFound(format!("no channel id on {url}")))?;
    Ok((id, meta))
}

pub(crate) async fn resolve(
    http: &reqwest::Client,
    c: &YoutubeConfig,
) -> Result<ChannelSpec, ChannelError> {
    let mut avatar = None;
    let target = match page_url(&c.target) {
        Some(page) => {
            let (id, meta) = channel_from_page(http, &page).await?;
            avatar = meta.image;
            YoutubeTarget::Channel { id }
        }
        None => c.target.clone(),
    };
    let url = feed_url(&target).expect("canonical target has a feed");
    let config = ChannelConfig::Youtube(YoutubeConfig {
        target,
        include_shorts: c.include_shorts,
    });
    let (mut spec, _) = feed::resolve_feed(http, &url, config, Flavor::Youtube).await?;
    spec.icon_url = avatar.or(spec.icon_url);
    Ok(spec)
}

pub(crate) async fn fetch(
    http: &reqwest::Client,
    c: &YoutubeConfig,
    state: &FetchState,
) -> Result<FetchOutcome, ChannelError> {
    let url = match (feed_url(&c.target), page_url(&c.target)) {
        (Some(u), _) => u,
        // Unresolved handle: look the id up on every poll (resolve stores it).
        (None, Some(page)) => {
            let (id, _) = channel_from_page(http, &page).await?;
            format!("{FEEDS}?channel_id={id}")
        }
        (None, None) => unreachable!("every target has a feed or a page"),
    };
    feed::fetch(http, &url, state, Flavor::Youtube).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video;

    /// Two entries of a channel feed as YouTube serves it (December 2026):
    /// a Short is linked as `/shorts/<id>`.
    const FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns:yt="http://www.youtube.com/xml/schemas/2015" xmlns:media="http://search.yahoo.com/mrss/" xmlns="http://www.w3.org/2005/Atom">
 <link rel="self" href="http://www.youtube.com/feeds/videos.xml?channel_id=UCX6OQ3DkcsbYNE6H8uQQuVA"/>
 <id>yt:channel:X6OQ3DkcsbYNE6H8uQQuVA</id>
 <yt:channelId>X6OQ3DkcsbYNE6H8uQQuVA</yt:channelId>
 <title>MrBeast</title>
 <link rel="alternate" href="https://www.youtube.com/channel/UCX6OQ3DkcsbYNE6H8uQQuVA"/>
 <entry>
  <id>yt:video:_ZUqEla8nko</id>
  <yt:videoId>_ZUqEla8nko</yt:videoId>
  <title>Would You Fly To Paris For A Baguette?</title>
  <link rel="alternate" href="https://www.youtube.com/shorts/_ZUqEla8nko"/>
  <published>2026-12-21T17:00:00+00:00</published>
  <media:group>
   <media:title>Would You Fly To Paris For A Baguette?</media:title>
   <media:content url="https://www.youtube.com/v/_ZUqEla8nko?version=3" type="application/x-shockwave-flash" width="640" height="390"/>
   <media:thumbnail url="https://i2.ytimg.com/vi/_ZUqEla8nko/hqdefault.jpg" width="480" height="360"/>
   <media:description></media:description>
   <media:community><media:starRating count="120000" average="5.00" min="1" max="5"/><media:statistics views="9000000"/></media:community>
  </media:group>
 </entry>
 <entry>
  <id>yt:video:hUYP14z7zOQ</id>
  <yt:videoId>hUYP14z7zOQ</yt:videoId>
  <title>I Recreated Video Games in Real Life</title>
  <link rel="alternate" href="https://www.youtube.com/watch?v=hUYP14z7zOQ"/>
  <published>2026-12-16T17:00:07+00:00</published>
  <media:group>
   <media:title>I Recreated Video Games in Real Life</media:title>
   <media:content url="https://www.youtube.com/v/hUYP14z7zOQ?version=3" type="application/x-shockwave-flash" width="640" height="390"/>
   <media:thumbnail url="https://i3.ytimg.com/vi/hUYP14z7zOQ/hqdefault.jpg" width="480" height="360"/>
   <media:description>Beast Games Season 3! https://linktr.ee/beastgames</media:description>
   <media:community><media:starRating count="841704" average="5.00" min="1" max="5"/><media:statistics views="66228723"/></media:community>
  </media:group>
 </entry>
</feed>"#;

    #[test]
    fn feed_links_shorts_as_shorts() {
        let base = Url::parse("https://www.youtube.com/feeds/videos.xml?channel_id=x").unwrap();
        let parsed = feed::parse(FEED.as_bytes(), &base, Flavor::Youtube).unwrap();
        let [short, long] = parsed.posts.as_slice() else {
            panic!("{:?}", parsed.posts)
        };
        assert!(video::is_shorts_url(&short.url));
        assert_eq!(video::video_id(&short.url).as_deref(), Some("_ZUqEla8nko"));
        assert!(!video::is_shorts_url(&long.url));
        assert_eq!(video::video_id(&long.url).as_deref(), Some("hUYP14z7zOQ"));
        // The description is the post's text.
        assert!(
            long.content_html
                .as_deref()
                .is_some_and(|c| c.contains("linktr.ee/beastgames")),
            "{:?}",
            long.content_html
        );
    }

    #[test]
    fn include_shorts_defaults_on_and_only_off_is_stored() {
        let old: YoutubeConfig =
            serde_json::from_value(serde_json::json!({"target": {"type": "channel", "id": "UCx"}}))
                .unwrap();
        assert!(old.include_shorts);
        let config = ChannelConfig::Youtube(old.clone());
        assert_eq!(
            config.config_json(),
            serde_json::json!({"target": {"type": "channel", "id": "UCx"}})
        );
        let off = ChannelConfig::Youtube(YoutubeConfig {
            include_shorts: false,
            ..old
        });
        assert_eq!(off.config_json()["include_shorts"], false);
    }

    #[test]
    fn id_from_alternate_link_not_body() {
        let html = r#"<html><head>
            <link rel="canonical" href="https://www.youtube.com/channel/UCHnyfMqiRRG1u-2MsSQLbXA">
            <link rel="alternate" type="application/rss+xml" title="RSS" href="https://www.youtube.com/feeds/videos.xml?channel_id=UCHnyfMqiRRG1u-2MsSQLbXA">
            </head><body><script>var x = {"channelId":"UCxxxxxxxxxxxxxxxxxxxxxx"};</script></body></html>"#;
        let meta = PageMeta::parse(
            html,
            &Url::parse("https://www.youtube.com/@veritasium").unwrap(),
        );
        assert_eq!(
            channel_id_from_page(&meta).as_deref(),
            Some("UCHnyfMqiRRG1u-2MsSQLbXA")
        );

        let only_canonical = r#"<link rel="canonical" href="https://www.youtube.com/channel/UCabcdefghijklmnopqrstuv">"#;
        let meta = PageMeta::parse(
            only_canonical,
            &Url::parse("https://www.youtube.com/@x").unwrap(),
        );
        assert_eq!(
            channel_id_from_page(&meta).as_deref(),
            Some("UCabcdefghijklmnopqrstuv")
        );
    }
}
