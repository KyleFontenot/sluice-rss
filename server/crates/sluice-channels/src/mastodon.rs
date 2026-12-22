//! Mastodon (and API-compatible servers: Pleroma, Akkoma, GoToSocial).
//!
//! Uses the public REST API, which carries favourites and boosts for scores:
//! - account: `GET /api/v1/accounts/lookup?acct=user` (in `resolve`) →
//!   `GET /api/v1/accounts/{id}/statuses?exclude_replies=true&exclude_reblogs=true&limit=40`
//! - hashtag: `GET /api/v1/timelines/tag/{tag}?limit=40`
//!
//! Servers can require auth for these ("authorized fetch", disabled timeline
//! previews). On 401/403/422 the channel falls back to the RSS feeds
//! `https://instance/@user.rss` and `https://instance/tags/{tag}.rss`, which
//! have no engagement counts.
//!
//! Every poll returns the last 40 statuses with current counts, so a status
//! that crosses `min_score` later is emitted on the next poll that sees it
//! (as long as it is still among the last 40).

use serde::Deserialize;

use crate::feed::{self, Flavor, parse_time};
use crate::http::{self, enc, escape_html};
use crate::{
    ChannelConfig, ChannelError, ChannelSpec, FetchOutcome, FetchState, FetchedPost,
    MastodonConfig, MastodonTarget,
};

#[derive(Debug, Deserialize)]
pub(crate) struct Account {
    pub id: String,
    pub username: String,
    #[serde(default)]
    pub acct: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub avatar: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub followers_count: Option<u64>,
    #[serde(default)]
    pub group: bool,
}

#[derive(Debug, Deserialize)]
struct Status {
    id: String,
    #[serde(default)]
    uri: Option<String>,
    #[serde(default)]
    url: Option<String>,
    created_at: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    spoiler_text: String,
    account: StatusAccount,
    #[serde(default)]
    favourites_count: u64,
    #[serde(default)]
    reblogs_count: u64,
    #[serde(default)]
    media_attachments: Vec<Media>,
    #[serde(default)]
    card: Option<Card>,
    #[serde(default)]
    reblog: Option<serde_json::Value>,
    #[serde(default)]
    in_reply_to_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct StatusAccount {
    #[serde(default)]
    acct: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    avatar: Option<String>,
    #[serde(default)]
    url: Option<String>,
}

impl StatusAccount {
    /// `@user@instance`: `acct` is only `user` for the server's own accounts,
    /// whose instance is in the profile (or status) URL.
    fn handle(&self, status_url: &str) -> Option<String> {
        let acct = self.acct.trim().trim_start_matches('@');
        if acct.is_empty() {
            return None;
        }
        if acct.contains('@') {
            return Some(format!("@{acct}"));
        }
        let host = [self.url.as_deref(), Some(status_url)]
            .into_iter()
            .flatten()
            .find_map(|u| url::Url::parse(u).ok()?.host_str().map(str::to_owned));
        Some(match host {
            Some(h) => format!("@{acct}@{h}"),
            None => format!("@{acct}"),
        })
    }
}

#[derive(Debug, Deserialize)]
struct Media {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    preview_url: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Card {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    image: Option<String>,
}

/// Parses a JSON array of statuses (an account's statuses or a tag
/// timeline). Reblogs and replies are skipped; `min_score` filters on
/// favourites + 2 × boosts.
pub fn parse_statuses(
    json: &[u8],
    min_score: Option<i64>,
) -> Result<Vec<FetchedPost>, ChannelError> {
    let statuses: Vec<Status> =
        serde_json::from_slice(json).map_err(|e| ChannelError::Parse(e.to_string()))?;
    Ok(statuses
        .into_iter()
        .filter(|s| {
            s.reblog.as_ref().is_none_or(serde_json::Value::is_null) && s.in_reply_to_id.is_none()
        })
        .filter_map(|s| {
            let engagement = s.favourites_count as f64 + 2.0 * s.reblogs_count as f64;
            if min_score.is_some_and(|m| engagement < m as f64) {
                return None;
            }
            Some(convert(s).with_engagement(engagement))
        })
        .collect())
}

fn convert(s: Status) -> FetchedPost {
    let url = s.url.clone().or(s.uri.clone()).unwrap_or_default();
    let guid = s
        .uri
        .clone()
        .unwrap_or_else(|| format!("mastodon:{}", s.id));
    let mut post = FetchedPost::new(guid, url.clone());
    // Statuses have no titles; clients show the author and the text.
    post.author_handle = s.account.handle(&url);
    post.author_avatar = s
        .account
        .avatar
        .clone()
        .filter(|a| a.starts_with("http") && !a.ends_with("/missing.png"));
    post.author = Some(if s.account.display_name.trim().is_empty() {
        s.account.acct.clone()
    } else {
        s.account.display_name.trim().to_owned()
    });
    post.published = parse_time(&s.created_at);
    post.comments_url = Some(url);
    let mut html = if s.spoiler_text.trim().is_empty() {
        s.content.clone()
    } else {
        format!(
            "<p><strong>CW: {}</strong></p>{}",
            escape_html(s.spoiler_text.trim()),
            s.content
        )
    };
    for m in &s.media_attachments {
        let Some(src) = m.url.as_deref() else {
            continue;
        };
        let alt = escape_html(m.description.as_deref().unwrap_or(""));
        match m.kind.as_str() {
            "image" | "gifv" => html.push_str(&format!(
                r#"<p><img src="{}" alt="{alt}"></p>"#,
                escape_html(src)
            )),
            _ => html.push_str(&format!(
                r#"<p><a href="{0}">{0}</a></p>"#,
                escape_html(src)
            )),
        }
    }
    if let Some(card) = &s.card
        && let Some(u) = &card.url
    {
        html.push_str(&format!(
            r#"<p><a href="{}">{}</a></p>"#,
            escape_html(u),
            escape_html(card.title.as_deref().unwrap_or(u))
        ));
    }
    post.content_html = Some(html);
    post.image = s
        .media_attachments
        .iter()
        .filter(|m| m.kind == "image")
        .find_map(|m| m.preview_url.clone().or(m.url.clone()))
        .or_else(|| s.card.as_ref().and_then(|c| c.image.clone()));
    post
}

fn base(instance: &str) -> String {
    format!("https://{}", instance.trim_end_matches('/'))
}

pub(crate) fn rss_url(c: &MastodonConfig) -> String {
    match &c.target {
        MastodonTarget::Account { username, .. } => {
            format!("{}/@{username}.rss", base(&c.instance))
        }
        MastodonTarget::Hashtag { tag } => format!("{}/tags/{tag}.rss", base(&c.instance)),
    }
}

pub(crate) fn api_url(c: &MastodonConfig) -> Option<String> {
    match &c.target {
        MastodonTarget::Account { id: Some(id), .. } => Some(format!(
            "{}/api/v1/accounts/{id}/statuses?limit=40&exclude_replies=true&exclude_reblogs=true",
            base(&c.instance)
        )),
        MastodonTarget::Account { id: None, .. } => None,
        MastodonTarget::Hashtag { tag } => Some(format!(
            "{}/api/v1/timelines/tag/{}?limit=40",
            base(&c.instance),
            enc(tag)
        )),
    }
}

pub(crate) fn hashtag_title(tag: &str, instance: &str) -> String {
    format!("#{tag} on {instance}")
}

pub(crate) async fn resolve(
    http: &reqwest::Client,
    c: &MastodonConfig,
) -> Result<ChannelSpec, ChannelError> {
    let mut config = c.clone();
    let mut spec_title = None;
    let mut site_url = None;
    let mut icon_url = None;
    let api_ok = match &c.target {
        MastodonTarget::Account { username, .. } => {
            let url = format!(
                "{}/api/v1/accounts/lookup?acct={}",
                base(&c.instance),
                enc(username)
            );
            match http::get_json::<Account>(http, &url).await {
                Ok(account) => {
                    spec_title = Some(if account.display_name.trim().is_empty() {
                        format!("@{}@{}", account.username, c.instance)
                    } else {
                        account.display_name.trim().to_owned()
                    });
                    site_url = account.url.clone();
                    icon_url = account.avatar.clone();
                    config.target = MastodonTarget::Account {
                        username: account.username,
                        id: Some(account.id),
                    };
                    true
                }
                Err(e) if e.is_blocked() => false,
                Err(e) => return Err(e),
            }
        }
        MastodonTarget::Hashtag { tag } => {
            spec_title = Some(hashtag_title(tag, &c.instance));
            site_url = Some(format!("{}/tags/{tag}", base(&c.instance)));
            let url = api_url(c).expect("hashtags have an API URL");
            match http::get_body(http, &url, http::ACCEPT_JSON).await {
                Ok(b) if !b.looks_like_html() => true,
                Ok(_) => false,
                Err(e) if e.is_blocked() => false,
                Err(e) => return Err(e),
            }
        }
    };
    if !api_ok {
        // Check the RSS fallback works before accepting the channel.
        let (spec, _) = feed::resolve_feed(
            http,
            &rss_url(c),
            ChannelConfig::Mastodon(config.clone()),
            Flavor::Plain,
        )
        .await?;
        return Ok(ChannelSpec {
            title: spec_title.or(spec.title),
            site_url: site_url.or(spec.site_url),
            icon_url: icon_url.or(spec.icon_url),
            ..spec
        });
    }
    Ok(ChannelSpec {
        fetch_url: api_url(&config),
        title: spec_title,
        site_url,
        icon_url,
        config: ChannelConfig::Mastodon(config),
    })
}

pub(crate) async fn fetch(
    http: &reqwest::Client,
    c: &MastodonConfig,
    state: &FetchState,
) -> Result<FetchOutcome, ChannelError> {
    if let Some(url) = api_url(c) {
        match http::get_body(http, &url, http::ACCEPT_JSON).await {
            Ok(body) if !body.looks_like_html() => {
                let posts = parse_statuses(&body.bytes, c.min_score)?;
                return Ok(FetchOutcome::posts(posts, state.clone()));
            }
            Ok(_) => {}
            Err(e) if e.is_blocked() => {}
            Err(e) => return Err(e),
        }
    }
    let mut out = feed::fetch(http, &rss_url(c), state, Flavor::Plain).await?;
    out.note = Some("Mastodon API unavailable; using the RSS feed (no scores)".into());
    Ok(out)
}
