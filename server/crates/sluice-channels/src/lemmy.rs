//! Lemmy communities and users, through Lemmy's public HTTP API v3 (no
//! account needed).
//!
//! - community: `GET /api/v3/community?name={name}` (in `resolve`) →
//!   `GET /api/v3/post/list?community_name={name}&sort={Sort}&limit=50`
//! - user: `GET /api/v3/user?username={name}&sort={Sort}&limit=50`, whose
//!   `posts` are the user's submissions
//! - search: `GET /api/v3/search?q={q}&type_=Communities&listing_type=All&sort=TopAll`
//!
//! Every major instance (lemmy.world, lemmy.ml, sh.itjust.works,
//! programming.dev, lemmy.zip, lemmy.ca, feddit.org...) runs Lemmy 0.19,
//! which only has `/api/v3` (`/api/v4` answers 404 there as of December
//! 2026). Lemmy 1.0 introduces `/api/v4` and keeps serving v3 for existing
//! clients, so v3 is the one version that reaches every server today.
//!
//! Names federate: `woodworking@lemmy.ca` can be read through any instance
//! that knows it, but its home instance has every post and the real
//! counts, so `resolve` moves a community (or user) to its home instance
//! when that answers the API, and otherwise keeps reading it through the
//! instance it was found on as `name@home`.
//!
//! Each poll returns the posts of the configured listing (default `Hot`;
//! `TopDay` with a `min_score`) with their current scores. With a
//! `min_score`, the newest 50 posts (those of the last 7 days) are
//! re-checked as well, so a post is emitted on the first poll after it
//! crosses the threshold, even in a quiet community whose day's top list
//! is short. Engagement is the post's
//! score (upvotes − downvotes). Posts marked NSFW, and every post of an
//! NSFW community, are dropped unless the config sets `include_nsfw`;
//! pinned (featured) posts are skipped, as they're moderator notices.
//!
//! Lemmy posts have titles, so they are not social posts: a link post's
//! entry links to the article (with the Lemmy post as `comments_url`), and
//! one with little text of its own is "thin", so Sluice fetches the article
//! as for Hacker News. Image posts and text posts link to the Lemmy post.

use serde::Deserialize;

use crate::feed::parse_time;
use crate::http::{self, enc, escape_html, html_to_text};
use crate::{
    Candidate, ChannelConfig, ChannelError, ChannelSpec, Confidence, FetchOutcome, FetchState,
    FetchedPost, LemmyConfig, LemmySort, LemmyTarget, SearchResult,
};

/// Posts asked for per listing (Lemmy allows up to 50).
pub(crate) const LIMIT: u32 = 50;

/// Large, general instances: Lemmy hosts recognised without a probe (an
/// `@user@host` there is a Lemmy user, not a Mastodon account), and where
/// a bare `!community` is looked for.
pub(crate) const KNOWN_LEMMY: &[&str] = &[
    "lemmy.world",
    "lemmy.ml",
    "sh.itjust.works",
    "programming.dev",
    "lemmy.zip",
    "lemmy.ca",
    "lemmy.dbzer0.com",
    "feddit.org",
    "beehaw.org",
    "lemmy.blahaj.zone",
    "discuss.tchncs.de",
    "lemmy.sdf.org",
    "slrpnk.net",
    "sopuli.xyz",
    "lemmy.today",
    "reddthat.com",
    "aussie.zone",
    "startrek.website",
    "infosec.pub",
    "midwest.social",
    "lemmy.one",
    "feddit.nl",
    "feddit.it",
    "jlai.lu",
    "mander.xyz",
    "lemmings.world",
    "ttrpg.network",
    "lemmy.eco.br",
    "hexbear.net",
    "lemmygrad.ml",
];

/// Instances searched for communities by name (concurrently).
pub(crate) const DIRECTORIES: [&str; 2] = ["lemmy.world", "lemmy.ml"];

/// Where a bare `!community` is guessed to live, most likely first.
pub(crate) const GUESS_INSTANCES: &[&str] = &["lemmy.world", "lemmy.ml", "sh.itjust.works"];

pub(crate) fn is_known(host: &str) -> bool {
    KNOWN_LEMMY.contains(&host)
}

/// A community or user name: letters, digits and `_` (Lemmy's rule).
pub(crate) fn is_name(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[derive(Debug, Deserialize)]
struct PostList {
    #[serde(default)]
    posts: Vec<PostView>,
}

#[derive(Debug, Deserialize)]
struct PostView {
    post: Post,
    creator: Person,
    community: Community,
    counts: PostCounts,
}

#[derive(Debug, Deserialize)]
struct Post {
    id: i64,
    name: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    body: Option<String>,
    published: String,
    #[serde(default)]
    nsfw: bool,
    #[serde(default)]
    removed: bool,
    #[serde(default)]
    deleted: bool,
    #[serde(default)]
    thumbnail_url: Option<String>,
    #[serde(default)]
    ap_id: Option<String>,
    #[serde(default)]
    url_content_type: Option<String>,
    #[serde(default)]
    alt_text: Option<String>,
    #[serde(default)]
    featured_community: bool,
    #[serde(default)]
    featured_local: bool,
}

#[derive(Debug, Deserialize)]
struct Person {
    name: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    avatar: Option<String>,
    #[serde(default)]
    actor_id: Option<String>,
}

impl Person {
    /// `@name@home-instance`.
    fn handle(&self, fallback_host: &str) -> String {
        let host = self
            .actor_id
            .as_deref()
            .and_then(host_of)
            .unwrap_or_else(|| fallback_host.to_owned());
        format!("@{}@{host}", self.name)
    }

    fn display(&self) -> String {
        self.display_name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or(&self.name)
            .to_owned()
    }
}

#[derive(Debug, Deserialize)]
struct Community {
    name: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    actor_id: Option<String>,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    nsfw: bool,
    #[serde(default)]
    removed: bool,
    #[serde(default)]
    deleted: bool,
}

#[derive(Debug, Deserialize)]
struct PostCounts {
    #[serde(default)]
    score: i64,
    #[serde(default)]
    comments: i64,
}

#[derive(Debug, Deserialize)]
struct CommunityResponse {
    community_view: CommunityView,
}

#[derive(Debug, Deserialize)]
struct CommunityView {
    community: Community,
    #[serde(default)]
    counts: Option<CommunityCounts>,
}

#[derive(Debug, Deserialize)]
struct CommunityCounts {
    #[serde(default)]
    subscribers: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct UserResponse {
    person_view: PersonView,
}

#[derive(Debug, Deserialize)]
struct PersonView {
    person: Person,
}

fn host_of(url: &str) -> Option<String> {
    url::Url::parse(url)
        .ok()?
        .host_str()
        .map(str::to_ascii_lowercase)
}

/// Which posts [`parse_posts`] keeps.
#[derive(Debug, Clone, Copy, Default)]
pub struct Filter {
    pub min_score: Option<i64>,
    pub include_nsfw: bool,
}

impl From<&LemmyConfig> for Filter {
    fn from(c: &LemmyConfig) -> Self {
        Self {
            min_score: c.min_score,
            include_nsfw: c.include_nsfw,
        }
    }
}

/// Parses a post listing (`/api/v3/post/list`, or the `posts` of
/// `/api/v3/user`) fetched from `instance`.
pub fn parse_posts(
    json: &[u8],
    instance: &str,
    filter: Filter,
) -> Result<Vec<FetchedPost>, ChannelError> {
    let list: PostList =
        serde_json::from_slice(json).map_err(|e| ChannelError::Parse(e.to_string()))?;
    Ok(list
        .posts
        .into_iter()
        .filter(|v| {
            !v.post.removed
                && !v.post.deleted
                && !v.post.featured_community
                && !v.post.featured_local
                && (filter.include_nsfw || !(v.post.nsfw || v.community.nsfw))
                && filter.min_score.is_none_or(|m| v.counts.score >= m)
        })
        .map(|v| convert(v, instance))
        .collect())
}

fn is_http(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

fn is_image(url: &str, content_type: Option<&str>) -> bool {
    if content_type.is_some_and(|t| t.starts_with("image/")) {
        return true;
    }
    let path = url::Url::parse(url)
        .map(|u| u.path().to_ascii_lowercase())
        .unwrap_or_default();
    [".jpg", ".jpeg", ".png", ".gif", ".webp", ".avif"]
        .iter()
        .any(|ext| path.ends_with(ext))
}

fn convert(v: PostView, instance: &str) -> FetchedPost {
    let p = v.post;
    let page = format!("https://{instance}/post/{}", p.id);
    let link = p.url.clone().filter(|u| !u.trim().is_empty());
    let image_post = link
        .as_deref()
        .is_some_and(|u| is_http(u) && is_image(u, p.url_content_type.as_deref()));
    let url = match &link {
        Some(u) if is_http(u) && !image_post => u.clone(),
        _ => page.clone(),
    };
    let guid = p
        .ap_id
        .clone()
        .filter(|a| is_http(a))
        .unwrap_or_else(|| format!("lemmy:{instance}:{}", p.id));
    let mut post = FetchedPost::new(guid, url);
    post.title = Some(p.name.clone());
    post.author = Some(v.creator.display());
    post.author_handle = Some(v.creator.handle(instance));
    post.author_avatar = v.creator.avatar.clone().filter(|a| is_http(a));
    post.published = parse_lemmy_time(&p.published);
    post.comments_url = Some(page.clone());
    post.comments = u64::try_from(v.counts.comments).ok();

    let mut html = String::new();
    if image_post && let Some(src) = &link {
        html.push_str(&format!(
            r#"<p><img src="{}" alt="{}"></p>"#,
            escape_html(src),
            escape_html(p.alt_text.as_deref().unwrap_or(""))
        ));
    }
    if let Some(body) = p.body.as_deref().filter(|b| !b.trim().is_empty()) {
        html.push_str(&markdown_to_html(body));
    }
    if let Some(u) = &link
        && !image_post
    {
        // A magnet or other non-web link: a label, not a wall of hash.
        let label = if is_http(u) {
            escape_html(u)
        } else if u.starts_with("magnet:") {
            "Magnet link".to_string()
        } else {
            "Link".to_string()
        };
        html.push_str(&format!(
            r#"<p><a href="{}">{label}</a></p>"#,
            escape_html(u)
        ));
    }
    html.push_str(&format!(
        r#"<p><a href="{}">{} points, {} comments</a></p>"#,
        escape_html(&page),
        v.counts.score,
        v.counts.comments
    ));
    post.content_html = Some(html);
    post.image = if image_post {
        link.clone()
    } else {
        p.thumbnail_url.clone().filter(|t| is_http(t))
    };
    // Scores can go below zero; engagement is the raw score.
    post.with_engagement(v.counts.score as f64)
}

/// Lemmy 0.19 writes `…Z`; 0.18 wrote naive UTC times.
fn parse_lemmy_time(s: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    parse_time(s).or_else(|| {
        chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
            .ok()
            .map(|n| n.and_utc())
    })
}

/// Lemmy's markdown as HTML. Raw HTML isn't Lemmy markdown: it is shown as
/// text (and the result is sanitised downstream anyway).
pub(crate) fn markdown_to_html(md: &str) -> String {
    use pulldown_cmark::{Event, Options, Parser, html};
    let mut options = Options::empty();
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TABLES);
    let events = Parser::new_ext(md, options).map(|e| match e {
        Event::Html(h) | Event::InlineHtml(h) => Event::Text(h),
        other => other,
    });
    let mut out = String::new();
    html::push_html(&mut out, events);
    out
}

/// The home instance and bare name of a target (`name@host` or `name` on
/// `instance`).
pub(crate) fn split_name<'a>(name: &'a str, instance: &'a str) -> (&'a str, &'a str) {
    match name.split_once('@') {
        Some((bare, host)) => (bare, host),
        None => (name, instance),
    }
}

fn base(instance: &str) -> String {
    format!("https://{}", instance.trim_end_matches('/'))
}

/// A listing URL with `sort`.
pub(crate) fn listing_url(c: &LemmyConfig, sort: LemmySort) -> String {
    let b = base(&c.instance);
    let s = sort.api_value();
    match &c.target {
        LemmyTarget::Community { name } => format!(
            "{b}/api/v3/post/list?community_name={}&sort={s}&limit={LIMIT}",
            enc(name)
        ),
        LemmyTarget::User { name } => format!(
            "{b}/api/v3/user?username={}&sort={s}&limit={LIMIT}",
            enc(name)
        ),
    }
}

/// The URLs a poll reads: the configured listing, plus the newest posts
/// when a threshold needs re-checking (see the module docs).
pub(crate) fn urls(c: &LemmyConfig) -> Vec<String> {
    let sort = c.effective_sort();
    let mut out = vec![listing_url(c, sort)];
    if c.min_score.is_some() && sort != LemmySort::New {
        out.push(listing_url(c, LemmySort::New));
    }
    out
}

/// The channel's page on its instance.
pub(crate) fn site_url(c: &LemmyConfig) -> String {
    match &c.target {
        LemmyTarget::Community { name } => format!("{}/c/{name}", base(&c.instance)),
        LemmyTarget::User { name } => format!("{}/u/{name}", base(&c.instance)),
    }
}

/// `woodworking` → `Woodworking`, `beginner_woodworking` → `Beginner woodworking`.
fn pretty(name: &str) -> String {
    let spaced = name.replace('_', " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The title Sluice gives a community channel: "Woodworking on lemmy.ca",
/// "… (50+ points)" with a threshold. Users are titled from their profile.
pub(crate) fn title(c: &LemmyConfig) -> Option<String> {
    match &c.target {
        LemmyTarget::Community { name } => {
            let (bare, host) = split_name(name, &c.instance);
            let base = format!("{} on {host}", pretty(bare));
            Some(match c.min_score {
                Some(n) => format!("{base} ({n}+ points)"),
                None => base,
            })
        }
        LemmyTarget::User { .. } => None,
    }
}

/// `!name@host` / `@name@host` for labels.
pub(crate) fn address(c: &LemmyConfig) -> String {
    let (bare, host) = split_name(c.target.name(), &c.instance);
    match &c.target {
        LemmyTarget::Community { .. } => format!("!{bare}@{host}"),
        LemmyTarget::User { .. } => format!("@{bare}@{host}"),
    }
}

/// A Lemmy server answered with something that isn't its API.
fn not_lemmy(instance: &str) -> ChannelError {
    ChannelError::NotFound(format!(
        "{instance} doesn't answer as a Lemmy server (API v3)"
    ))
}

async fn get_api(
    http: &reqwest::Client,
    url: &str,
    instance: &str,
) -> Result<Vec<u8>, ChannelError> {
    let body = http::get_body(http, url, http::ACCEPT_JSON).await?;
    if body.looks_like_html() {
        return Err(not_lemmy(instance));
    }
    Ok(body.bytes)
}

async fn community(
    http: &reqwest::Client,
    instance: &str,
    name: &str,
) -> Result<CommunityView, ChannelError> {
    let url = format!("{}/api/v3/community?name={}", base(instance), enc(name));
    let bytes = get_api(http, &url, instance).await.map_err(|e| match e {
        ChannelError::Status { status: 404, .. } | ChannelError::Status { status: 400, .. } => {
            ChannelError::NotFound(format!("Lemmy community !{name} on {instance}"))
        }
        other => other,
    })?;
    let r: CommunityResponse = serde_json::from_slice(&bytes).map_err(|_| not_lemmy(instance))?;
    Ok(r.community_view)
}

async fn person(
    http: &reqwest::Client,
    instance: &str,
    name: &str,
) -> Result<Person, ChannelError> {
    let url = format!(
        "{}/api/v3/user?username={}&limit=1",
        base(instance),
        enc(name)
    );
    let bytes = get_api(http, &url, instance).await.map_err(|e| match e {
        ChannelError::Status { status: 404, .. } | ChannelError::Status { status: 400, .. } => {
            ChannelError::NotFound(format!("Lemmy user @{name} on {instance}"))
        }
        other => other,
    })?;
    let r: UserResponse = serde_json::from_slice(&bytes).map_err(|_| not_lemmy(instance))?;
    Ok(r.person_view.person)
}

/// Looks the community or user up, moving it to its home instance when
/// that answers (see the module docs).
pub(crate) async fn resolve(
    http: &reqwest::Client,
    c: &LemmyConfig,
) -> Result<ChannelSpec, ChannelError> {
    let mut config = c.clone();
    config.instance = config.instance.trim().to_ascii_lowercase();
    // `name@instance` read through `instance` is just `name`.
    let (bare, host) = split_name(c.target.name(), &config.instance);
    let (bare, host) = (bare.to_owned(), host.to_ascii_lowercase());
    let read_through = config.instance.clone();
    let (icon_url, spec_title) = match &c.target {
        LemmyTarget::Community { .. } => {
            // Try the home instance first: it has every post.
            let (view, instance, name) = match community(http, &host, &bare).await {
                Ok(v) => (v, host.clone(), bare.clone()),
                Err(home_err) if host != read_through => {
                    match community(http, &read_through, &format!("{bare}@{host}")).await {
                        Ok(v) => (v, read_through.clone(), format!("{bare}@{host}")),
                        Err(_) => return Err(home_err),
                    }
                }
                Err(e) => return Err(e),
            };
            let community = view.community;
            if community.removed || community.deleted {
                return Err(ChannelError::NotFound(format!(
                    "Lemmy community !{bare}@{host} (removed)"
                )));
            }
            // A community found through another instance lives elsewhere.
            let home = community.actor_id.as_deref().and_then(host_of);
            let (instance, name) = match home {
                Some(home) if home != instance && !name.contains('@') => {
                    match self::community(http, &home, &community.name).await {
                        Ok(_) => (home, community.name.clone()),
                        Err(_) => (instance, format!("{}@{home}", community.name)),
                    }
                }
                _ => (instance, name),
            };
            config.instance = instance;
            config.target = LemmyTarget::Community {
                name: name.to_ascii_lowercase(),
            };
            (community.icon.filter(|i| is_http(i)), None)
        }
        LemmyTarget::User { .. } => {
            let (p, instance, name) = match person(http, &host, &bare).await {
                Ok(p) => (p, host.clone(), bare.clone()),
                Err(home_err) if host != read_through => {
                    match person(http, &read_through, &format!("{bare}@{host}")).await {
                        Ok(p) => (p, read_through.clone(), format!("{bare}@{host}")),
                        Err(_) => return Err(home_err),
                    }
                }
                Err(e) => return Err(e),
            };
            let spec_title = match p.display_name.as_deref().map(str::trim) {
                Some(d) if !d.is_empty() => format!("{d} ({})", p.handle(&instance)),
                _ => p.handle(&instance),
            };
            config.instance = instance;
            config.target = LemmyTarget::User { name };
            (p.avatar.filter(|a| is_http(a)), Some(spec_title))
        }
    };
    Ok(ChannelSpec {
        fetch_url: urls(&config).into_iter().next(),
        title: title(&config).or(spec_title),
        site_url: Some(site_url(&config)),
        icon_url,
        config: ChannelConfig::Lemmy(config),
    })
}

pub(crate) async fn fetch(
    http: &reqwest::Client,
    c: &LemmyConfig,
) -> Result<FetchOutcome, ChannelError> {
    let filter = Filter::from(c);
    let mut posts: Vec<FetchedPost> = Vec::new();
    for (i, url) in urls(c).iter().enumerate() {
        let bytes = match get_api(http, url, &c.instance).await {
            Ok(b) => b,
            Err(ChannelError::Status { status: 404, .. }) => {
                return Err(ChannelError::NotFound(format!(
                    "{} on {}",
                    address(c),
                    c.instance
                )));
            }
            // The re-check of the newest posts is a bonus.
            Err(_) if i > 0 => continue,
            Err(e) => return Err(e),
        };
        let parsed = parse_posts(&bytes, &c.instance, filter)?;
        let parsed = if i > 0 {
            recent(parsed, chrono::Utc::now())
        } else {
            parsed
        };
        for post in parsed {
            if posts.iter().all(|p| p.guid != post.guid) {
                posts.push(post);
            }
        }
    }
    Ok(FetchOutcome::posts(posts, FetchState::default()))
}

/// How far back the re-check of the newest posts reaches: in a quiet
/// community the newest 50 posts go back months, and those aren't news.
pub(crate) const RECHECK_DAYS: i64 = 7;

/// The posts of the re-check window (published in the last
/// [`RECHECK_DAYS`] days, or undated).
pub(crate) fn recent(
    posts: Vec<FetchedPost>,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<FetchedPost> {
    let since = now - chrono::Duration::days(RECHECK_DAYS);
    posts
        .into_iter()
        .filter(|p| p.published.is_none_or(|d| d >= since))
        .collect()
}

// ---- search --------------------------------------------------------------------

/// The URL searching `instance` for communities matching `query`.
pub(crate) fn search_url(instance: &str, query: &str) -> String {
    format!(
        "{}/api/v3/search?q={}&type_=Communities&listing_type=All&sort=TopAll&limit=8",
        base(instance),
        enc(query)
    )
}

/// Parses `/api/v3/search?type_=Communities` from `instance`: each
/// community becomes a channel on its home instance. NSFW, removed and
/// deleted communities are left out.
pub fn search_communities(json: &[u8], instance: &str) -> Vec<SearchResult> {
    #[derive(Deserialize)]
    struct Resp {
        #[serde(default)]
        communities: Vec<CommunityView>,
    }
    let Ok(resp) = serde_json::from_slice::<Resp>(json) else {
        return Vec::new();
    };
    resp.communities
        .into_iter()
        .filter(|v| !v.community.nsfw && !v.community.removed && !v.community.deleted)
        .filter(|v| is_name(&v.community.name))
        .map(|v| {
            let c = v.community;
            let home = c
                .actor_id
                .as_deref()
                .and_then(host_of)
                .unwrap_or_else(|| instance.to_owned());
            let config = LemmyConfig {
                instance: home.clone(),
                target: LemmyTarget::Community {
                    name: c.name.to_ascii_lowercase(),
                },
                sort: None,
                min_score: None,
                include_nsfw: false,
            };
            let label = format!("Lemmy community {}", address(&config));
            let mut spec = ChannelSpec::new(ChannelConfig::Lemmy(config.clone()));
            spec.title = title(&config);
            spec.site_url = Some(site_url(&config));
            spec.icon_url = c.icon.clone().filter(|i| is_http(i));
            let description = c
                .description
                .as_deref()
                .map(|d| html_to_text(&markdown_to_html(d)))
                .filter(|d| !d.is_empty())
                .map(|d| shorten(&d, 200));
            SearchResult {
                candidate: Candidate {
                    spec,
                    label,
                    confidence: Confidence::Medium,
                },
                title: if c.title.trim().is_empty() {
                    address(&config)
                } else {
                    format!("{} ({})", c.title.trim(), address(&config))
                },
                description,
                site_url: c.actor_id.clone(),
                icon_url: c.icon.filter(|i| is_http(i)),
                followers: v.counts.and_then(|n| n.subscribers),
                source: "lemmy".into(),
            }
        })
        .collect()
}

fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let cut: String = text.chars().take(max).collect();
    let cut = cut.rsplit_once(' ').map_or(cut.as_str(), |(a, _)| a);
    format!("{}…", cut.trim_end_matches([',', '.', ';', ':']))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(min: Option<i64>, sort: Option<LemmySort>) -> LemmyConfig {
        LemmyConfig {
            instance: "lemmy.ca".into(),
            target: LemmyTarget::Community {
                name: "woodworking".into(),
            },
            sort,
            min_score: min,
            include_nsfw: false,
        }
    }

    #[test]
    fn listing_urls_and_threshold_window() {
        assert_eq!(
            urls(&cfg(None, None)),
            vec!["https://lemmy.ca/api/v3/post/list?community_name=woodworking&sort=Hot&limit=50"]
        );
        // A threshold reads the day's top and re-checks the newest posts.
        assert_eq!(
            urls(&cfg(Some(50), None)),
            vec![
                "https://lemmy.ca/api/v3/post/list?community_name=woodworking&sort=TopDay&limit=50",
                "https://lemmy.ca/api/v3/post/list?community_name=woodworking&sort=New&limit=50",
            ]
        );
        assert_eq!(urls(&cfg(Some(50), Some(LemmySort::New))).len(), 1);
        assert!(urls(&cfg(Some(50), Some(LemmySort::TopWeek)))[0].contains("sort=TopWeek"));
        let user = LemmyConfig {
            instance: "lemmy.ml".into(),
            target: LemmyTarget::User {
                name: "dessalines".into(),
            },
            sort: Some(LemmySort::New),
            min_score: None,
            include_nsfw: false,
        };
        assert_eq!(
            urls(&user),
            vec!["https://lemmy.ml/api/v3/user?username=dessalines&sort=New&limit=50"]
        );
    }

    #[test]
    fn recheck_window_is_a_week() {
        let now = chrono::Utc::now();
        let at = |days: i64| {
            let mut p = FetchedPost::new(format!("g{days}"), "https://x/");
            p.published = Some(now - chrono::Duration::days(days));
            p
        };
        let kept: Vec<String> = recent(vec![at(1), at(6), at(8), at(90)], now)
            .into_iter()
            .map(|p| p.guid)
            .collect();
        assert_eq!(kept, vec!["g1", "g6"]);
    }

    #[test]
    fn titles() {
        assert_eq!(
            title(&cfg(None, None)).as_deref(),
            Some("Woodworking on lemmy.ca")
        );
        assert_eq!(
            title(&cfg(Some(50), None)).as_deref(),
            Some("Woodworking on lemmy.ca (50+ points)")
        );
        let mut c = cfg(None, None);
        c.instance = "lemmy.world".into();
        c.target = LemmyTarget::Community {
            name: "beginner_woodworking@lemmy.ml".into(),
        };
        assert_eq!(
            title(&c).as_deref(),
            Some("Beginner woodworking on lemmy.ml")
        );
        assert_eq!(address(&c), "!beginner_woodworking@lemmy.ml");
    }

    #[test]
    fn markdown() {
        let html =
            markdown_to_html("Hello **world**\n\n<script>x</script>\n\n![a](https://x/y.png)");
        assert!(html.contains("<strong>world</strong>"), "{html}");
        assert!(!html.contains("<script>"), "{html}");
        assert!(
            html.contains(r#"<img src="https://x/y.png" alt="a""#),
            "{html}"
        );
    }

    #[test]
    fn community_and_user_responses() {
        let c: CommunityResponse =
            serde_json::from_slice(include_bytes!("../tests/fixtures/lemmy_community.json"))
                .unwrap();
        let community = &c.community_view.community;
        assert_eq!(community.name, "woodworking");
        assert_eq!(
            community.actor_id.as_deref().and_then(host_of).as_deref(),
            Some("lemmy.ca")
        );
        assert!(community.icon.as_deref().unwrap().starts_with("https://"));
        let u: UserResponse =
            serde_json::from_slice(include_bytes!("../tests/fixtures/lemmy_user.json")).unwrap();
        assert_eq!(u.person_view.person.handle("x"), "@dessalines@lemmy.ml");
        assert_eq!(u.person_view.person.display(), "Dessalines");
    }

    #[test]
    fn naive_times() {
        assert!(parse_lemmy_time("2023-06-07T18:23:26.184984").is_some());
        assert!(parse_lemmy_time("2026-12-22T01:18:35.640051Z").is_some());
    }
}
