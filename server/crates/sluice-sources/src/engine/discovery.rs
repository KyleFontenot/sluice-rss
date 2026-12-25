//! Discover's candidate pool: polling the catalog's (and linked) sources
//! politely, and finding new sources through the sites users' own channels
//! link to (organic discovery). See `sluice-discover` and migration 0024.
//!
//! Politeness: the pool is only polled while someone uses Discover (an
//! edition in the last [`ACTIVE_DAYS`] days); one source at a time, at most
//! [`POLL_PER_TICK`] per tick; each source every [`RECHECK_HOURS`] hours or
//! so (backing off on errors, retired after [`MAX_ERRORS`] in a row).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sluice_channels::{
    ChannelConfig, ChannelKind, ChannelSpec, FetchState, FetchedPost, RssConfig,
};
use sluice_core::time;
use sluice_discover::catalog::{self, LINKED_INTEREST};
use sluice_discover::features;
use sluice_store::{DiscoverSource, NewDiscoverPost, NewDiscoverSource, StoreError};
use url::Url;

use super::Engine;
use crate::fetch::Fetched;
use crate::{extract, opml, parse, typed};

/// Discover counts as in use for this long after the last edition.
pub const ACTIVE_DAYS: i64 = 14;
/// Sources checked per tick of the background loop.
pub const POLL_PER_TICK: usize = 6;
/// How often the background loop ticks.
pub const TICK: Duration = Duration::from_secs(5 * 60);
/// Hours between checks of a source (plus up to 3 h of jitter).
pub const RECHECK_HOURS: i64 = 8;
/// Consecutive errors before a source is retired.
pub const MAX_ERRORS: i64 = 8;
/// Posts kept from one check of a source.
pub const POSTS_PER_CHECK: usize = 15;
/// Posts older than this aren't candidates.
pub const MAX_POST_AGE_DAYS: i64 = 21;
/// Sources warmed up for a first edition.
pub const WARMUP_SOURCES: usize = 45;
/// Sites probed per organic-discovery run for one user.
pub const PROBES_PER_RUN: usize = 4;
/// Pause between two checks in the background loop.
const PAUSE: Duration = Duration::from_millis(1500);

/// Busy flags, so the background jobs never overlap.
#[derive(Debug, Default)]
pub struct DiscoverState {
    polling: AtomicBool,
    linking: AtomicBool,
    synced: AtomicBool,
    /// No network for the pool (`SLUICE_DISCOVER_POLL=off`, tests).
    off: AtomicBool,
}

/// What a poll did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DiscoverPollReport {
    pub checked: usize,
    pub failed: usize,
    pub new_posts: usize,
}

/// Hosts never worth suggesting: platforms, shorteners, shops, references.
const SKIP_HOSTS: &[&str] = &[
    "twitter.com",
    "x.com",
    "t.co",
    "facebook.com",
    "fb.me",
    "instagram.com",
    "linkedin.com",
    "google.com",
    "goo.gl",
    "g.co",
    "youtu.be",
    "reddit.com",
    "redd.it",
    "github.com",
    "gist.github.com",
    "bit.ly",
    "buff.ly",
    "ow.ly",
    "tinyurl.com",
    "news.ycombinator.com",
    "archive.org",
    "web.archive.org",
    "archive.ph",
    "doi.org",
    "wikipedia.org",
    "wikimedia.org",
    "amazon.com",
    "amzn.to",
    "apple.com",
    "apps.apple.com",
    "podcasts.apple.com",
    "spotify.com",
    "open.spotify.com",
    "patreon.com",
    "ko-fi.com",
    "buymeacoffee.com",
    "paypal.com",
    "tiktok.com",
    "threads.net",
    "bsky.app",
    "mastodon.social",
    "discord.gg",
    "discord.com",
    "medium.com",
    "substack.com",
    "wordpress.com",
    "gravatar.com",
    "imgur.com",
    "i.imgur.com",
    "giphy.com",
    "flickr.com",
    "vimeo.com",
    "twitch.tv",
    "feedburner.com",
    "feeds.feedburner.com",
    "eepurl.com",
    "mailchimp.com",
    "gumroad.com",
    "etsy.com",
    "ebay.com",
    "lobste.rs",
    "stackoverflow.com",
    "docs.google.com",
    "drive.google.com",
    "maps.google.com",
    "lemmy.world",
    "unsplash.com",
    "creativecommons.org",
    "w3.org",
    "schema.org",
    "cloudflare.com",
];

fn host_of(url: &str) -> Option<String> {
    let u = Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    Some(
        u.host_str()?
            .trim_start_matches("www.")
            .to_ascii_lowercase(),
    )
}

fn skip_host(host: &str) -> bool {
    host.parse::<std::net::IpAddr>().is_ok()
        || !host.contains('.')
        || SKIP_HOSTS
            .iter()
            .any(|s| host == *s || host.ends_with(&format!(".{s}")))
}

/// Links in a piece of HTML (absolute http(s) `href`s).
pub fn links_in(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(i) = rest.find("href=\"") {
        rest = &rest[i + 6..];
        let Some(end) = rest.find('"') else { break };
        let href = rest[..end].replace("&amp;", "&");
        if href.starts_with("http://") || href.starts_with("https://") {
            out.push(href);
        }
        rest = &rest[end..];
    }
    out
}

/// A YouTube channel a link points at (`/@handle` or `/channel/UC…`), as an
/// address to add it by.
fn youtube_channel(url: &str) -> Option<String> {
    let u = Url::parse(url).ok()?;
    let host = u
        .host_str()?
        .trim_start_matches("www.")
        .trim_start_matches("m.");
    if host != "youtube.com" {
        return None;
    }
    let mut segs = u.path_segments()?;
    let first = segs.next()?;
    if first.starts_with('@') && first.len() > 2 {
        return Some(format!("https://www.youtube.com/{first}"));
    }
    if first == "channel" {
        let id = segs.next()?;
        if id.starts_with("UC") && id.len() == 24 {
            return Some(format!("https://www.youtube.com/channel/{id}"));
        }
    }
    None
}

/// Sites linked from the user's channels: by address (a host, or a
/// YouTube channel), the number of links and the channel linking most.
pub fn count_links(
    contents: &[(i64, String)],
    own_hosts: &HashMap<i64, HashSet<String>>,
    followed_hosts: &HashSet<String>,
) -> Vec<(String, usize, i64)> {
    // address -> (links, links per channel)
    let mut counts: HashMap<String, (usize, HashMap<i64, usize>)> = HashMap::new();
    for (channel_id, html) in contents {
        let mut seen = HashSet::new();
        for link in links_in(html) {
            let address = if let Some(yt) = youtube_channel(&link) {
                yt
            } else {
                let Some(host) = host_of(&link) else { continue };
                if skip_host(&host)
                    || followed_hosts.contains(&host)
                    || own_hosts.get(channel_id).is_some_and(|own| {
                        own.iter()
                            .any(|h| host == *h || host.ends_with(&format!(".{h}")))
                    })
                {
                    continue;
                }
                host
            };
            // One post linking a site five times is one mention.
            if !seen.insert(address.clone()) {
                continue;
            }
            let e = counts.entry(address).or_default();
            e.0 += 1;
            *e.1.entry(*channel_id).or_default() += 1;
        }
    }
    let mut out: Vec<(String, usize, i64)> = counts
        .into_iter()
        .map(|(address, (n, by))| {
            let top = by
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)))
                .map_or(0, |(c, _)| c);
            (address, n, top)
        })
        .collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    out
}

/// A blogroll a page advertises: `<link rel="blogroll" href>` (OPML), else
/// a link whose address names a blogroll.
pub fn blogroll_link(html: &str, base: &Url) -> Option<Url> {
    let doc = scraper::Html::parse_document(html);
    let rel = scraper::Selector::parse(r#"link[rel~="blogroll"][href], a[rel~="blogroll"][href]"#)
        .ok()?;
    if let Some(href) = doc.select(&rel).next().and_then(|e| e.value().attr("href")) {
        return base.join(href.trim()).ok();
    }
    let a = scraper::Selector::parse("a[href]").ok()?;
    doc.select(&a)
        .filter_map(|e| e.value().attr("href"))
        .find(|h| {
            let l = h.to_ascii_lowercase();
            l.ends_with(".opml") || l.trim_end_matches('/').ends_with("/blogroll")
        })
        .and_then(|h| base.join(h.trim()).ok())
}

/// The first image of some HTML.
fn first_image(html: &str) -> Option<String> {
    let i = html.find("<img")?;
    let rest = &html[i..];
    let s = rest.find("src=\"")? + 5;
    let e = rest[s..].find('"')?;
    let src = rest[s..s + e].replace("&amp;", "&");
    src.starts_with("http").then_some(src)
}

/// A fetched post as a candidate post (sanitised like an entry).
pub fn to_candidate(kind: ChannelKind, post: &FetchedPost) -> Option<NewDiscoverPost> {
    if post.guid.is_empty() || post.url.is_empty() {
        return None;
    }
    let entry = typed::to_entry_of(kind, post);
    let text = parse::plain_text(&entry.content);
    let title_for_words = if entry.title == entry.url {
        ""
    } else {
        entry.title.as_str()
    };
    let keywords = features::keywords(title_for_words, &text);
    let image = post
        .image
        .clone()
        .filter(|i| i.starts_with("http"))
        .or_else(|| first_image(&entry.content));
    Some(NewDiscoverPost {
        guid: entry.guid,
        url: entry.url,
        title: entry.title,
        author: entry.author,
        author_handle: entry.author_handle,
        author_avatar: entry.author_avatar,
        content: entry.content,
        social: entry.social,
        image,
        comments_url: entry.comments_url,
        enclosures: serde_json::to_string(&entry.enclosures).unwrap_or_else(|_| "[]".into()),
        extra: post
            .extra
            .as_ref()
            .and_then(|x| serde_json::to_string(x).ok()),
        engagement: entry.engagement,
        comment_count: entry.comment_count,
        words: i64::try_from(text.split_whitespace().count()).unwrap_or(0),
        keywords: serde_json::to_string(&keywords).unwrap_or_else(|_| "[]".into()),
        published_at: entry.published_at.unwrap_or_else(time::now_string),
    })
}

/// When to check a source next after a success: every few hours, spread
/// out by the source id so they don't all come due together.
fn next_ok(id: i64) -> String {
    let jitter = (id.wrapping_mul(2_654_435_761) % 180).abs();
    time::format(
        time::now() + chrono::Duration::hours(RECHECK_HOURS) + chrono::Duration::minutes(jitter),
    )
}

fn next_err(errors: i64) -> String {
    let hours = (6 * (1i64 << errors.clamp(0, 5))).min(7 * 24);
    time::format(time::now() + chrono::Duration::hours(hours))
}

impl Engine {
    /// Turns the pool's network use (warm-up, background polls, organic
    /// discovery) on or off. On by default.
    pub fn set_discover_polling(&self, on: bool) {
        self.discover.off.store(!on, Ordering::Release);
    }

    fn discover_off(&self) -> bool {
        self.discover.off.load(Ordering::Acquire)
    }

    /// Loads the bundled catalog into the pool, once per process.
    pub async fn sync_discover_catalog(&self) -> Result<usize, StoreError> {
        if self.discover.synced.load(Ordering::Acquire) {
            return Ok(0);
        }
        let c = catalog::bundled();
        let sources: Vec<NewDiscoverSource> = c
            .sources
            .iter()
            .map(|s| NewDiscoverSource {
                key: s.id.clone(),
                origin: "catalog".into(),
                kind: s.kind.clone(),
                title: s.title.clone(),
                input: s.input.clone(),
                site_url: s.site_url.clone(),
                description: s.description.clone(),
                interests: s.interests.clone(),
                tags: s.tags.clone(),
                posts_per_week: s.posts_per_week,
            })
            .collect();
        let n = self.store.sync_discover_catalog(&sources).await?;
        self.discover.synced.store(true, Ordering::Release);
        Ok(n)
    }

    /// The spec a source is fetched with: resolved once (the network is
    /// only needed for kinds with ids to look up) and stored.
    async fn discover_spec(&self, source: &DiscoverSource) -> Result<(ChannelSpec, bool), String> {
        if let Some(spec) = source
            .spec
            .as_deref()
            .and_then(|s| serde_json::from_str::<ChannelSpec>(s).ok())
        {
            return Ok((spec, false));
        }
        let declared = catalog::Source {
            id: source.key.clone(),
            title: source.title.clone(),
            kind: source.kind.clone(),
            input: source.input.clone(),
            site_url: source.site_url.clone(),
            interests: source.interests(),
            tags: vec![],
            description: String::new(),
            posts_per_week: 0.0,
        };
        let spec = if source.kind == "rss" {
            let mut spec = ChannelSpec::new(ChannelConfig::Rss(RssConfig {
                url: source.input.clone(),
            }));
            spec.fetch_url = Some(source.input.clone());
            spec
        } else {
            catalog::spec_for(&declared)
                .ok_or_else(|| format!("{} doesn't read as {}", source.input, source.kind))?
        };
        let needs_resolve = matches!(
            spec.kind(),
            ChannelKind::Lemmy
                | ChannelKind::Mastodon
                | ChannelKind::Bluesky
                | ChannelKind::Website
        ) || matches!(&spec.config, ChannelConfig::Youtube(c) if !matches!(c.target, sluice_channels::YoutubeTarget::Channel { .. }));
        if !needs_resolve {
            return Ok((spec, true));
        }
        let candidate = sluice_channels::Candidate {
            spec,
            label: String::new(),
            confidence: sluice_channels::Confidence::High,
        };
        sluice_channels::resolve(&candidate, &self.http)
            .await
            .map(|s| (s, true))
            .map_err(|e| e.to_string())
    }

    /// Checks one source: fetches it and stores its recent posts. Returns
    /// how many were new.
    pub async fn check_discover_source(
        &self,
        source: &DiscoverSource,
    ) -> Result<usize, StoreError> {
        let outcome = async {
            let (spec, resolved) = self.discover_spec(source).await?;
            let state: FetchState = source
                .fetch_state
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();
            let fetched = sluice_channels::fetch(&spec, &self.http, &state)
                .await
                .map_err(|e| e.to_string())?;
            Ok::<_, String>((spec, resolved, fetched))
        }
        .await;
        match outcome {
            Ok((spec, resolved, fetched)) => {
                let kind = spec.kind();
                let oldest = time::format(time::now() - chrono::Duration::days(MAX_POST_AGE_DAYS));
                let mut posts: Vec<NewDiscoverPost> = fetched
                    .posts
                    .iter()
                    .filter_map(|p| to_candidate(kind, p))
                    .filter(|p| p.published_at >= oldest)
                    .collect();
                posts.sort_by(|a, b| b.published_at.cmp(&a.published_at));
                posts.truncate(POSTS_PER_CHECK);
                let new = self.store.insert_discover_posts(source.id, &posts).await?;
                let spec_json = resolved.then(|| serde_json::to_string(&spec).unwrap_or_default());
                let state = serde_json::to_string(&fetched.state).ok();
                let icon = spec.icon_url.as_deref();
                self.store
                    .discover_source_checked(
                        source.id,
                        spec_json.as_deref(),
                        state.as_deref(),
                        icon,
                        &next_ok(source.id),
                    )
                    .await?;
                Ok(new)
            }
            Err(message) => {
                tracing::debug!(source = %source.key, error = %message, "discover source failed");
                let errors = source.error_count + 1;
                self.store
                    .discover_source_failed(
                        source.id,
                        &message,
                        &next_err(errors),
                        errors >= MAX_ERRORS,
                    )
                    .await?;
                Err(StoreError::Conflict(message))
            }
        }
    }

    /// Checks up to `limit` due sources, `concurrency` at a time, pausing
    /// between checks when one at a time.
    pub async fn poll_discover(&self, limit: usize, concurrency: usize) -> DiscoverPollReport {
        let mut report = DiscoverPollReport::default();
        if let Err(e) = self.sync_discover_catalog().await {
            tracing::warn!(error = %e, "could not load the Discover catalog");
            return report;
        }
        let due = match self
            .store
            .due_discover_sources(i64::try_from(limit).unwrap_or(50))
            .await
        {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!(error = %e, "could not list due Discover sources");
                return report;
            }
        };
        for chunk in due.chunks(concurrency.max(1)) {
            let results = futures_join(chunk.iter().map(|s| self.check_discover_source(s))).await;
            for r in results {
                report.checked += 1;
                match r {
                    Ok(n) => report.new_posts += n,
                    Err(_) => report.failed += 1,
                }
            }
            if concurrency <= 1 {
                tokio::time::sleep(PAUSE).await;
            }
        }
        report
    }

    /// Readies the pool for a first edition: a spread of never-checked
    /// sources, a few from every interest, checked now in the background
    /// (three at a time). Does nothing while a poll is running.
    pub fn spawn_discover_warmup(self: &Arc<Self>) {
        if self.discover_off() || self.discover.polling.swap(true, Ordering::AcqRel) {
            return;
        }
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            let picked = async {
                engine.sync_discover_catalog().await?;
                let sources = engine.store.discover_sources().await?;
                // Round-robin over interests, unchecked sources only.
                let mut by_interest: HashMap<String, Vec<i64>> = HashMap::new();
                for s in sources.iter().filter(|s| s.last_checked_at.is_none()) {
                    let primary = s.interests().into_iter().next().unwrap_or_default();
                    by_interest.entry(primary).or_default().push(s.id);
                }
                let mut keys: Vec<String> = by_interest.keys().cloned().collect();
                keys.sort();
                let mut ids = Vec::new();
                for round in 0.. {
                    let before = ids.len();
                    for k in &keys {
                        if let Some(id) = by_interest[k].get(round) {
                            ids.push(*id);
                        }
                    }
                    if ids.len() >= WARMUP_SOURCES || ids.len() == before {
                        break;
                    }
                }
                ids.truncate(WARMUP_SOURCES);
                engine.store.discover_sources_due_now(&ids).await?;
                Ok::<_, StoreError>(ids.len())
            }
            .await;
            match picked {
                Ok(n) if n > 0 => {
                    let r = engine.poll_discover(n, 3).await;
                    tracing::info!(
                        checked = r.checked,
                        failed = r.failed,
                        new_posts = r.new_posts,
                        "Discover pool warmed up"
                    );
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "Discover warm-up failed"),
            }
            engine.discover.polling.store(false, Ordering::Release);
        });
    }

    /// One tick of the background loop: when Discover is in use, checks a
    /// few due sources; once a day per active user, organic discovery; and
    /// prunes the pool.
    pub(super) fn spawn_discover_tick(self: &Arc<Self>, daily: bool) {
        if self.discover_off() || self.discover.polling.swap(true, Ordering::AcqRel) {
            return;
        }
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            let since = time::format(time::now() - chrono::Duration::days(ACTIVE_DAYS));
            let active = engine
                .store
                .discover_used_since(&since)
                .await
                .unwrap_or(false);
            if active {
                let r = engine.poll_discover(POLL_PER_TICK, 1).await;
                if r.checked > 0 {
                    tracing::debug!(
                        checked = r.checked,
                        failed = r.failed,
                        new_posts = r.new_posts,
                        "Discover pool polled"
                    );
                }
            }
            if daily {
                match engine.store.prune_discover().await {
                    Ok(p) => tracing::debug!(
                        posts = p.posts,
                        editions = p.editions,
                        signals = p.signals,
                        "Discover pruned"
                    ),
                    Err(e) => tracing::warn!(error = %e, "Discover prune failed"),
                }
            }
            engine.discover.polling.store(false, Ordering::Release);
            if daily && active {
                for user in engine
                    .store
                    .discover_users_since(&since)
                    .await
                    .unwrap_or_default()
                {
                    engine.discover_linked(user).await;
                }
            }
        });
    }

    /// Organic discovery for one user: the sites (and YouTube channels)
    /// their channels' recent posts link to most, and the blogrolls of the
    /// sites they follow, become linked sources in their candidate pool.
    /// At most [`PROBES_PER_RUN`] sites are looked at per run, each once a
    /// month. Returns how many sources were added.
    pub async fn discover_linked(&self, user_id: i64) -> usize {
        if self.discover_off() || self.discover.linking.swap(true, Ordering::AcqRel) {
            return 0;
        }
        let added = self
            .discover_linked_inner(user_id)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(user_id, error = %e, "organic discovery failed");
                0
            });
        self.discover.linking.store(false, Ordering::Release);
        added
    }

    async fn discover_linked_inner(&self, user_id: i64) -> Result<usize, StoreError> {
        let channels = self.store.channels(user_id).await?;
        let mut own_hosts: HashMap<i64, HashSet<String>> = HashMap::new();
        let mut followed: HashSet<String> = HashSet::new();
        let mut titles: HashMap<i64, String> = HashMap::new();
        for c in &channels {
            let hosts: HashSet<String> = [Some(c.feed_url.as_str()), c.site_url.as_deref()]
                .into_iter()
                .flatten()
                .filter_map(host_of)
                .collect();
            followed.extend(hosts.iter().cloned());
            own_hosts.insert(c.id, hosts);
            titles.insert(c.id, c.title.clone().unwrap_or_else(|| c.feed_url.clone()));
        }
        let since = time::format(time::now() - chrono::Duration::days(30));
        let contents = self
            .store
            .recent_entry_contents(user_id, &since, 800)
            .await?;
        let counts = count_links(&contents, &own_hosts, &followed);
        let known: HashSet<String> = self
            .store
            .discover_sources()
            .await?
            .into_iter()
            .flat_map(|s| [host_of(&s.input), host_of(&s.site_url)])
            .flatten()
            .collect();
        let mut added = 0;
        let mut probes = 0;
        for (address, mentions, channel_id) in counts.into_iter().filter(|c| c.1 >= 2) {
            if probes >= PROBES_PER_RUN {
                break;
            }
            if known.contains(&address) || self.store.probed_recently(&address, 30).await? {
                continue;
            }
            probes += 1;
            let from = titles.get(&channel_id).cloned().unwrap_or_default();
            let found = if address.starts_with("https://www.youtube.com/") {
                Some(NewDiscoverSource {
                    key: format!("linked:{}", address.trim_start_matches("https://www.")),
                    origin: "linked".into(),
                    kind: "youtube".into(),
                    title: address.rsplit('/').next().unwrap_or(&address).to_owned(),
                    input: address.clone(),
                    site_url: address.clone(),
                    interests: vec![LINKED_INTEREST.into()],
                    ..NewDiscoverSource::default()
                })
            } else {
                self.feed_at(&format!("https://{address}/")).await
            };
            let key = found.as_ref().map(|s| s.key.clone());
            self.store.record_probe(&address, key.as_deref()).await?;
            if let Some(source) = found {
                let mentions = i64::try_from(mentions).unwrap_or(i64::MAX);
                self.store
                    .add_linked_source(user_id, &source, &from, mentions)
                    .await?;
                added += 1;
            }
        }
        // Blogrolls of followed sites, one site a run.
        for c in channels.iter().filter(|c| c.channel_type == "rss") {
            let Some(site) = c.site_url.as_deref().and_then(|s| Url::parse(s).ok()) else {
                continue;
            };
            let Some(host) = site.host_str().map(str::to_owned) else {
                continue;
            };
            let probe = format!("blogroll:{host}");
            if self.store.probed_recently(&probe, 30).await? {
                continue;
            }
            let roll = self.blogroll_of(&site).await;
            self.store.record_probe(&probe, None).await?;
            for feed in roll.into_iter().take(10) {
                let Some(h) = host_of(&feed.feed_url) else {
                    continue;
                };
                if followed.contains(&h) || known.contains(&h) || skip_host(&h) {
                    continue;
                }
                let source = NewDiscoverSource {
                    key: format!("linked:{}", crate::catalog::url_key(&feed.feed_url)),
                    origin: "linked".into(),
                    kind: "rss".into(),
                    title: feed.title.clone().unwrap_or_else(|| h.clone()),
                    input: feed.feed_url.clone(),
                    site_url: feed.site_url.clone().unwrap_or_default(),
                    interests: vec![LINKED_INTEREST.into()],
                    ..NewDiscoverSource::default()
                };
                self.store
                    .add_linked_source(
                        user_id,
                        &source,
                        &format!("{}’s blogroll", c.title.as_deref().unwrap_or(host.as_str())),
                        1,
                    )
                    .await?;
                added += 1;
            }
            break;
        }
        if added > 0 {
            tracing::info!(
                user_id,
                added,
                "Discover found sources through your channels"
            );
        }
        Ok(added)
    }

    /// The feed a site advertises (or has at a common path), as a linked
    /// source.
    async fn feed_at(&self, site: &str) -> Option<NewDiscoverSource> {
        let candidates = self.discover(site).await.ok()?;
        let first = candidates.into_iter().next()?;
        let feed_url = Url::parse(&first.url).ok()?;
        let resolved = self.try_feed(&feed_url).await.ok()?;
        let host = host_of(site)?;
        Some(NewDiscoverSource {
            key: format!("linked:{}", crate::catalog::url_key(&first.url)),
            origin: "linked".into(),
            kind: "rss".into(),
            title: resolved
                .parsed
                .title
                .clone()
                .or(first.title)
                .filter(|t| !t.trim().is_empty())
                .unwrap_or(host),
            input: first.url,
            site_url: site.to_owned(),
            interests: vec![LINKED_INTEREST.into()],
            ..NewDiscoverSource::default()
        })
    }

    /// The feeds of a site's blogroll, when its home page links one.
    async fn blogroll_of(&self, site: &Url) -> Vec<opml::OpmlFeed> {
        let Ok(Fetched::Body(page)) = self.fetcher.get(site.as_str(), None, None).await else {
            return vec![];
        };
        if !page.looks_like_html() {
            return vec![];
        }
        let Some(link) = blogroll_link(&String::from_utf8_lossy(&page.body), &page.url) else {
            return vec![];
        };
        let Ok(Fetched::Body(doc)) = self.fetcher.get(link.as_str(), None, None).await else {
            return vec![];
        };
        let text = String::from_utf8_lossy(&doc.body);
        if let Ok(feeds) = opml::parse(&text) {
            return feeds;
        }
        // A blogroll page rather than OPML: its links' feeds aren't looked
        // up (that would be a request per link); its RSS links are used.
        crate::discover::find_feed_links(&doc.body, &doc.url)
            .into_iter()
            .map(|c| opml::OpmlFeed {
                feed_url: c.url,
                title: c.title,
                site_url: None,
                folder: None,
            })
            .collect()
    }

    /// The article behind a candidate post, for the reader: extracted once
    /// and kept. `None` when the page has no readable article.
    pub async fn discover_article(&self, post_id: i64) -> Result<Option<String>, StoreError> {
        let post = self.store.discover_post(post_id).await?;
        if let Some(full) = post.full_content {
            return Ok(Some(full));
        }
        let Ok(url) = Url::parse(&post.url) else {
            return Ok(None);
        };
        let Ok(Fetched::Body(page)) = self.fetcher.get(url.as_str(), None, None).await else {
            return Ok(None);
        };
        if !page.looks_like_html() {
            return Ok(None);
        }
        let html = String::from_utf8_lossy(&page.body);
        let Some(article) = extract::extract_article(&html, &page.url, None) else {
            return Ok(None);
        };
        if extract::word_count(&article) <= extract::word_count(&post.content) {
            return Ok(None);
        }
        self.store
            .set_discover_full_content(post_id, &article)
            .await?;
        Ok(Some(article))
    }
}

/// Runs futures concurrently and collects their outputs in order.
async fn futures_join<F: std::future::Future>(futs: impl Iterator<Item = F>) -> Vec<F::Output> {
    let futs: Vec<_> = futs.map(Box::pin).collect();
    let mut out = Vec::with_capacity(futs.len());
    // A handful at most: join them by polling all together.
    let mut pending: Vec<Option<std::pin::Pin<Box<F>>>> = futs.into_iter().map(Some).collect();
    let mut results: Vec<Option<F::Output>> = (0..pending.len()).map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut done = true;
        for (i, slot) in pending.iter_mut().enumerate() {
            if let Some(f) = slot {
                match f.as_mut().poll(cx) {
                    std::task::Poll::Ready(v) => {
                        results[i] = Some(v);
                        *slot = None;
                    }
                    std::task::Poll::Pending => done = false,
                }
            }
        }
        if done {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
    out.extend(results.into_iter().flatten());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_counted_per_site_without_own_or_followed_hosts() {
        let contents = vec![
            (1, r#"<a href="https://blog.example.org/a">x</a> <a href="https://www.blog.example.org/b">y</a> <a href="https://twitter.com/z">t</a>"#.to_owned()),
            (1, r#"<a href="https://blog.example.org/c">x</a> <a href="https://me.example/self">me</a>"#.to_owned()),
            (2, r#"<a href="https://blog.example.org/d">x</a> <a href="https://followed.example/p">f</a> <a href="https://www.youtube.com/@Veritasium/videos">v</a>"#.to_owned()),
            (2, r#"<a href="https://youtube.com/@Veritasium">v</a> <a href="https://sub.me.example/x">s</a>"#.to_owned()),
        ];
        let own = HashMap::from([
            (1, HashSet::from(["me.example".to_owned()])),
            (2, HashSet::new()),
        ]);
        let followed = HashSet::from(["followed.example".to_owned()]);
        let counts = count_links(&contents, &own, &followed);
        assert_eq!(counts[0], ("blog.example.org".to_owned(), 3, 1));
        assert!(
            counts
                .iter()
                .any(|(a, n, _)| a == "https://www.youtube.com/@Veritasium" && *n == 2)
        );
        assert!(!counts.iter().any(|(a, _, _)| a.contains("twitter")
            || a == "me.example"
            || a == "followed.example"));
        assert!(
            counts.iter().any(|(a, _, _)| a == "sub.me.example"),
            "own host only for its own channel"
        );
    }

    #[test]
    fn blogrolls_are_found() {
        let base = Url::parse("https://site.example/").unwrap();
        let html =
            r#"<html><head><link rel="blogroll" type="text/xml" href="/roll.opml"></head></html>"#;
        assert_eq!(
            blogroll_link(html, &base).unwrap().as_str(),
            "https://site.example/roll.opml"
        );
        let html = r#"<body><a href="/about">About</a><a href="/blogroll/">Blogroll</a></body>"#;
        assert_eq!(
            blogroll_link(html, &base).unwrap().as_str(),
            "https://site.example/blogroll/"
        );
        assert!(blogroll_link("<p>none</p>", &base).is_none());
    }

    #[test]
    fn posts_become_candidates() {
        let mut post: FetchedPost = serde_json::from_value(serde_json::json!({
            "guid": "g", "url": "https://ex.example/a", "title": null, "author": null,
            "content_html": null, "published": null, "engagement": null, "score": null,
            "comments_url": null, "enclosures": [], "image": null
        }))
        .unwrap();
        post.title = Some("Saturn’s Rings Are Younger Than Thought".into());
        post.content_html = Some("<p>Cassini data suggest Saturn’s rings formed recently.</p><img src=\"https://ex.example/i.jpg\"><script>x</script>".into());
        let c = to_candidate(ChannelKind::Rss, &post).unwrap();
        assert!(!c.content.contains("script"));
        assert_eq!(c.image.as_deref(), Some("https://ex.example/i.jpg"));
        assert!(c.keywords.contains("saturn"), "{}", c.keywords);
        assert!(c.words >= 6);
        post.guid.clear();
        assert!(to_candidate(ChannelKind::Rss, &post).is_none());
    }

    #[tokio::test]
    async fn join_keeps_order() {
        let out = futures_join([3u64, 1, 2].into_iter().map(|ms| async move {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            ms
        }))
        .await;
        assert_eq!(out, [3, 1, 2]);
    }
}
