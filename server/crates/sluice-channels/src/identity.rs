//! What a channel config determines by itself, without the network: where
//! it is fetched from, the title Sluice gives it, and the keys that tell
//! whether two configs are the same channel.
//!
//! A [`ChannelSpec`] travels through clients (lookup → preview → subscribe),
//! and a client may change its config (a threshold slider) while keeping
//! the `fetch_url` and `title` derived from the old one. [`canonical`]
//! derives them again from the config, so neither a stale nor a forged
//! value is ever trusted.

use crate::types::{
    BlueskyTarget, ChannelConfig, ChannelSpec, LemmyTarget, MastodonTarget, PodcastConfig,
    RedditTarget, WikipediaTarget, YoutubeTarget,
};
use crate::{
    apod, bluesky, github, hackernews, keyword, lemmy, mastodon, reddit, reviews, wikipedia,
    youtube,
};

/// The address `config` is fetched from, when it is known without the
/// network (`None` for a YouTube handle or custom path, which resolve to a
/// channel id). For `rss` and `website` it is the config's `url`.
pub fn fetch_url(config: &ChannelConfig) -> Option<String> {
    match config {
        ChannelConfig::Rss(c) => Some(c.url.clone()),
        ChannelConfig::Website(c) => Some(c.url.clone()),
        ChannelConfig::Reddit(c) => reddit::urls(c).first().map(|(u, _)| u.clone()),
        ChannelConfig::Youtube(c) => youtube::feed_url(&c.target),
        ChannelConfig::Github(c) => Some(github::feed_url(c)),
        ChannelConfig::Hackernews(c) => {
            Some(hackernews::search_url(c, chrono::Utc::now().timestamp()))
        }
        ChannelConfig::Mastodon(c) => mastodon::api_url(c).or_else(|| Some(mastodon::rss_url(c))),
        ChannelConfig::Bluesky(c) => Some(match &c.target {
            BlueskyTarget::Account { actor, .. } => bluesky::author_feed_url(actor),
            BlueskyTarget::Hashtag { tag } => bluesky::search_url(tag, bluesky::HASHTAG_LIMIT),
            // A handle in the address resolves to a DID first.
            BlueskyTarget::Feed { uri, .. } if uri.starts_with("at://did:") => {
                bluesky::feed_url(uri)
            }
            BlueskyTarget::List { uri, .. } if uri.starts_with("at://did:") => {
                bluesky::list_feed_url(uri)
            }
            BlueskyTarget::Feed { .. } | BlueskyTarget::List { .. } => return None,
        }),
        ChannelConfig::Lemmy(c) => lemmy::urls(c).into_iter().next(),
        // Many feeds: none is "the" address.
        ChannelConfig::Worldnews(_) => None,
        ChannelConfig::Keyword(c) => c
            .sources
            .first()
            .map(|s| keyword::source_url(c, *s, chrono::Utc::now().timestamp())),
        ChannelConfig::Wikipedia(c) => wikipedia::fetch_url(c),
        ChannelConfig::Apod(_) => Some(apod::FEED.to_owned()),
        ChannelConfig::Podcast(c) => Some(c.url.clone()).filter(|u| !u.is_empty()),
        ChannelConfig::Letterboxd(c) => Some(reviews::letterboxd_feed(&c.username)),
        ChannelConfig::Goodreads(_) => None,
        ChannelConfig::Instagram(c) => Some(crate::brokered::instagram_url(&c.handle)),
        ChannelConfig::Tiktok(c) => Some(crate::brokered::tiktok_url(&c.handle)),
    }
}

/// The title Sluice gives a channel of this config when it follows from
/// the config alone (`Hacker News front page (100+ points)`, `r/rust`,
/// `owner/repo releases`, `#rust on mastodon.social`, `Woodworking on
/// lemmy.ca (50+ points)`). `None` where the
/// title comes from the source (a feed's or an account's name).
pub fn auto_title(config: &ChannelConfig) -> Option<String> {
    match config {
        ChannelConfig::Hackernews(c) => Some(crate::recognize::hn_title(c)),
        ChannelConfig::Reddit(c) => Some(reddit::title(c)),
        ChannelConfig::Github(c) => Some(github::title(c)),
        ChannelConfig::Mastodon(c) => match &c.target {
            MastodonTarget::Hashtag { tag } => Some(mastodon::hashtag_title(tag, &c.instance)),
            MastodonTarget::Account { .. } => None,
        },
        ChannelConfig::Bluesky(c) => match &c.target {
            BlueskyTarget::Hashtag { tag } => Some(bluesky::hashtag_title(tag)),
            BlueskyTarget::Account { .. }
            | BlueskyTarget::Feed { .. }
            | BlueskyTarget::List { .. } => None,
        },
        ChannelConfig::Lemmy(c) => lemmy::title(c),
        ChannelConfig::Worldnews(_) => Some("World News".into()),
        ChannelConfig::Keyword(c) => Some(keyword::title(c)),
        ChannelConfig::Wikipedia(c) => Some(wikipedia::title(c)),
        ChannelConfig::Apod(_) => Some("Astronomy Picture of the Day".into()),
        ChannelConfig::Rss(_)
        | ChannelConfig::Website(_)
        | ChannelConfig::Youtube(_)
        | ChannelConfig::Podcast(_)
        | ChannelConfig::Letterboxd(_)
        | ChannelConfig::Goodreads(_)
        | ChannelConfig::Instagram(_)
        | ChannelConfig::Tiktok(_) => None,
    }
}

/// Whether `title` is one Sluice gives a channel like `config`: its
/// [`auto_title`], or that of the same config with another threshold (a
/// title left behind by an earlier `min_score` change). A title the user
/// typed is kept when the config changes; an automatic one follows it.
pub fn is_auto_title(config: &ChannelConfig, title: &str) -> bool {
    if auto_title(config).as_deref() == Some(title)
        || auto_title(&with_min_score(config, None)).as_deref() == Some(title)
    {
        return true;
    }
    const PROBE: i64 = 987_654_321;
    let Some(template) = auto_title(&with_min_score(config, Some(PROBE))) else {
        return false;
    };
    let Some((prefix, suffix)) = template.split_once(&PROBE.to_string()) else {
        return false;
    };
    title
        .strip_prefix(prefix)
        .and_then(|rest| rest.strip_suffix(suffix))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// `config` with its threshold set to `min_score` (kinds without one are
/// returned as they are).
fn with_min_score(config: &ChannelConfig, min_score: Option<i64>) -> ChannelConfig {
    let mut c = config.clone();
    match &mut c {
        ChannelConfig::Reddit(r) => r.min_score = min_score,
        ChannelConfig::Hackernews(h) => h.min_score = min_score,
        ChannelConfig::Mastodon(m) => m.min_score = min_score,
        ChannelConfig::Bluesky(b) => b.min_score = min_score,
        ChannelConfig::Lemmy(l) => l.min_score = min_score,
        _ => {}
    }
    c
}

/// `spec` with everything its config determines derived again: the fetch
/// URL always (from the config, never from the client), the title when it
/// follows from the config, and for Hacker News, Reddit and Lemmy (whose
/// address follows from the config) the site address too. Other fields are
/// kept as hints.
pub fn canonical(spec: &ChannelSpec) -> ChannelSpec {
    match &spec.config {
        ChannelConfig::Hackernews(c) => hackernews::resolve(c),
        ChannelConfig::Reddit(c) => ChannelSpec {
            icon_url: spec.icon_url.clone(),
            ..reddit::resolve(c)
        },
        ChannelConfig::Instagram(_) | ChannelConfig::Tiktok(_) => ChannelSpec {
            icon_url: spec.icon_url.clone(),
            ..crate::brokered::resolve(&spec.config)
        },
        ChannelConfig::Lemmy(c) => ChannelSpec {
            config: spec.config.clone(),
            fetch_url: fetch_url(&spec.config),
            title: lemmy::title(c).or_else(|| spec.title.clone()),
            site_url: Some(lemmy::site_url(c)),
            icon_url: spec.icon_url.clone(),
        },
        config => ChannelSpec {
            config: config.clone(),
            fetch_url: fetch_url(config),
            title: auto_title(config).or_else(|| spec.title.clone()),
            site_url: spec.site_url.clone(),
            icon_url: spec.icon_url.clone(),
        },
    }
}

/// Keys identifying the channel `config` describes, for "already
/// subscribed?" checks without the network: two configs are the same
/// channel when their keys intersect. Case is ignored where the service
/// ignores it, fields that resolution fills in (a Mastodon account id, a
/// Bluesky handle) are left out, and a resolved Bluesky account also
/// answers to its handle. Forms that only resolve over the network (a
/// YouTube `@handle` → channel id) can't be matched this way: store the
/// keys of the config the user asked for next to the resolved channel.
pub fn lookup_keys(config: &ChannelConfig) -> Vec<String> {
    let mut c = config.clone();
    let mut extra = Vec::new();
    match &mut c {
        ChannelConfig::Rss(r) => r.url = normalize_url(&r.url),
        ChannelConfig::Website(w) => w.url = normalize_url(&w.url),
        ChannelConfig::Reddit(r) => {
            // The same subreddit whether set aside or read through a
            // provider, however often it is polled.
            r.broker = None;
            r.interval_hours = None;
            match &mut r.target {
                RedditTarget::Subreddit { name } | RedditTarget::User { name } => {
                    *name = name.to_lowercase();
                }
            }
        }
        ChannelConfig::Instagram(i) => {
            i.handle = i.handle.to_lowercase();
            i.broker = None;
            i.interval_hours = None;
        }
        ChannelConfig::Tiktok(t) => {
            t.handle = t.handle.to_lowercase();
            t.broker = None;
            t.interval_hours = None;
        }
        ChannelConfig::Youtube(y) => match &mut y.target {
            YoutubeTarget::Handle { handle } => *handle = handle.to_lowercase(),
            YoutubeTarget::Custom { path } => *path = path.to_lowercase(),
            YoutubeTarget::Channel { .. } | YoutubeTarget::Playlist { .. } => {}
        },
        ChannelConfig::Github(g) => {
            g.owner = g.owner.to_lowercase();
            g.repo = g.repo.to_lowercase();
        }
        ChannelConfig::Hackernews(_) | ChannelConfig::Worldnews(_) | ChannelConfig::Apod(_) => {}
        ChannelConfig::Keyword(k) => {
            k.query = k.query.trim().to_lowercase();
            k.sources.sort_by_key(|s| s.as_str());
            k.sources.dedup();
        }
        ChannelConfig::Wikipedia(w) => {
            w.lang = w.lang.trim().to_lowercase();
            if let WikipediaTarget::Article { title, .. } = &mut w.target {
                *title = title.trim().replace(' ', "_");
            }
            if let WikipediaTarget::Daily { sections } = &mut w.target {
                sections.sort_by_key(|s| s.as_str());
                sections.dedup();
            }
        }
        ChannelConfig::Podcast(p) => {
            // The same show by its feed, or by the Apple id it came from.
            if let Some(id) = p.apple_id.take() {
                extra.push(ChannelConfig::Podcast(PodcastConfig {
                    url: String::new(),
                    apple_id: Some(id),
                    spotify_id: None,
                }));
            }
            if let Some(id) = p.spotify_id.take() {
                extra.push(ChannelConfig::Podcast(PodcastConfig {
                    url: String::new(),
                    apple_id: None,
                    spotify_id: Some(id),
                }));
            }
            p.url = normalize_url(&p.url);
        }
        ChannelConfig::Letterboxd(l) => l.username = l.username.to_lowercase(),
        ChannelConfig::Goodreads(_) => {}
        ChannelConfig::Mastodon(m) => {
            m.instance = m.instance.to_lowercase();
            match &mut m.target {
                MastodonTarget::Account { username, id } => {
                    *username = username.to_lowercase();
                    *id = None;
                }
                MastodonTarget::Hashtag { tag } => *tag = tag.to_lowercase(),
            }
        }
        ChannelConfig::Bluesky(b) => match &mut b.target {
            BlueskyTarget::Account { actor, handle } => {
                *actor = actor.trim_start_matches('@').to_lowercase();
                if let Some(h) = handle.take() {
                    let mut by_handle = b.clone();
                    by_handle.target = BlueskyTarget::Account {
                        actor: h.trim_start_matches('@').to_lowercase(),
                        handle: None,
                    };
                    extra.push(ChannelConfig::Bluesky(by_handle));
                }
            }
            BlueskyTarget::Hashtag { tag } => *tag = tag.to_lowercase(),
            BlueskyTarget::Feed { name, .. } | BlueskyTarget::List { name, .. } => *name = None,
        },
        ChannelConfig::Lemmy(l) => {
            // `name@home` read through another instance is the same
            // community as `name` on `home`; the default sort is explicit.
            let instance = l.instance.to_lowercase();
            let (bare, home) = lemmy::split_name(l.target.name(), &instance);
            let (bare, home) = (bare.to_lowercase(), home.to_lowercase());
            l.instance = home;
            l.sort = Some(l.effective_sort());
            match &mut l.target {
                LemmyTarget::Community { name } | LemmyTarget::User { name } => *name = bare,
            }
        }
    }
    std::iter::once(c)
        .chain(extra)
        .map(|c| format!("{}:{}", c.kind(), c.config_json()))
        .collect()
}

fn normalize_url(url: &str) -> String {
    url.trim().trim_end_matches('/').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recognize;

    fn spec_for(input: &str) -> ChannelSpec {
        recognize(input).into_iter().next().unwrap().spec
    }

    #[test]
    fn canonical_rederives_from_config() {
        // A spec looked up at 100 points, then moved to 150 by the client.
        let mut spec = spec_for("hn 100");
        let ChannelConfig::Hackernews(c) = &mut spec.config else {
            panic!("{spec:?}");
        };
        c.min_score = Some(150);
        spec.fetch_url = Some("https://evil.example/".into());
        let fixed = canonical(&spec);
        assert_eq!(
            fixed.title.as_deref(),
            Some("Hacker News front page (150+ points)")
        );
        let url = fixed.fetch_url.unwrap();
        assert!(url.starts_with("https://hn.algolia.com/"), "{url}");
        assert!(url.contains("150"), "{url}");

        for input in [
            "r/rust top 500",
            "https://github.com/sveltejs/svelte",
            "#rust@mastodon.social",
            "@user@mastodon.social",
            "https://www.youtube.com/channel/UCHnyfMqiRRG1u-2MsSQLbXA",
            "https://www.youtube.com/@veritasium",
            "https://example.com/feed.xml",
        ] {
            let mut spec = spec_for(input);
            let expected = fetch_url(&spec.config);
            spec.fetch_url = Some("https://evil.example/".into());
            let fixed = canonical(&spec);
            assert_eq!(fixed.config, spec.config, "{input}");
            assert_eq!(fixed.fetch_url, expected, "{input}");
            assert_ne!(fixed.fetch_url.as_deref(), Some("https://evil.example/"));
        }
        // a client's title survives only where the source names the channel
        let mut spec = spec_for("https://example.com/feed.xml");
        spec.title = Some("My feed".into());
        assert_eq!(canonical(&spec).title.as_deref(), Some("My feed"));
        assert_eq!(
            canonical(&spec).fetch_url.as_deref(),
            Some("https://example.com/feed.xml")
        );
        let mut spec = spec_for("r/rust");
        spec.title = Some("Something else".into());
        assert_eq!(canonical(&spec).title.as_deref(), Some("r/rust"));
    }

    #[test]
    fn auto_titles_are_recognised_whatever_the_threshold() {
        let config = spec_for("hn 150").config;
        for title in [
            "Hacker News front page (150+ points)",
            "Hacker News front page (100+ points)",
            "Hacker News front page",
        ] {
            assert!(is_auto_title(&config, title), "{title}");
        }
        for title in [
            "Hacker News front page (lots+ points)",
            "Hacker News best (100+ points)",
            "My HN",
        ] {
            assert!(!is_auto_title(&config, title), "{title}");
        }
        assert!(is_auto_title(&spec_for("r/rust top 500").config, "r/rust"));
        assert!(!is_auto_title(
            &spec_for("https://example.com/feed.xml").config,
            "Example"
        ));
    }

    #[test]
    fn every_kind_has_a_fetch_url_or_needs_resolving() {
        for input in [
            "r/rust",
            "u/spez",
            "hn",
            "https://github.com/rust-lang/rust",
            "#rust@mastodon.social",
            "@pfrazee.com",
            "https://www.youtube.com/playlist?list=PL123",
            "https://example.com/feed.xml",
        ] {
            let spec = spec_for(input);
            assert!(fetch_url(&spec.config).is_some(), "{input}: {spec:?}");
        }
        assert_eq!(
            fetch_url(&spec_for("https://www.youtube.com/@veritasium").config),
            None
        );
    }

    #[test]
    fn lookup_keys_ignore_case_and_resolution_fields() {
        let keys = |input: &str| lookup_keys(&spec_for(input).config);
        let meets = |a: &[String], b: &[String]| a.iter().any(|k| b.contains(k));
        assert!(meets(&keys("r/Rust"), &keys("r/rust")));
        assert!(!meets(&keys("r/rust top 500"), &keys("r/rust")));
        // a resolved Mastodon account (with its id) is still the account
        let mut resolved = spec_for("@User@Mastodon.social").config;
        if let ChannelConfig::Mastodon(m) = &mut resolved
            && let MastodonTarget::Account { id, .. } = &mut m.target
        {
            *id = Some("12345".into());
        }
        assert!(meets(
            &lookup_keys(&resolved),
            &keys("@user@mastodon.social")
        ));
        // a resolved Bluesky account answers to its handle
        let resolved = ChannelConfig::Bluesky(crate::BlueskyConfig {
            target: BlueskyTarget::Account {
                actor: "did:plc:abc".into(),
                handle: Some("pfrazee.com".into()),
            },
            min_score: None,
        });
        assert!(meets(&lookup_keys(&resolved), &keys("@pfrazee.com")));
        // a YouTube handle doesn't match its channel id offline
        assert!(!meets(
            &keys("https://www.youtube.com/@veritasium"),
            &keys("https://www.youtube.com/channel/UCHnyfMqiRRG1u-2MsSQLbXA")
        ));
        assert!(meets(
            &keys("https://www.youtube.com/@Veritasium"),
            &keys("youtube.com/@veritasium")
        ));
    }
}
