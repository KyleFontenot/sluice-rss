//! Event channel configs (stored as a channel's `channel_type` + `config`)
//! and the items a check produces.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::EventError;

fn yes() -> bool {
    true
}

/// Watch a web page and post when its text changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageWatchConfig {
    pub url: String,
    /// Only the text inside elements matching this CSS selector.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    /// Without a selector: only the page's main content (`<main>`,
    /// `<article>`...), leaving out navigation, headers and footers.
    #[serde(default = "yes")]
    pub main_content: bool,
    /// Minutes between checks (5 to 10080).
    #[serde(default = "sixty")]
    pub interval_minutes: u32,
    /// Text (or with `match_regex`, patterns) to ignore when comparing, on
    /// top of the built-in noise filters (times, counters, tokens).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignore: Vec<String>,
    /// Only post when this text appears on (or disappears from) the page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_text: Option<String>,
    #[serde(default)]
    pub match_when: MatchWhen,
    /// `match_text` and `ignore` are regular expressions.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub match_regex: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchWhen {
    #[default]
    Appears,
    Disappears,
    Either,
}

fn sixty() -> u32 {
    60
}

/// Follow a product's price and availability.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PriceConfig {
    pub url: String,
    /// Post on any drop from the last price.
    #[serde(default = "yes")]
    pub notify_any_drop: bool,
    /// Post when the price falls to or below this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_price: Option<f64>,
    /// Post when the price drops by at least this percent at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drop_percent: Option<f64>,
    /// Post when an unavailable product is back in stock.
    #[serde(default = "yes")]
    pub notify_back_in_stock: bool,
    /// Minutes between checks (60 to 10080).
    #[serde(default = "three_sixty")]
    pub interval_minutes: u32,
}

fn three_sixty() -> u32 {
    360
}

/// Posts arrive by HTTP POST to the channel's secret address.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WebhookConfig {
    /// Accepted posts per hour (1 to 600); more are refused with 429.
    #[serde(default = "sixty")]
    pub max_per_hour: u32,
    /// Set by the server: a token exists (it is never returned again).
    #[serde(default)]
    pub token_set: bool,
}

/// Where releases come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseSource {
    Github,
    Gitlab,
    Codeberg,
    Dockerhub,
    Ghcr,
    Npm,
    Crates,
    Pypi,
}

impl ReleaseSource {
    pub const ALL: [Self; 8] = [
        Self::Github,
        Self::Gitlab,
        Self::Codeberg,
        Self::Dockerhub,
        Self::Ghcr,
        Self::Npm,
        Self::Crates,
        Self::Pypi,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Github => "github",
            Self::Gitlab => "gitlab",
            Self::Codeberg => "codeberg",
            Self::Dockerhub => "dockerhub",
            Self::Ghcr => "ghcr",
            Self::Npm => "npm",
            Self::Crates => "crates",
            Self::Pypi => "pypi",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Github => "GitHub",
            Self::Gitlab => "GitLab",
            Self::Codeberg => "Codeberg",
            Self::Dockerhub => "Docker Hub",
            Self::Ghcr => "GitHub Container Registry",
            Self::Npm => "npm",
            Self::Crates => "crates.io",
            Self::Pypi => "PyPI",
        }
    }

    /// Whether the source has releases besides tags (forges).
    pub fn is_forge(self) -> bool {
        matches!(self, Self::Github | Self::Gitlab | Self::Codeberg)
    }

    /// Container images: versions are tags filtered by a pattern.
    pub fn is_image(self) -> bool {
        matches!(self, Self::Dockerhub | Self::Ghcr)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseTrack {
    /// Published releases (with notes).
    #[default]
    Releases,
    /// Every version tag.
    Tags,
}

/// Follow new versions of a project, package or image.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReleasesConfig {
    pub source: ReleaseSource,
    /// `owner/repo` (forges, ghcr), `group/sub/project` (GitLab), a package
    /// name (`serde`, `@scope/pkg`, `requests`), an image
    /// (`library/nginx`, `grafana/grafana`).
    pub name: String,
    /// Forges: releases or tags.
    #[serde(default)]
    pub track: ReleaseTrack,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_prereleases: bool,
    /// Images: which tags count as versions (a regular expression). By
    /// default plain version numbers (`1.27.3`, `v2.0.1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag_pattern: Option<String>,
    /// Minutes between checks (15 to 10080).
    #[serde(default = "one_eighty")]
    pub interval_minutes: u32,
}

fn one_eighty() -> u32 {
    180
}

/// An area around a point.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Area {
    pub name: String,
    pub lat: f64,
    pub lon: f64,
    pub radius_km: f64,
}

/// Earthquakes from the USGS.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuakesConfig {
    #[serde(default = "four_five")]
    pub min_magnitude: f64,
    /// Only the quakes USGS lists as significant (by magnitude, felt
    /// reports and impact).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub significant_only: bool,
    /// Only quakes within this area.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area: Option<Area>,
    /// Minutes between checks (5 to 1440).
    #[serde(default = "ten")]
    pub interval_minutes: u32,
}

fn four_five() -> f64 {
    4.5
}
fn ten() -> u32 {
    10
}

/// An event channel's configuration, tagged by type:
/// `{"type": "price", "config": {...}}`. Stored as the channel's
/// `channel_type` and `config` ([`EventConfig::from_parts`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "config", rename_all = "snake_case")]
pub enum EventConfig {
    PageWatch(PageWatchConfig),
    Price(PriceConfig),
    Webhook(WebhookConfig),
    Releases(ReleasesConfig),
    Earthquakes(QuakesConfig),
}

fn check_url(url: &mut String) -> Result<(), EventError> {
    *url = url.trim().to_owned();
    let parsed =
        url::Url::parse(url).map_err(|_| EventError::invalid("give a full address (https://…)"))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(EventError::invalid("give a full address (https://…)"));
    }
    if url.len() > 2000 {
        return Err(EventError::invalid("that address is too long"));
    }
    Ok(())
}

fn check_regex(pattern: &str, what: &str) -> Result<(), EventError> {
    regex::RegexBuilder::new(pattern)
        .size_limit(1 << 20)
        .build()
        .map(|_| ())
        .map_err(|_| EventError::invalid(format!("{what} is not a valid regular expression")))
}

impl EventConfig {
    pub fn event_type(&self) -> &'static str {
        match self {
            Self::PageWatch(_) => "page_watch",
            Self::Price(_) => "price",
            Self::Webhook(_) => "webhook",
            Self::Releases(_) => "releases",
            Self::Earthquakes(_) => "earthquakes",
        }
    }

    pub fn from_parts(event_type: &str, config: serde_json::Value) -> Result<Self, EventError> {
        serde_json::from_value(serde_json::json!({ "type": event_type, "config": config }))
            .map_err(|e| EventError::invalid(e.to_string()))
    }

    pub fn config_json(&self) -> serde_json::Value {
        let mut whole = serde_json::to_value(self).unwrap_or_default();
        whole
            .get_mut("config")
            .map(serde_json::Value::take)
            .unwrap_or_default()
    }

    /// Checks and normalises what a client sent.
    pub fn validated(mut self) -> Result<Self, EventError> {
        match &mut self {
            Self::PageWatch(c) => {
                check_url(&mut c.url)?;
                c.interval_minutes = c.interval_minutes.clamp(5, 10080);
                c.selector = c
                    .selector
                    .take()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty());
                if let Some(s) = &c.selector
                    && (s.len() > 300 || scraper::Selector::parse(s).is_err())
                {
                    return Err(EventError::invalid("selector is not a valid CSS selector"));
                }
                c.ignore = c
                    .ignore
                    .drain(..)
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .take(20)
                    .collect();
                c.match_text = c
                    .match_text
                    .take()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty());
                if c.match_regex {
                    for p in &c.ignore {
                        check_regex(p, "an ignore pattern")?;
                    }
                    if let Some(m) = &c.match_text {
                        check_regex(m, "match_text")?;
                    }
                }
            }
            Self::Price(c) => {
                check_url(&mut c.url)?;
                c.interval_minutes = c.interval_minutes.clamp(60, 10080);
                if let Some(t) = c.target_price
                    && !(t.is_finite() && t > 0.0)
                {
                    return Err(EventError::invalid("target_price must be above 0"));
                }
                if let Some(p) = c.drop_percent
                    && !(p.is_finite() && p > 0.0 && p < 100.0)
                {
                    return Err(EventError::invalid(
                        "drop_percent must be between 0 and 100",
                    ));
                }
            }
            Self::Webhook(c) => {
                c.max_per_hour = c.max_per_hour.clamp(1, 600);
            }
            Self::Releases(c) => {
                c.name = crate::releases::normalize_name(c.source, &c.name)?;
                c.interval_minutes = c.interval_minutes.clamp(15, 10080);
                if !c.source.is_forge() {
                    c.track = ReleaseTrack::Releases;
                }
                c.tag_pattern = c
                    .tag_pattern
                    .take()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty() && c.source.is_image());
                if let Some(p) = &c.tag_pattern {
                    check_regex(p, "tag_pattern")?;
                }
            }
            Self::Earthquakes(c) => {
                if !(c.min_magnitude.is_finite() && (-1.0..=10.0).contains(&c.min_magnitude)) {
                    return Err(EventError::invalid(
                        "min_magnitude must be between -1 and 10",
                    ));
                }
                c.interval_minutes = c.interval_minutes.clamp(5, 1440);
                if let Some(a) = &mut c.area {
                    a.name = a.name.trim().chars().take(120).collect();
                    if !(a.lat.is_finite() && (-90.0..=90.0).contains(&a.lat))
                        || !(a.lon.is_finite() && (-180.0..=180.0).contains(&a.lon))
                    {
                        return Err(EventError::invalid("area lat/lon are out of range"));
                    }
                    if !(a.radius_km.is_finite() && (1.0..=20_000.0).contains(&a.radius_km)) {
                        return Err(EventError::invalid("area radius_km must be 1 to 20000"));
                    }
                    a.lat = (a.lat * 10_000.0).round() / 10_000.0;
                    a.lon = (a.lon * 10_000.0).round() / 10_000.0;
                }
            }
        }
        Ok(self)
    }

    /// The address that identifies the channel (unique per user), shown by
    /// compatibility clients as the feed address. `nonce` tells apart
    /// channels with nothing public to tell them apart (webhooks).
    pub fn identity(&self, nonce: &str) -> String {
        let rest = match self {
            Self::PageWatch(c) => format!(
                "{}#{}",
                c.url,
                c.selector
                    .as_deref()
                    .unwrap_or(if c.main_content { "main" } else { "page" })
            ),
            Self::Price(c) => c.url.clone(),
            Self::Webhook(_) => nonce.to_owned(),
            Self::Releases(c) => format!(
                "{}/{}{}",
                c.source.as_str(),
                c.name,
                if c.track == ReleaseTrack::Tags {
                    "#tags"
                } else {
                    ""
                }
            ),
            Self::Earthquakes(c) => {
                let area = c
                    .area
                    .as_ref()
                    .map(|a| format!("@{:.2},{:.2},{}", a.lat, a.lon, a.radius_km.round()))
                    .unwrap_or_default();
                format!(
                    "m{}{}{area}",
                    crate::html::num(c.min_magnitude, 1),
                    if c.significant_only { "s" } else { "" }
                )
            }
        };
        format!("sluice:event/{}/{rest}", self.event_type())
    }

    /// A title for a new channel (`hint`: a page or product title found by
    /// a preview).
    pub fn default_title(&self, hint: Option<&str>) -> String {
        let hint = hint.map(str::trim).filter(|h| !h.is_empty());
        match self {
            Self::PageWatch(c) => match hint {
                Some(h) => format!("Watching: {}", crate::html::truncate(h, 80)),
                None => format!("Watching: {}", crate::http::host_of(&c.url)),
            },
            Self::Price(c) => match hint {
                Some(h) => format!("Price: {}", crate::html::truncate(h, 80)),
                None => format!("Price: {}", crate::http::host_of(&c.url)),
            },
            Self::Webhook(_) => "Webhook".to_owned(),
            Self::Releases(c) => format!(
                "{} releases",
                c.name.strip_prefix("library/").unwrap_or(&c.name)
            ),
            Self::Earthquakes(c) => {
                let mag = crate::html::num(c.min_magnitude, 1);
                match (&c.area, c.significant_only) {
                    (_, true) => "Significant earthquakes".to_owned(),
                    (Some(a), _) => format!("Earthquakes M{mag}+ near {}", a.name),
                    (None, _) => format!("Earthquakes M{mag}+"),
                }
            }
        }
    }

    /// The channel's `site_url`.
    pub fn site_url(&self) -> Option<String> {
        match self {
            Self::PageWatch(c) => Some(c.url.clone()),
            Self::Price(c) => Some(c.url.clone()),
            Self::Webhook(_) => None,
            Self::Releases(c) => Some(crate::releases::project_url(c)),
            Self::Earthquakes(_) => Some("https://earthquake.usgs.gov/earthquakes/map/".to_owned()),
        }
    }

    /// Minutes between checks.
    pub fn interval_minutes(&self) -> u32 {
        match self {
            Self::PageWatch(c) => c.interval_minutes,
            Self::Price(c) => c.interval_minutes,
            // Nothing to check: posts arrive by themselves.
            Self::Webhook(_) => 24 * 60,
            Self::Releases(c) => c.interval_minutes,
            Self::Earthquakes(c) => c.interval_minutes,
        }
    }
}

/// One post (or an update of one), ready to store as an entry with
/// structured data.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EventItem {
    /// Stable within the channel: `release:1.2.0`, `quake:us7000abcd`.
    /// An item with a guid already stored updates that entry in place.
    pub guid: String,
    /// `page_change`, `price`, `price_drop`, `release`, `earthquake`,
    /// `webhook`: the `card.type` apps see.
    pub item_type: String,
    pub title: String,
    /// Readable body for every client (escaped or sanitised here).
    pub html: String,
    /// Where the entry links to.
    pub url: String,
    pub data: serde_json::Value,
    pub published: DateTime<Utc>,
    /// Worth the user's attention again even if already read (a quake
    /// revised upward).
    pub notable: bool,
}

/// What a check produced.
#[derive(Debug, Clone, PartialEq)]
pub struct Refresh {
    pub items: Vec<EventItem>,
    /// What to remember for the next check (JSON).
    pub state: serde_json::Value,
    /// When to check next.
    pub next_check: DateTime<Utc>,
    /// A title the source gave (a page's or a product's).
    pub title: Option<String>,
}

/// Something the Add box could do with the user's input.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Suggestion {
    /// `page_watch`, `price`, `releases`, `earthquakes`, `webhook`.
    #[serde(rename = "type")]
    pub event_type: &'static str,
    /// "Track releases of serde on crates.io".
    pub label: String,
    pub description: String,
    /// A config to start the form with.
    pub config: serde_json::Value,
    /// Higher first: 3 the input names this exactly (a crates.io address),
    /// 1 a possibility (any page can be watched).
    pub rank: u8,
}
