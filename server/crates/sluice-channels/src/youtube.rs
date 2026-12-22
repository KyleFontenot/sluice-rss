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
    let config = ChannelConfig::Youtube(YoutubeConfig { target });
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
