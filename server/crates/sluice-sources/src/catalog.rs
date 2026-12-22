//! The bundled feed catalog: curated, verified feeds by topic, so adding
//! feeds doesn't start with hunting for URLs. The data lives in
//! `server/catalog/feeds.json` and is compiled into the binary;
//! `server/catalog/check.py` verifies every URL.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use url::Url;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Topic {
    pub id: String,
    pub title: String,
    pub group: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogFeed {
    pub title: String,
    pub feed_url: String,
    pub site_url: String,
    pub topic: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub posts_per_week: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Catalog {
    pub version: u32,
    pub updated: String,
    pub topics: Vec<Topic>,
    pub feeds: Vec<CatalogFeed>,
}

static BUNDLED: LazyLock<Catalog> = LazyLock::new(|| {
    Catalog::parse(include_str!("../../../catalog/feeds.json"))
        .expect("the bundled catalog is valid (checked by tests)")
});

/// The catalog compiled into this build.
pub fn bundled() -> &'static Catalog {
    &BUNDLED
}

/// Host without `www.`, for matching a subscription to a catalog feed.
fn host(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    Some(
        url.host_str()?
            .trim_start_matches("www.")
            .to_ascii_lowercase(),
    )
}

/// URL reduced to host and path, so http/https and trailing slashes match.
pub fn url_key(url: &str) -> String {
    match Url::parse(url.trim()) {
        Ok(u) => format!(
            "{}{}{}",
            u.host_str()
                .unwrap_or("")
                .trim_start_matches("www.")
                .to_ascii_lowercase(),
            u.path().trim_end_matches('/'),
            u.query().map(|q| format!("?{q}")).unwrap_or_default()
        ),
        Err(_) => url.trim().to_owned(),
    }
}

/// A subscription as the catalog sees it.
pub struct Subscribed<'a> {
    pub feed_url: &'a str,
    pub site_url: Option<&'a str>,
    /// Starred entries from this feed: a stronger signal of interest.
    pub starred: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Suggestion<'a> {
    #[serde(flatten)]
    pub feed: &'a CatalogFeed,
    pub score: f64,
    /// Tags shared with feeds you read, strongest first.
    pub because: Vec<String>,
}

impl Catalog {
    pub fn parse(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    /// Feeds in `topic` (any when `None`) whose title, description, tags or
    /// site match every word of `query`.
    pub fn search(&self, topic: Option<&str>, query: Option<&str>) -> Vec<&CatalogFeed> {
        let words: Vec<String> = query
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        self.feeds
            .iter()
            .filter(|f| topic.is_none_or(|t| f.topic == t))
            .filter(|f| {
                if words.is_empty() {
                    return true;
                }
                let haystack = format!(
                    "{} {} {} {} {}",
                    f.title,
                    f.description,
                    f.tags.join(" "),
                    f.site_url,
                    f.topic
                )
                .to_lowercase();
                words.iter().all(|w| haystack.contains(w.as_str()))
            })
            .collect()
    }

    /// The catalog feed a subscription corresponds to, by feed URL, else by site.
    fn matching(&self, sub: &Subscribed<'_>) -> Option<&CatalogFeed> {
        let key = url_key(sub.feed_url);
        self.feeds
            .iter()
            .find(|f| url_key(&f.feed_url) == key)
            .or_else(|| {
                let h = sub.site_url.and_then(host).or_else(|| host(sub.feed_url))?;
                self.feeds
                    .iter()
                    .find(|f| host(&f.site_url).as_deref() == Some(h.as_str()))
            })
    }

    /// Whether any subscription is this catalog feed.
    pub fn subscribed_keys(&self, subs: &[Subscribed<'_>]) -> HashSet<String> {
        let mut keys: HashSet<String> = subs.iter().map(|s| url_key(s.feed_url)).collect();
        keys.extend(
            subs.iter()
                .filter_map(|s| self.matching(s))
                .map(|f| url_key(&f.feed_url)),
        );
        keys
    }

    /// "More like what you read": unsubscribed feeds ranked by how much their
    /// tags and topic overlap with the catalog feeds you already follow,
    /// weighted by how much you star from each. Works without an LLM.
    pub fn suggestions(&self, subs: &[Subscribed<'_>], limit: usize) -> Vec<Suggestion<'_>> {
        let mut tag_weight: HashMap<&str, f64> = HashMap::new();
        let mut topic_weight: HashMap<&str, f64> = HashMap::new();
        for sub in subs {
            if let Some(f) = self.matching(sub) {
                #[allow(clippy::cast_precision_loss)]
                let weight = 1.0 + (sub.starred.min(20) as f64) * 0.25;
                for t in &f.tags {
                    *tag_weight.entry(t.as_str()).or_default() += weight;
                }
                *topic_weight.entry(f.topic.as_str()).or_default() += weight;
            }
        }
        let have = self.subscribed_keys(subs);
        let mut ranked: Vec<Suggestion<'_>> = self
            .feeds
            .iter()
            .filter(|f| !have.contains(&url_key(&f.feed_url)))
            .filter_map(|f| {
                let mut because: Vec<(&str, f64)> = f
                    .tags
                    .iter()
                    .filter_map(|t| tag_weight.get(t.as_str()).map(|w| (t.as_str(), *w)))
                    .collect();
                let score = because.iter().map(|(_, w)| w).sum::<f64>()
                    + 2.0 * topic_weight.get(f.topic.as_str()).copied().unwrap_or(0.0);
                if score <= 0.0 {
                    return None;
                }
                because.sort_by(|a, b| b.1.total_cmp(&a.1));
                Some(Suggestion {
                    feed: f,
                    score: (score * 10.0).round() / 10.0,
                    because: because
                        .into_iter()
                        .take(3)
                        .map(|(t, _)| t.to_owned())
                        .collect(),
                })
            })
            .collect();
        ranked.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.feed.title.cmp(&b.feed.title))
        });
        ranked.truncate(limit);
        ranked
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "version": 1, "updated": "2026-12-21",
      "topics": [{"id": "svelte", "title": "Svelte", "group": "Tech"},
                 {"id": "woodworking", "title": "Woodworking", "group": "Making"}],
      "feeds": [
        {"title": "Svelte Blog", "feed_url": "https://svelte.dev/blog/rss.xml", "site_url": "https://svelte.dev/blog",
         "topic": "svelte", "tags": ["svelte", "javascript", "web"], "language": "en", "description": "Official blog", "posts_per_week": 0.5},
        {"title": "Svelte Weekly", "feed_url": "https://example.com/sw.xml", "site_url": "https://example.com",
         "topic": "svelte", "tags": ["svelte", "newsletter"], "language": "en", "description": "News", "posts_per_week": 1},
        {"title": "JS Daily", "feed_url": "https://js.example/feed", "site_url": "https://js.example",
         "topic": "programming", "tags": ["javascript", "web"], "language": "en", "description": "JavaScript news", "posts_per_week": 20},
        {"title": "Plane Talk", "feed_url": "https://wood.example/rss", "site_url": "https://wood.example",
         "topic": "woodworking", "tags": ["woodworking", "hand-tools"], "language": "en", "description": "Hand tools", "posts_per_week": 2}
      ]}"#;

    #[test]
    fn bundled_catalog_is_valid() {
        let c = bundled();
        assert!(!c.feeds.is_empty());
        let topics: HashSet<&str> = c.topics.iter().map(|t| t.id.as_str()).collect();
        let mut urls = HashSet::new();
        for f in &c.feeds {
            assert!(
                topics.contains(f.topic.as_str()),
                "{} has unknown topic {}",
                f.title,
                f.topic
            );
            assert!(
                Url::parse(&f.feed_url).is_ok(),
                "{} has a bad feed URL",
                f.title
            );
            assert!(
                urls.insert(url_key(&f.feed_url)),
                "{} is listed twice",
                f.feed_url
            );
        }
    }

    #[test]
    fn search_by_topic_and_words() {
        let c = Catalog::parse(SAMPLE).unwrap();
        assert_eq!(c.search(Some("svelte"), None).len(), 2);
        assert_eq!(c.search(None, Some("hand TOOLS"))[0].title, "Plane Talk");
        assert!(c.search(Some("svelte"), Some("woodworking")).is_empty());
    }

    #[test]
    fn suggestions_follow_your_tags() {
        let c = Catalog::parse(SAMPLE).unwrap();
        // Subscribed to the Svelte blog over http with a trailing slash, and
        // stars a lot from it.
        let subs = [Subscribed {
            feed_url: "http://svelte.dev/blog/rss.xml/",
            site_url: None,
            starred: 8,
        }];
        let s = c.suggestions(&subs, 10);
        let titles: Vec<&str> = s.iter().map(|x| x.feed.title.as_str()).collect();
        assert_eq!(
            titles,
            ["Svelte Weekly", "JS Daily"],
            "same topic first; unrelated woodworking left out"
        );
        assert_eq!(s[0].because, ["svelte"]);
        assert!(!titles.contains(&"Svelte Blog"), "already subscribed");
    }
}
