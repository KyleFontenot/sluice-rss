//! Finding channels by name ("The Verge", "woodworking") in free, keyless
//! public directories. Only the query is sent.
//!
//! Sources, queried concurrently (each failure is ignored):
//! - Bluesky `public.api.bsky.app/xrpc/app.bsky.actor.searchActors` → accounts;
//! - Mastodon `mastodon.social/api/v2/search` → accounts (with follower
//!   counts) and hashtags (with weekly use); v1 account search needs auth;
//! - Lemmy `lemmy.world` and `lemmy.ml` `/api/v3/search?type_=Communities`
//!   → communities (with subscriber counts), each on its home instance,
//!   found once even when both directories know it;
//! - iTunes `itunes.apple.com/search?entity=podcast` → podcast feeds (Apple
//!   allows roughly 20 calls a minute);
//! - unverified guesses, no network: `!<name>@lemmy.world` and
//!   `https://<name>.com/`.
//!
//! Not used: Feedly's search (its API terms forbid this use), Reddit
//! (closed to Sluice, see [`crate::ChannelKind::unsupported`]), YouTube
//! search (scraping, fragile).
//!
//! Results are ranked by `ln(1 + followers)` plus a bonus when the title or
//! handle matches the query exactly; guesses come last.

use serde::Deserialize;
use serde_json::Value;

use crate::http::{self, enc, html_to_text};
use crate::lemmy;
use crate::recognize::recognize;
use crate::{
    BlueskyConfig, BlueskyTarget, Candidate, ChannelConfig, ChannelSpec, Confidence,
    MastodonConfig, MastodonTarget, PodcastConfig, SearchResult,
};

const MASTODON_DIRECTORY: &str = "mastodon.social";

/// Searches public directories for channels matching `query`, best first.
pub async fn search(query: &str, http: &reqwest::Client) -> Vec<SearchResult> {
    let query = query.trim();
    // `!woodworking` (a Lemmy community without its instance) searches by name.
    let query = query.strip_prefix('!').unwrap_or(query).trim();
    if query.is_empty() {
        return Vec::new();
    }
    let q = enc(query);
    let bsky =
        format!("https://public.api.bsky.app/xrpc/app.bsky.actor.searchActors?q={q}&limit=5");
    let masto = format!("https://{MASTODON_DIRECTORY}/api/v2/search?q={q}&limit=5");
    let itunes = format!("https://itunes.apple.com/search?term={q}&entity=podcast&limit=5");
    let (bsky, masto, itunes, lemmy) = tokio::join!(
        http::get_body(http, &bsky, http::ACCEPT_JSON),
        http::get_body(http, &masto, http::ACCEPT_JSON),
        http::get_body(http, &itunes, http::ACCEPT_JSON),
        lemmy_communities(query, http),
    );
    let mut results = lemmy;
    if let Ok(b) = bsky {
        results.extend(bluesky_actors(&b.bytes));
    }
    if let Ok(b) = masto {
        results.extend(mastodon_search(&b.bytes, MASTODON_DIRECTORY));
    }
    if let Ok(b) = itunes {
        results.extend(itunes_podcasts(&b.bytes));
    }
    rank(query, results)
}

/// Lemmy communities matching `query`, from both directory instances.
pub async fn lemmy_communities(query: &str, http: &reqwest::Client) -> Vec<SearchResult> {
    let query = query.trim().trim_start_matches('!');
    let one = |instance: &'static str| async move {
        match http::get_body(http, &lemmy::search_url(instance, query), http::ACCEPT_JSON).await {
            Ok(b) if !b.looks_like_html() => lemmy::search_communities(&b.bytes, instance),
            _ => Vec::new(),
        }
    };
    let [first, second] = lemmy::DIRECTORIES;
    let (a, b) = tokio::join!(one(first), one(second));
    let mut out: Vec<SearchResult> = Vec::new();
    for r in a.into_iter().chain(b) {
        match out
            .iter_mut()
            .find(|o| o.candidate.spec.config == r.candidate.spec.config)
        {
            // Instances count the subscribers they know of; keep the larger.
            Some(o) => o.followers = o.followers.max(r.followers),
            None => out.push(r),
        }
    }
    out
}

/// Orders directory results, then appends the no-network guesses.
pub fn rank(query: &str, mut results: Vec<SearchResult>) -> Vec<SearchResult> {
    let norm = |s: &str| {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let q = norm(query.trim_start_matches('!'));
    let weight = |r: &SearchResult| {
        let exact = norm(&r.title) == q
            || r.candidate
                .spec
                .title
                .as_deref()
                .is_some_and(|t| norm(t.split('.').next().unwrap_or(t)) == q);
        let base = match r.followers {
            Some(f) => (f as f64).ln_1p(),
            None => 3.0,
        };
        base + if exact { 5.0 } else { 0.0 }
    };
    results.sort_by(|a, b| {
        weight(b)
            .partial_cmp(&weight(a))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    for c in recognize(query) {
        if c.confidence == Confidence::Guess
            && results
                .iter()
                .all(|r| r.candidate.spec.config != c.spec.config)
        {
            results.push(SearchResult {
                title: c.spec.title.clone().unwrap_or_else(|| c.label.clone()),
                description: Some(format!("{} (unverified guess)", c.label)),
                site_url: None,
                icon_url: None,
                followers: None,
                source: "guess".into(),
                candidate: c,
            });
        }
    }
    results
}

fn candidate(config: ChannelConfig, title: &str, label: String) -> Candidate {
    let mut spec = ChannelSpec::new(config);
    spec.title = Some(title.to_owned());
    Candidate {
        spec,
        label,
        confidence: Confidence::Medium,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Actor {
    did: String,
    handle: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    avatar: Option<String>,
    #[serde(default)]
    followers_count: Option<u64>,
}

/// Parses `app.bsky.actor.searchActors` / `searchActorsTypeahead`.
pub fn bluesky_actors(json: &[u8]) -> Vec<SearchResult> {
    #[derive(Deserialize)]
    struct Resp {
        actors: Vec<Actor>,
    }
    let Ok(resp) = serde_json::from_slice::<Resp>(json) else {
        return Vec::new();
    };
    resp.actors
        .into_iter()
        .map(|a| {
            let title = a
                .display_name
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| a.handle.clone());
            let config = ChannelConfig::Bluesky(BlueskyConfig {
                target: BlueskyTarget::Account {
                    actor: a.did.clone(),
                    handle: Some(a.handle.clone()),
                },
                min_score: None,
            });
            let mut candidate = candidate(config, &a.handle, format!("Bluesky @{}", a.handle));
            candidate.spec.title = Some(a.handle.clone());
            SearchResult {
                candidate,
                title,
                description: a.description.filter(|d| !d.trim().is_empty()),
                site_url: Some(format!("https://bsky.app/profile/{}", a.handle)),
                icon_url: a.avatar,
                followers: a.followers_count,
                source: "bluesky".into(),
            }
        })
        .collect()
}

/// Parses Mastodon `/api/v2/search` from `instance`: accounts (groups, such
/// as Lemmy communities, are skipped) and hashtags.
pub fn mastodon_search(json: &[u8], instance: &str) -> Vec<SearchResult> {
    let Ok(doc) = serde_json::from_slice::<Value>(json) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for a in doc
        .get("accounts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Ok(acc) = serde_json::from_value::<crate::mastodon::Account>(a.clone()) else {
            continue;
        };
        if acc.group {
            continue;
        }
        let (user, host) = match acc.acct.split_once('@') {
            Some((u, h)) => (u.to_owned(), h.to_owned()),
            None => (acc.username.clone(), instance.to_owned()),
        };
        // The id is only valid on the directory instance.
        let id = (host == instance).then(|| acc.id.clone());
        let handle = format!("@{user}@{host}");
        let config = ChannelConfig::Mastodon(MastodonConfig {
            instance: host,
            target: MastodonTarget::Account { username: user, id },
            min_score: None,
        });
        let title = if acc.display_name.trim().is_empty() {
            handle.clone()
        } else {
            acc.display_name.trim().to_owned()
        };
        out.push(SearchResult {
            candidate: candidate(config, &handle, format!("Mastodon {handle}")),
            title,
            description: acc
                .note
                .as_deref()
                .map(html_to_text)
                .filter(|n| !n.is_empty()),
            site_url: acc.url,
            icon_url: acc.avatar,
            followers: acc.followers_count,
            source: "mastodon".into(),
        });
    }
    for h in doc
        .get("hashtags")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(name) = h.get("name").and_then(Value::as_str) else {
            continue;
        };
        let uses: u64 = h
            .get("history")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|d| d.get("uses").and_then(Value::as_str)?.parse::<u64>().ok())
            .sum();
        let config = ChannelConfig::Mastodon(MastodonConfig {
            instance: instance.to_owned(),
            target: MastodonTarget::Hashtag {
                tag: name.to_owned(),
            },
            min_score: None,
        });
        let label = format!("#{name} on {instance}");
        out.push(SearchResult {
            candidate: candidate(config, &label, label.clone()),
            title: format!("#{name}"),
            description: Some(format!("{uses} posts this week on {instance}")),
            site_url: h.get("url").and_then(Value::as_str).map(str::to_owned),
            icon_url: None,
            followers: None,
            source: "mastodon".into(),
        });
    }
    out
}

/// Parses an iTunes Search API response for podcasts: each is an `rss`
/// channel (or a more specific kind if the feed URL is recognised).
pub fn itunes_podcasts(json: &[u8]) -> Vec<SearchResult> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Item {
        #[serde(default)]
        collection_name: Option<String>,
        #[serde(default)]
        artist_name: Option<String>,
        #[serde(default)]
        feed_url: Option<String>,
        #[serde(default)]
        artwork_url100: Option<String>,
        #[serde(default)]
        collection_view_url: Option<String>,
        #[serde(default)]
        primary_genre_name: Option<String>,
        #[serde(default)]
        collection_id: Option<u64>,
        #[serde(default)]
        artwork_url600: Option<String>,
    }
    #[derive(Deserialize)]
    struct Resp {
        results: Vec<Item>,
    }
    let Ok(resp) = serde_json::from_slice::<Resp>(json) else {
        return Vec::new();
    };
    resp.results
        .into_iter()
        .filter_map(|i| {
            let feed = i.feed_url.filter(|f| f.starts_with("http"))?;
            let title = i.collection_name.unwrap_or_else(|| feed.clone());
            let candidate = candidate(
                ChannelConfig::Podcast(PodcastConfig {
                    url: feed.clone(),
                    apple_id: i.collection_id.map(|id| id.to_string()),
                    spotify_id: None,
                }),
                &title,
                format!("Podcast feed {feed}"),
            );
            let mut candidate = candidate;
            candidate.spec.title = Some(title.clone());
            candidate.label = format!("Podcast: {title}");
            let description = match (i.artist_name, i.primary_genre_name) {
                (Some(a), Some(g)) => Some(format!("{a} · {g} podcast")),
                (Some(a), None) => Some(format!("{a} · podcast")),
                (None, g) => g.map(|g| format!("{g} podcast")),
            };
            Some(SearchResult {
                candidate,
                title,
                description,
                site_url: i.collection_view_url,
                icon_url: i.artwork_url100.or(i.artwork_url600),
                followers: None,
                source: "itunes".into(),
            })
        })
        .collect()
}
