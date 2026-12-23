//! Software releases: GitHub, GitLab and Codeberg releases (or tags),
//! Docker Hub and GHCR image tags, npm, crates.io and PyPI versions.
//!
//! Only versions newer than the newest one seen post ([`crate::version`]
//! orders them); prereleases are left out unless asked for. The first
//! check posts the current latest version so there's something to see.
//!
//! Etiquette: every request carries Sluice's user agent; crates.io gets at
//! most one request a second ([`crate::http`]); GitHub is asked with
//! `If-None-Match` (a 304 doesn't count against the 60 requests an hour
//! GitHub allows without a token), and with the user's token when set.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::html::{esc, link, markdown, truncate};
use crate::http::{self, Request, check_status};
use crate::version::{self, Version};
use crate::{Context, EventError, EventItem, Refresh, ReleaseSource, ReleaseTrack, ReleasesConfig};

/// Most versions posted by one check.
const MAX_POSTS: usize = 5;
/// Versions remembered as seen.
const MAX_SEEN: usize = 300;
/// Longest release notes rendered.
const MAX_NOTES: usize = 20_000;

/// One version a source lists.
#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    /// The version or tag (`v14.1.0`, `1.0.157`).
    pub version: String,
    /// A release's own name, when it has one.
    pub name: Option<String>,
    /// Markdown.
    pub notes: Option<String>,
    pub url: String,
    pub published: Option<DateTime<Utc>>,
    /// The source marks it a prerelease (a version can also say so).
    pub prerelease: bool,
}

/// What a check remembers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReleaseState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<String>,
    #[serde(default)]
    pub seen: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    /// The settings `seen` was built for; a change starts over.
    #[serde(default)]
    pub fingerprint: String,
}

fn valid_segment(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s != "."
        && s != ".."
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Checks and normalises a project, package or image name (a pasted
/// address is reduced to the name).
pub fn normalize_name(source: ReleaseSource, raw: &str) -> Result<String, EventError> {
    let mut s = raw.trim().trim_end_matches('/').to_owned();
    for prefix in [
        "https://",
        "http://",
        "www.",
        "github.com/",
        "gitlab.com/",
        "codeberg.org/",
        "hub.docker.com/_/",
        "hub.docker.com/r/",
        "ghcr.io/",
        "www.npmjs.com/package/",
        "npmjs.com/package/",
        "crates.io/crates/",
        "pypi.org/project/",
        "docker.io/",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.to_owned();
        }
    }
    s = s.trim_end_matches(".git").to_owned();
    // An image's tag or digest isn't part of its name.
    if source.is_image() {
        s = s.split(['@', ':']).next().unwrap_or("").to_owned();
    }
    let bad = || EventError::invalid(format!("{raw:?} is not a {} name", source.label()));
    let segs: Vec<&str> = s.split('/').filter(|p| !p.is_empty()).collect();
    Ok(match source {
        ReleaseSource::Github | ReleaseSource::Codeberg => {
            let [owner, repo, ..] = segs.as_slice() else {
                return Err(bad());
            };
            if !valid_segment(owner) || !valid_segment(repo) {
                return Err(bad());
            }
            format!("{owner}/{repo}")
        }
        ReleaseSource::Gitlab => {
            let segs: Vec<&str> = segs.into_iter().take_while(|p| *p != "-").collect();
            if segs.len() < 2 || !segs.iter().all(|p| valid_segment(p)) {
                return Err(bad());
            }
            segs.join("/")
        }
        ReleaseSource::Dockerhub => match segs.as_slice() {
            [repo] if valid_segment(repo) => format!("library/{}", repo.to_lowercase()),
            [ns, repo, ..] if valid_segment(ns) && valid_segment(repo) => {
                format!("{}/{}", ns.to_lowercase(), repo.to_lowercase())
            }
            _ => return Err(bad()),
        },
        ReleaseSource::Ghcr => {
            if segs.len() < 2 || !segs.iter().all(|p| valid_segment(p)) {
                return Err(bad());
            }
            segs.join("/").to_lowercase()
        }
        ReleaseSource::Npm => {
            let name = match segs.as_slice() {
                [scope, name, ..] if scope.starts_with('@') => format!("{scope}/{name}"),
                [name, ..] => (*name).to_owned(),
                _ => return Err(bad()),
            };
            let ok = name.len() <= 214
                && name
                    .trim_start_matches('@')
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '~'));
            if !ok {
                return Err(bad());
            }
            name.to_lowercase()
        }
        ReleaseSource::Crates => {
            let [name, ..] = segs.as_slice() else {
                return Err(bad());
            };
            if name.len() > 64
                || !name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            {
                return Err(bad());
            }
            (*name).to_owned()
        }
        ReleaseSource::Pypi => {
            let [name, ..] = segs.as_slice() else {
                return Err(bad());
            };
            if !valid_segment(name) {
                return Err(bad());
            }
            // PEP 503 normal form.
            let mut out = String::new();
            for c in name.to_lowercase().chars() {
                if matches!(c, '-' | '_' | '.') {
                    if !out.ends_with('-') {
                        out.push('-');
                    }
                } else {
                    out.push(c);
                }
            }
            out
        }
    })
}

/// The project's page.
pub fn project_url(c: &ReleasesConfig) -> String {
    let n = &c.name;
    match c.source {
        ReleaseSource::Github => format!("https://github.com/{n}/releases"),
        ReleaseSource::Gitlab => format!("https://gitlab.com/{n}/-/releases"),
        ReleaseSource::Codeberg => format!("https://codeberg.org/{n}/releases"),
        ReleaseSource::Dockerhub => match n.strip_prefix("library/") {
            Some(official) => format!("https://hub.docker.com/_/{official}/tags"),
            None => format!("https://hub.docker.com/r/{n}/tags"),
        },
        ReleaseSource::Ghcr => format!("https://ghcr.io/{n}"),
        ReleaseSource::Npm => format!("https://www.npmjs.com/package/{n}"),
        ReleaseSource::Crates => format!("https://crates.io/crates/{n}"),
        ReleaseSource::Pypi => format!("https://pypi.org/project/{n}/"),
    }
}

fn time(v: Option<&Value>) -> Option<DateTime<Utc>> {
    v.and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.with_timezone(&Utc))
}

fn s(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

// ---- parsers (tested against captured answers) -----------------------------------

/// GitHub `/repos/{o}/{r}/releases` and Codeberg (Forgejo) `/releases`:
/// the same shape.
pub fn parse_forge_releases(json: &Value) -> Vec<Release> {
    json.as_array()
        .into_iter()
        .flatten()
        .filter(|r| !r.get("draft").and_then(Value::as_bool).unwrap_or(false))
        .filter_map(|r| {
            Some(Release {
                version: s(r.get("tag_name"))?,
                name: s(r.get("name")),
                notes: s(r.get("body")),
                url: s(r.get("html_url")).unwrap_or_default(),
                published: time(r.get("published_at")).or_else(|| time(r.get("created_at"))),
                prerelease: r
                    .get("prerelease")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            })
        })
        .collect()
}

/// GitLab `/projects/{id}/releases`.
pub fn parse_gitlab_releases(json: &Value) -> Vec<Release> {
    json.as_array()
        .into_iter()
        .flatten()
        .filter(|r| {
            !r.get("upcoming_release")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        })
        .filter_map(|r| {
            Some(Release {
                version: s(r.get("tag_name"))?,
                name: s(r.get("name")),
                notes: s(r.get("description")),
                url: s(r.pointer("/_links/self")).unwrap_or_default(),
                published: time(r.get("released_at")).or_else(|| time(r.get("created_at"))),
                prerelease: false,
            })
        })
        .collect()
}

/// Tag lists: GitHub and Codeberg `[{name}]`, GitLab `[{name, commit}]`.
pub fn parse_tags(json: &Value, url_of: impl Fn(&str) -> String) -> Vec<Release> {
    json.as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            let name = s(t.get("name"))?;
            Some(Release {
                url: url_of(&name),
                published: time(t.pointer("/commit/created_at")),
                version: name,
                name: None,
                notes: None,
                prerelease: false,
            })
        })
        .collect()
}

/// Docker Hub `/v2/repositories/{ns}/{repo}/tags`.
pub fn parse_dockerhub(json: &Value, page: &str) -> Vec<Release> {
    json.get("results")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|t| {
            Some(Release {
                version: s(t.get("name"))?,
                name: None,
                notes: None,
                url: page.to_owned(),
                published: time(t.get("last_updated")),
                prerelease: false,
            })
        })
        .collect()
}

/// An OCI registry's `/tags/list`.
pub fn parse_oci_tags(json: &Value, page: &str) -> Vec<Release> {
    json.get("tags")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|t| t.as_str())
        .map(|t| Release {
            version: t.to_owned(),
            name: None,
            notes: None,
            url: page.to_owned(),
            published: None,
            prerelease: false,
        })
        .collect()
}

/// npm's `/-/package/{name}/dist-tags`: `{latest: "5.7.2", next: "5.8.0-dev..."}`.
/// Only `latest` without prereleases.
pub fn parse_npm_dist_tags(json: &Value, name: &str, prereleases: bool) -> Vec<Release> {
    json.as_object()
        .into_iter()
        .flatten()
        .filter(|(tag, _)| prereleases || tag.as_str() == "latest")
        .filter_map(|(tag, v)| {
            let version = v.as_str()?.to_owned();
            Some(Release {
                url: format!("https://www.npmjs.com/package/{name}/v/{version}"),
                prerelease: tag != "latest",
                version,
                name: None,
                notes: None,
                published: None,
            })
        })
        .collect()
}

/// crates.io `/api/v1/crates/{name}` (yanked versions left out).
pub fn parse_crates(json: &Value) -> Vec<Release> {
    let name = s(json.pointer("/crate/name")).unwrap_or_default();
    json.get("versions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|v| !v.get("yanked").and_then(Value::as_bool).unwrap_or(false))
        .filter_map(|v| {
            let num = s(v.get("num"))?;
            Some(Release {
                url: format!("https://crates.io/crates/{name}/{num}"),
                published: time(v.get("created_at")),
                version: num,
                name: None,
                notes: None,
                prerelease: false,
            })
        })
        .collect()
}

/// PyPI `/pypi/{name}/json` (versions without files, or only yanked
/// files, left out).
pub fn parse_pypi(json: &Value) -> Vec<Release> {
    let name = s(json.pointer("/info/name")).unwrap_or_default();
    json.get("releases")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(version, files)| {
            let files = files.as_array()?;
            let live: Vec<&Value> = files
                .iter()
                .filter(|f| !f.get("yanked").and_then(Value::as_bool).unwrap_or(false))
                .collect();
            if live.is_empty() {
                return None;
            }
            let published = live
                .iter()
                .filter_map(|f| time(f.get("upload_time_iso_8601")))
                .min();
            Some(Release {
                url: format!("https://pypi.org/project/{name}/{version}/"),
                version: version.clone(),
                name: None,
                notes: None,
                published,
                prerelease: false,
            })
        })
        .collect()
}

// ---- fetching ---------------------------------------------------------------------

struct Listed {
    releases: Vec<Release>,
    etag: Option<String>,
    not_modified: bool,
    /// A description of the project (crates, PyPI).
    about: Option<String>,
}

impl Listed {
    fn of(releases: Vec<Release>) -> Self {
        Self {
            releases,
            etag: None,
            not_modified: false,
            about: None,
        }
    }
}

fn enc(path: &str) -> String {
    url::form_urlencoded::byte_serialize(path.as_bytes()).collect()
}

async fn github(
    c: &ReleasesConfig,
    ctx: &Context<'_>,
    etag: Option<&str>,
) -> Result<Listed, EventError> {
    let n = &c.name;
    let url = match c.track {
        ReleaseTrack::Releases => format!("https://api.github.com/repos/{n}/releases?per_page=20"),
        ReleaseTrack::Tags => format!("https://api.github.com/repos/{n}/tags?per_page=30"),
    };
    let got = http::get(
        ctx.http,
        &url,
        &Request {
            accept: "application/vnd.github+json",
            etag,
            bearer: ctx.keys.github_token.as_deref(),
            headers: &[("x-github-api-version", "2022-11-28")],
        },
    )
    .await?;
    if got.status == 304 {
        return Ok(Listed {
            releases: Vec::new(),
            etag: got.etag,
            not_modified: true,
            about: None,
        });
    }
    if matches!(got.status, 403 | 429) && got.body.to_lowercase().contains("rate limit") {
        return Err(EventError::RateLimited(
            if ctx.keys.github_token.is_some() {
                "GitHub".into()
            } else {
                "GitHub (60 requests an hour without a token: add one under Settings > Integrations)".into()
            },
        ));
    }
    check_status(&got, "GitHub", "repository")?;
    let json: Value = http::parse_json(&got.body, "GitHub")?;
    let releases = match c.track {
        ReleaseTrack::Releases => parse_forge_releases(&json),
        ReleaseTrack::Tags => parse_tags(&json, |t| {
            format!("https://github.com/{n}/releases/tag/{t}")
        }),
    };
    Ok(Listed {
        releases,
        etag: got.etag,
        not_modified: false,
        about: None,
    })
}

async fn list(
    c: &ReleasesConfig,
    ctx: &Context<'_>,
    etag: Option<&str>,
) -> Result<Listed, EventError> {
    let n = &c.name;
    let page = project_url(c);
    Ok(match c.source {
        ReleaseSource::Github => return github(c, ctx, etag).await,
        ReleaseSource::Gitlab => {
            let base = format!("https://gitlab.com/api/v4/projects/{}", enc(n));
            match c.track {
                ReleaseTrack::Releases => {
                    let json: Value = http::get_json(
                        ctx.http,
                        &format!("{base}/releases?per_page=20"),
                        "project",
                    )
                    .await?;
                    Listed::of(parse_gitlab_releases(&json))
                }
                ReleaseTrack::Tags => {
                    let json: Value = http::get_json(
                        ctx.http,
                        &format!("{base}/repository/tags?per_page=30"),
                        "project",
                    )
                    .await?;
                    Listed::of(parse_tags(&json, |t| {
                        format!("https://gitlab.com/{n}/-/tags/{t}")
                    }))
                }
            }
        }
        ReleaseSource::Codeberg => {
            let base = format!("https://codeberg.org/api/v1/repos/{n}");
            match c.track {
                ReleaseTrack::Releases => {
                    let json: Value = http::get_json(
                        ctx.http,
                        &format!("{base}/releases?limit=20"),
                        "repository",
                    )
                    .await?;
                    Listed::of(parse_forge_releases(&json))
                }
                ReleaseTrack::Tags => {
                    let json: Value =
                        http::get_json(ctx.http, &format!("{base}/tags?limit=30"), "repository")
                            .await?;
                    Listed::of(parse_tags(&json, |t| {
                        format!("https://codeberg.org/{n}/releases/tag/{t}")
                    }))
                }
            }
        }
        ReleaseSource::Dockerhub => {
            let url = format!(
                "https://hub.docker.com/v2/repositories/{n}/tags?page_size=100&ordering=last_updated"
            );
            let json: Value = http::get_json(ctx.http, &url, "image").await?;
            Listed::of(parse_dockerhub(&json, &page))
        }
        ReleaseSource::Ghcr => {
            // Public images still need an anonymous pull token.
            let token_url = format!("https://ghcr.io/token?scope=repository:{n}:pull");
            let token: Value = http::get_json(ctx.http, &token_url, "image").await?;
            let token =
                s(token.get("token")).ok_or_else(|| EventError::source("ghcr.io gave no token"))?;
            let mut out = Vec::new();
            let mut next = Some(format!("https://ghcr.io/v2/{n}/tags/list?n=1000"));
            for _ in 0..10 {
                let Some(url) = next.take() else { break };
                let got = http::get(
                    ctx.http,
                    &url,
                    &Request {
                        accept: "application/json",
                        bearer: Some(&token),
                        ..Request::default()
                    },
                )
                .await?;
                check_status(&got, "ghcr.io", "image")?;
                let json: Value = http::parse_json(&got.body, "ghcr.io")?;
                out.extend(parse_oci_tags(&json, &page));
                next = got.next_link.map(|l| {
                    if l.starts_with('/') {
                        format!("https://ghcr.io{l}")
                    } else {
                        l
                    }
                });
            }
            Listed::of(out)
        }
        ReleaseSource::Npm => {
            let url = format!(
                "https://registry.npmjs.org/-/package/{}/dist-tags",
                n.replace('/', "%2F")
            );
            let json: Value = http::get_json(ctx.http, &url, "package").await?;
            if json.get("error").is_some() {
                return Err(EventError::NotFound(
                    "npm has no package by that name".into(),
                ));
            }
            Listed::of(parse_npm_dist_tags(&json, n, c.include_prereleases))
        }
        ReleaseSource::Crates => {
            let json: Value = http::get_json(
                ctx.http,
                &format!("https://crates.io/api/v1/crates/{n}"),
                "crate",
            )
            .await?;
            Listed {
                about: s(json.pointer("/crate/description")),
                ..Listed::of(parse_crates(&json))
            }
        }
        ReleaseSource::Pypi => {
            let json: Value = http::get_json(
                ctx.http,
                &format!("https://pypi.org/pypi/{n}/json"),
                "project",
            )
            .await?;
            Listed {
                about: s(json.pointer("/info/summary")),
                ..Listed::of(parse_pypi(&json))
            }
        }
    })
}

/// Image tags that count as versions by default: `1.27`, `1.27.3`, `v2.0.1`
/// (and with prereleases `1.28.0-rc.1`).
fn tag_filter(c: &ReleasesConfig) -> regex::Regex {
    let pattern = c.tag_pattern.clone().unwrap_or_else(|| {
        if c.include_prereleases {
            r"^v?\d+(\.\d+){1,3}([-.]?(rc|beta|alpha|b|a|pre)\.?\d*)?$".to_owned()
        } else {
            r"^v?\d+(\.\d+){1,3}$".to_owned()
        }
    });
    regex::RegexBuilder::new(&pattern)
        .size_limit(1 << 20)
        .build()
        .unwrap_or_else(|_| regex::Regex::new(r"^v?\d+(\.\d+){1,3}$").expect("default pattern"))
}

/// The versions that count under the config.
pub fn eligible(c: &ReleasesConfig, releases: Vec<Release>) -> Vec<Release> {
    let filter = c.source.is_image().then(|| tag_filter(c));
    releases
        .into_iter()
        .filter(|r| Version::parse(&r.version).is_some())
        .filter(|r| filter.as_ref().is_none_or(|f| f.is_match(&r.version)))
        .filter(|r| c.include_prereleases || !(r.prerelease || version::is_prerelease(&r.version)))
        .collect()
}

fn fingerprint(c: &ReleasesConfig) -> String {
    format!(
        "{}|{}|{:?}|{}|{:?}",
        c.source.as_str(),
        c.name,
        c.track,
        c.include_prereleases,
        c.tag_pattern
    )
}

fn display_name(c: &ReleasesConfig) -> String {
    let last = c.name.rsplit('/').next().unwrap_or(&c.name);
    match c.source {
        ReleaseSource::Npm if c.name.starts_with('@') => c.name.clone(),
        _ => last.to_owned(),
    }
}

fn item(
    c: &ReleasesConfig,
    r: &Release,
    previous: Option<&str>,
    about: Option<&str>,
    now: DateTime<Utc>,
) -> EventItem {
    let display = display_name(c);
    let pre = r.prerelease || version::is_prerelease(&r.version);
    let mut title = format!("{display} {}", r.version);
    if let Some(name) = &r.name
        && !name.contains(&r.version)
        && !r.version.contains(name.as_str())
        && name.len() <= 80
    {
        title = format!("{title}: {name}");
    }
    if pre {
        title.push_str(" (prerelease)");
    }
    let when = r.published.unwrap_or(now);
    let target = if r.url.is_empty() {
        project_url(c)
    } else {
        r.url.clone()
    };
    let mut html = format!(
        "<p>{} {} on {}{}.</p>",
        esc(&display),
        link(&target, &r.version),
        esc(c.source.label()),
        previous
            .map(|p| format!(" (after {})", esc(p)))
            .unwrap_or_default(),
    );
    if let Some(a) = about {
        html.push_str(&format!("<p><em>{}</em></p>", esc(a)));
    }
    if let Some(notes) = &r.notes {
        html.push_str(&markdown(&truncate(notes, MAX_NOTES)));
    }
    EventItem {
        guid: format!("release:{}", r.version),
        item_type: "release".into(),
        title,
        html,
        url: if r.url.is_empty() {
            project_url(c)
        } else {
            r.url.clone()
        },
        data: json!({
            "source": c.source.as_str(),
            "source_label": c.source.label(),
            "name": c.name,
            "version": r.version,
            "release_name": r.name,
            "previous_version": previous,
            "prerelease": pre,
            "published": r.published.map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
            "project_url": project_url(c),
            "has_notes": r.notes.is_some(),
            "about": about,
        }),
        published: when.min(now),
        notable: false,
    }
}

/// Picks what to post from a listing (no network: tested directly).
pub fn decide(
    c: &ReleasesConfig,
    mut state: ReleaseState,
    releases: Vec<Release>,
    about: Option<&str>,
    now: DateTime<Utc>,
) -> (Vec<EventItem>, ReleaseState) {
    let fp = fingerprint(c);
    if state.fingerprint != fp {
        state = ReleaseState {
            fingerprint: fp,
            ..ReleaseState::default()
        };
    }
    let mut releases = eligible(c, releases);
    releases.sort_by(|a, b| version::compare(&a.version, &b.version));
    releases.dedup_by(|a, b| a.version == b.version);
    let mut items = Vec::new();
    match state.latest.clone() {
        None => {
            if let Some(newest) = releases.last() {
                items.push(item(c, newest, None, about, now));
                state.latest = Some(newest.version.clone());
            }
        }
        Some(latest) => {
            let new: Vec<&Release> = releases
                .iter()
                .filter(|r| !state.seen.contains(&r.version))
                .filter(|r| version::compare(&r.version, &latest) == std::cmp::Ordering::Greater)
                .collect();
            let skip = new.len().saturating_sub(MAX_POSTS);
            let mut previous = latest.clone();
            for r in new.into_iter().skip(skip) {
                items.push(item(c, r, Some(&previous), about, now));
                previous = r.version.clone();
            }
            if version::compare(&previous, &latest) == std::cmp::Ordering::Greater {
                state.latest = Some(previous);
            }
        }
    }
    for r in &releases {
        if !state.seen.contains(&r.version) {
            state.seen.push(r.version.clone());
        }
    }
    if state.seen.len() > MAX_SEEN {
        state.seen.sort_by(|a, b| version::compare(a, b));
        let extra = state.seen.len() - MAX_SEEN;
        state.seen.drain(..extra);
    }
    (items, state)
}

pub async fn refresh(c: &ReleasesConfig, ctx: &Context<'_>) -> Result<Refresh, EventError> {
    let state: ReleaseState = crate::state_of(ctx);
    let same = state.fingerprint == fingerprint(c);
    let etag = if same && state.latest.is_some() {
        state.etag.clone()
    } else {
        None
    };
    let listed = list(c, ctx, etag.as_deref()).await?;
    let next_check = crate::next_check(ctx.now, c.interval_minutes);
    if listed.not_modified {
        return Ok(Refresh {
            items: Vec::new(),
            state: serde_json::to_value(state).unwrap_or_default(),
            next_check,
            title: None,
        });
    }
    if listed.releases.is_empty() && !same {
        let what = match c.track {
            ReleaseTrack::Tags => "tags",
            ReleaseTrack::Releases if c.source.is_forge() => {
                "published releases (try tags instead)"
            }
            ReleaseTrack::Releases => "versions",
        };
        return Err(EventError::NotFound(format!(
            "{} {} has no {what}",
            c.source.label(),
            c.name
        )));
    }
    let (items, mut state) = decide(c, state, listed.releases, listed.about.as_deref(), ctx.now);
    state.etag = listed.etag;
    Ok(Refresh {
        items,
        state: serde_json::to_value(state).unwrap_or_default(),
        next_check,
        title: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        use ReleaseSource::*;
        assert_eq!(
            normalize_name(Github, "https://github.com/BurntSushi/ripgrep/releases").unwrap(),
            "BurntSushi/ripgrep"
        );
        assert_eq!(
            normalize_name(Dockerhub, "nginx:1.27").unwrap(),
            "library/nginx"
        );
        assert_eq!(
            normalize_name(Dockerhub, "https://hub.docker.com/r/grafana/grafana").unwrap(),
            "grafana/grafana"
        );
        assert_eq!(
            normalize_name(Npm, "https://www.npmjs.com/package/@sveltejs/kit").unwrap(),
            "@sveltejs/kit"
        );
        assert_eq!(
            normalize_name(Pypi, "Typing_Extensions").unwrap(),
            "typing-extensions"
        );
        assert_eq!(
            normalize_name(
                Gitlab,
                "https://gitlab.com/gitlab-org/gitlab-runner/-/releases"
            )
            .unwrap(),
            "gitlab-org/gitlab-runner"
        );
        assert!(normalize_name(Github, "justone").is_err());
        assert!(normalize_name(Crates, "bad name").is_err());
        assert!(normalize_name(Github, "a/../b").is_err());
    }
}
