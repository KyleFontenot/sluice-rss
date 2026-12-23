//! World news: a channel that reads a curated set of outlets' public RSS
//! feeds and groups their articles into **stories** (one event covered by
//! several outlets).
//!
//! This module holds the pure parts: the outlet catalogue
//! (`server/catalog/worldnews.json`, compiled in), the channel config, the
//! fetch of every selected feed (articles come back as [`FetchedPost`]s
//! whose `origin` is `outlet_id/region`), and in [`cluster`] the story
//! clustering and importance scoring. Storing stories, emitting one entry per
//! story and the optional AI steps live in `sluice-sources`
//! (`engine/worldnews.rs`).

pub mod cluster;

use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::feed::{self, Flavor};
use crate::{ChannelError, ChannelSpec, FetchOutcome, FetchState, FetchedPost};

/// Regions an outlet can have a feed for.
pub const REGIONS: [&str; 3] = ["world", "us", "politics"];
/// Articles older than this are not read (they can't start a story).
pub const ARTICLE_MAX_AGE_HOURS: i64 = 72;
/// Most feeds fetched at once.
const CONCURRENCY: usize = 8;

/// One outlet of the catalogue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outlet {
    pub id: String,
    pub name: String,
    pub homepage: String,
    /// ISO 3166 country code of the outlet.
    pub country: String,
    /// Read when a channel names no sources.
    #[serde(default)]
    pub default: bool,
    /// Feed URL per region (`world`, `us`, `politics`).
    pub feeds: BTreeMap<String, String>,
    #[serde(default)]
    pub notes: String,
}

#[derive(Deserialize)]
struct CatalogueFile {
    outlets: Vec<Outlet>,
}

/// The outlet catalogue.
pub fn catalogue() -> &'static [Outlet] {
    static CATALOGUE: OnceLock<Vec<Outlet>> = OnceLock::new();
    CATALOGUE.get_or_init(|| {
        serde_json::from_str::<CatalogueFile>(include_str!("../../../../catalog/worldnews.json"))
            .expect("catalog/worldnews.json parses")
            .outlets
    })
}

/// A catalogue outlet by id.
pub fn outlet(id: &str) -> Option<&'static Outlet> {
    catalogue().iter().find(|o| o.id == id)
}

/// A feed the user adds that isn't in the catalogue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomOutlet {
    pub name: String,
    pub url: String,
    /// One of [`REGIONS`]; `world` when unset.
    #[serde(default = "default_custom_region")]
    pub region: String,
    /// ISO country code, for the home-region weight.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
}

fn default_custom_region() -> String {
    "world".into()
}

fn default_regions() -> Vec<String> {
    vec!["world".into(), "us".into()]
}

fn default_min_top() -> u32 {
    3
}

fn default_min_outlets() -> u32 {
    2
}

fn default_true() -> bool {
    true
}

fn default_home() -> String {
    "us".into()
}

/// A `worldnews` channel's settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorldnewsConfig {
    /// Which regional feeds of each outlet to read (`world`, `us`, `politics`).
    #[serde(default = "default_regions")]
    pub regions: Vec<String>,
    /// Catalogue outlet ids; `None` reads the default set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sources: Option<Vec<String>>,
    /// Extra feeds outside the catalogue.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_sources: Vec<CustomOutlet>,
    /// A story covered by at least this many outlets is a top story.
    #[serde(default = "default_min_top")]
    pub min_outlets_for_top: u32,
    /// A story gets an entry once this many outlets cover it (1: every
    /// article becomes a story right away).
    #[serde(default = "default_min_outlets")]
    pub min_outlets: u32,
    /// Write an AI summary of every story's coverage (when an AI endpoint
    /// is configured).
    #[serde(default = "default_true")]
    pub summarize: bool,
    /// The reader's region: stories its outlets and feeds cover weigh more.
    #[serde(default = "default_home")]
    pub home_region: String,
}

impl Default for WorldnewsConfig {
    fn default() -> Self {
        Self {
            regions: default_regions(),
            sources: None,
            custom_sources: Vec::new(),
            min_outlets_for_top: default_min_top(),
            min_outlets: default_min_outlets(),
            summarize: true,
            home_region: default_home(),
        }
    }
}

/// One feed a channel reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedSource {
    /// Catalogue id, or `custom-N` for a custom feed.
    pub outlet_id: String,
    pub outlet_name: String,
    pub country: String,
    pub region: String,
    pub url: String,
}

impl WorldnewsConfig {
    /// Checks the settings.
    pub fn validate(&self) -> Result<(), ChannelError> {
        let bad = |m: String| Err(ChannelError::InvalidConfig(m));
        if self.regions.is_empty() {
            return bad("choose at least one region".into());
        }
        for r in &self.regions {
            if !REGIONS.contains(&r.as_str()) {
                return bad(format!("unknown region {r:?}"));
            }
        }
        if let Some(sources) = &self.sources {
            for s in sources {
                if outlet(s).is_none() {
                    return bad(format!("unknown outlet {s:?}"));
                }
            }
        }
        for c in &self.custom_sources {
            if !(c.url.starts_with("https://") || c.url.starts_with("http://")) {
                return bad(format!("custom feed {:?} needs an http(s) URL", c.name));
            }
            if !REGIONS.contains(&c.region.as_str()) {
                return bad(format!("unknown region {:?}", c.region));
            }
        }
        if !(1..=50).contains(&self.min_outlets_for_top) || !(1..=50).contains(&self.min_outlets) {
            return bad("outlet thresholds must be between 1 and 50".into());
        }
        if self.feeds().is_empty() {
            return bad("no feed matches these sources and regions".into());
        }
        Ok(())
    }

    /// The outlets read: the chosen ones, or the catalogue's defaults.
    pub fn outlets(&self) -> Vec<&'static Outlet> {
        match &self.sources {
            Some(ids) => catalogue().iter().filter(|o| ids.contains(&o.id)).collect(),
            None => catalogue().iter().filter(|o| o.default).collect(),
        }
    }

    /// Every feed to fetch, in catalogue order.
    pub fn feeds(&self) -> Vec<FeedSource> {
        let mut out = Vec::new();
        for o in self.outlets() {
            for region in &self.regions {
                if let Some(url) = o.feeds.get(region) {
                    out.push(FeedSource {
                        outlet_id: o.id.clone(),
                        outlet_name: o.name.clone(),
                        country: o.country.clone(),
                        region: region.clone(),
                        url: url.clone(),
                    });
                }
            }
        }
        for (i, c) in self.custom_sources.iter().enumerate() {
            out.push(FeedSource {
                outlet_id: format!("custom-{}", i + 1),
                outlet_name: c.name.clone(),
                country: c.country.clone().unwrap_or_default(),
                region: c.region.clone(),
                url: c.url.clone(),
            });
        }
        out
    }

    /// An outlet's display name and country by id (catalogue or custom).
    pub fn outlet_info(&self, id: &str) -> Option<(String, String)> {
        if let Some(o) = outlet(id) {
            return Some((o.name.clone(), o.country.clone()));
        }
        let n: usize = id.strip_prefix("custom-")?.parse().ok()?;
        let c = self.custom_sources.get(n.checked_sub(1)?)?;
        Some((c.name.clone(), c.country.clone().unwrap_or_default()))
    }
}

/// Splits a post's `origin` into `(outlet_id, region)`.
pub fn parse_origin(origin: &str) -> (&str, &str) {
    origin.split_once('/').unwrap_or((origin, "world"))
}

pub(crate) fn resolve(c: &WorldnewsConfig) -> Result<ChannelSpec, ChannelError> {
    c.validate()?;
    let mut spec = ChannelSpec::new(crate::ChannelConfig::Worldnews(c.clone()));
    spec.title = Some("World News".into());
    Ok(spec)
}

/// Fetches every feed of the channel. An article in several regional feeds
/// of one outlet is returned once (its first region). Feeds that fail are
/// skipped and named in the outcome's note; it's an error only when all do.
pub(crate) async fn fetch(
    http: &reqwest::Client,
    c: &WorldnewsConfig,
) -> Result<FetchOutcome, ChannelError> {
    let feeds = c.feeds();
    let mut results: Vec<(FeedSource, Result<FetchOutcome, ChannelError>)> = Vec::new();
    for chunk in feeds.chunks(CONCURRENCY) {
        let mut set = tokio::task::JoinSet::new();
        for (i, source) in chunk.iter().enumerate() {
            let http = http.clone();
            let url = source.url.clone();
            set.spawn(async move {
                let r = feed::fetch(&http, &url, &FetchState::default(), Flavor::Plain).await;
                (i, r)
            });
        }
        let mut chunk_results: Vec<Option<Result<FetchOutcome, ChannelError>>> =
            (0..chunk.len()).map(|_| None).collect();
        while let Some(joined) = set.join_next().await {
            if let Ok((i, r)) = joined {
                chunk_results[i] = Some(r);
            }
        }
        for (source, r) in chunk.iter().zip(chunk_results) {
            let r = r.unwrap_or_else(|| Err(ChannelError::Network("task failed".into())));
            results.push((source.clone(), r));
        }
    }
    let cutoff = Utc::now() - chrono::Duration::hours(ARTICLE_MAX_AGE_HOURS);
    let mut seen = HashSet::new();
    let mut posts = Vec::new();
    let mut failed = Vec::new();
    let mut first_error = None;
    for (source, r) in results {
        match r {
            Ok(outcome) => {
                for p in outcome.posts {
                    if let Some(post) = article(&source, p, cutoff)
                        && seen.insert(post.guid.clone())
                    {
                        posts.push(post);
                    }
                }
            }
            Err(e) => {
                failed.push(format!("{} ({})", source.outlet_name, source.region));
                first_error.get_or_insert(e);
            }
        }
    }
    if posts.is_empty()
        && let Some(e) = first_error
    {
        return Err(e);
    }
    let mut out = FetchOutcome::posts(posts, FetchState::default());
    out.title = Some("World News".into());
    if !failed.is_empty() {
        out.note = Some(format!("Could not read: {}", failed.join(", ")));
    }
    Ok(out)
}

/// A feed item as an article of `source`: guid `outlet:url`, `origin`
/// `outlet/region`. Items without a link, a title, or older than `cutoff`
/// are dropped.
fn article(
    source: &FeedSource,
    mut p: FetchedPost,
    cutoff: chrono::DateTime<Utc>,
) -> Option<FetchedPost> {
    if p.url.is_empty() || p.title.as_deref().is_none_or(|t| t.trim().is_empty()) {
        return None;
    }
    if p.published.is_some_and(|t| t < cutoff) {
        return None;
    }
    p.guid = format!("{}:{}", source.outlet_id, p.url);
    p.origin = Some(format!("{}/{}", source.outlet_id, source.region));
    if p.author.is_none() {
        p.author = Some(source.outlet_name.clone());
    }
    Some(p)
}

/// Longest description kept for clustering and summaries.
pub const TEXT_MAX_CHARS: usize = 600;

/// A fetched article as clustering sees it. `None` for a post without an
/// `origin` (not from [`fetch`]). Undated posts count as published `now`.
pub fn article_of(post: &FetchedPost, now: i64) -> Option<cluster::Article> {
    let (outlet, region) = parse_origin(post.origin.as_deref()?);
    let html = post.content_html.as_deref().unwrap_or("");
    let mut text = crate::http::html_to_text(html);
    if let Some((cut, _)) = text.char_indices().nth(TEXT_MAX_CHARS) {
        text.truncate(cut);
    }
    let links = links_in(html);
    Some(cluster::Article {
        key: post.guid.clone(),
        outlet: outlet.to_owned(),
        region: region.to_owned(),
        title: post.title.clone().unwrap_or_default(),
        text,
        url: post.url.clone(),
        published: post.published.map_or(now, |t| t.timestamp().min(now)),
        links,
    })
}

/// Absolute links in an HTML fragment, except to images.
fn links_in(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(i) = rest.find("href=") {
        rest = &rest[i + 5..];
        let quote = rest.chars().next().unwrap_or(' ');
        if quote != '"' && quote != '\'' {
            continue;
        }
        let Some(end) = rest[1..].find(quote) else {
            break;
        };
        let href = &rest[1..=end];
        let lower = href.to_lowercase();
        if href.starts_with("http")
            && ![".jpg", ".jpeg", ".png", ".gif", ".webp"]
                .iter()
                .any(|e| lower.ends_with(e))
        {
            out.push(href.to_owned());
        }
        rest = &rest[end + 1..];
    }
    out.truncate(10);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogue_is_well_formed() {
        let all = catalogue();
        assert!(all.len() >= 16);
        let mut ids = HashSet::new();
        for o in all {
            assert!(ids.insert(o.id.as_str()), "duplicate id {}", o.id);
            assert!(!o.feeds.is_empty(), "{} has no feeds", o.id);
            for (region, url) in &o.feeds {
                assert!(REGIONS.contains(&region.as_str()), "{}: {region}", o.id);
                assert!(url.starts_with("https://"), "{}: {url}", o.id);
            }
        }
        assert!(all.iter().filter(|o| o.default).count() >= 12);
    }

    #[test]
    fn config_defaults_and_feeds() {
        let c: WorldnewsConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(c, WorldnewsConfig::default());
        c.validate().unwrap();
        let feeds = c.feeds();
        assert!(
            feeds
                .iter()
                .any(|f| f.outlet_id == "bbc" && f.region == "us")
        );
        assert!(feeds.iter().all(|f| f.region != "politics"));
        assert!(feeds.iter().all(|f| f.outlet_id != "ap"));

        let c = WorldnewsConfig {
            sources: Some(vec!["npr".into(), "ap".into()]),
            regions: vec!["world".into()],
            custom_sources: vec![CustomOutlet {
                name: "Local".into(),
                url: "https://example.com/feed".into(),
                region: "us".into(),
                country: Some("US".into()),
            }],
            ..WorldnewsConfig::default()
        };
        let ids: Vec<String> = c.feeds().into_iter().map(|f| f.outlet_id).collect();
        assert_eq!(ids, ["npr", "ap", "custom-1"]);
        assert_eq!(c.outlet_info("custom-1").unwrap().0, "Local");
        assert!(
            WorldnewsConfig {
                sources: Some(vec!["nope".into()]),
                ..WorldnewsConfig::default()
            }
            .validate()
            .is_err()
        );
    }
}
