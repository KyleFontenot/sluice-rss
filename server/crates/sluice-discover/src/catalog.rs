//! The Discover catalog: curated sources across many interests and source
//! types, the seed of the candidate pool. The data lives in
//! `server/catalog/discover.json` (checked by `check_discover.py`) and is
//! compiled in.

use std::collections::HashSet;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use sluice_channels::{ChannelConfig, ChannelKind, ChannelSpec, PodcastConfig};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Interest {
    pub id: String,
    pub title: String,
    pub group: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Source {
    pub id: String,
    pub title: String,
    /// The Sluice channel type it becomes (`rss`, `youtube`, `podcast`,
    /// `lemmy`, `mastodon`, `bluesky`, `hackernews`, `wikipedia`, `apod`).
    pub kind: String,
    /// What a user would type to add it.
    pub input: String,
    #[serde(default)]
    pub site_url: String,
    /// Interest ids, primary first.
    pub interests: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub posts_per_week: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Catalog {
    pub version: u32,
    pub updated: String,
    #[serde(default)]
    pub about: String,
    pub interests: Vec<Interest>,
    pub sources: Vec<Source>,
}

/// Organic sources (found through the user's channels) carry this interest.
pub const LINKED_INTEREST: &str = "linked";

static BUNDLED: LazyLock<Catalog> = LazyLock::new(|| {
    Catalog::parse(include_str!("../../../catalog/discover.json"))
        .expect("the bundled Discover catalog is valid (checked by tests)")
});

/// The catalog compiled into this build.
pub fn bundled() -> &'static Catalog {
    &BUNDLED
}

impl Catalog {
    pub fn parse(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    pub fn interest(&self, id: &str) -> Option<&Interest> {
        self.interests.iter().find(|i| i.id == id)
    }

    /// An interest's name, for people.
    pub fn label(&self, id: &str) -> String {
        if id == LINKED_INTEREST {
            return "sites your channels link to".to_owned();
        }
        self.interest(id)
            .map_or_else(|| id.replace('-', " "), |i| i.title.clone())
    }
}

/// A source type, plural, for sentences ("You enjoy podcasts").
pub fn kind_label(kind: &str) -> String {
    match kind {
        "rss" => "blogs and magazines",
        "website" => "websites",
        "youtube" => "YouTube channels",
        "podcast" => "podcasts",
        "lemmy" => "Lemmy communities",
        "mastodon" => "Mastodon accounts",
        "bluesky" => "Bluesky feeds",
        "hackernews" => "Hacker News",
        "wikipedia" => "Wikipedia’s daily picks",
        "apod" => "NASA’s picture of the day",
        "github" => "GitHub projects",
        other => other,
    }
    .to_owned()
}

/// The channel spec a source's input reads as, without the network, when
/// it reads as its declared kind. Plain feeds of podcasts become `podcast`
/// specs. Kinds that need ids looked up (Mastodon, Bluesky, Lemmy) still
/// need `sluice_channels::resolve` before fetching.
pub fn spec_for(source: &Source) -> Option<ChannelSpec> {
    let candidates = sluice_channels::recognize(&source.input);
    let kind: ChannelKind = source.kind.parse().ok()?;
    if kind == ChannelKind::Podcast {
        let url = candidates.iter().find_map(|c| match &c.spec.config {
            ChannelConfig::Rss(r) => Some(r.url.clone()),
            ChannelConfig::Podcast(p) => Some(p.url.clone()),
            _ => None,
        })?;
        return Some(ChannelSpec::new(ChannelConfig::Podcast(PodcastConfig {
            url,
            apple_id: None,
            spotify_id: None,
        })));
    }
    candidates
        .into_iter()
        .find(|c| c.spec.kind() == kind)
        .map(|c| c.spec)
}

/// Problems with a catalog: unknown interests, duplicates, inputs that don't
/// read as their kind. Empty when it is sound.
pub fn problems(c: &Catalog) -> Vec<String> {
    let mut out = Vec::new();
    let interests: HashSet<&str> = c.interests.iter().map(|i| i.id.as_str()).collect();
    let mut ids = HashSet::new();
    let mut inputs = HashSet::new();
    for s in &c.sources {
        if !ids.insert(s.id.as_str()) {
            out.push(format!("{} is listed twice", s.id));
        }
        if !inputs.insert(s.input.trim().to_lowercase()) {
            out.push(format!("{}: input {} is listed twice", s.id, s.input));
        }
        if s.interests.is_empty() {
            out.push(format!("{} has no interest", s.id));
        }
        for i in &s.interests {
            if !interests.contains(i.as_str()) {
                out.push(format!("{} has unknown interest {i}", s.id));
            }
        }
        if spec_for(s).is_none() {
            out.push(format!("{}: {} doesn't read as {}", s.id, s.input, s.kind));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_catalog_is_sound() {
        let c = bundled();
        assert!(c.sources.len() >= 100, "{} sources", c.sources.len());
        let p = problems(c);
        assert!(p.is_empty(), "{p:#?}");
    }

    #[test]
    fn inputs_read_as_their_kind() {
        let src = |kind: &str, input: &str| Source {
            id: "x".into(),
            title: "X".into(),
            kind: kind.into(),
            input: input.into(),
            site_url: String::new(),
            interests: vec!["x".into()],
            tags: vec![],
            description: String::new(),
            posts_per_week: 1.0,
        };
        let yt = spec_for(&src(
            "youtube",
            "https://www.youtube.com/channel/UCc_kMnhGSn3_ScEUCmBvGjw",
        ))
        .unwrap();
        assert_eq!(yt.kind(), ChannelKind::Youtube);
        let pod = spec_for(&src("podcast", "https://feeds.example.com/show.xml")).unwrap();
        assert_eq!(pod.kind(), ChannelKind::Podcast);
        assert_eq!(
            spec_for(&src("lemmy", "!woodworking@lemmy.ca"))
                .unwrap()
                .kind(),
            ChannelKind::Lemmy
        );
        assert_eq!(
            spec_for(&src("hackernews", "hn 300")).unwrap().kind(),
            ChannelKind::Hackernews
        );
        assert_eq!(
            spec_for(&src("apod", "apod")).unwrap().kind(),
            ChannelKind::Apod
        );
        assert!(spec_for(&src("youtube", "https://example.com/feed")).is_none());
        assert_eq!(kind_label("podcast"), "podcasts");
    }
}
