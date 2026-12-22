//! GitHub repositories, through their public Atom feeds:
//! `https://github.com/{owner}/{repo}/releases.atom`, `/tags.atom`,
//! `/commits/{branch}.atom` (or `/commits.atom` for the default branch).
//!
//! Scores are fixed per track (see [`crate::score`]): releases 3, tags 2,
//! commits 1. When resolving a releases channel for a repository that has
//! never published a release, `resolve` falls back to tags, then commits.

use crate::feed::{self, Flavor};
use crate::{
    ChannelConfig, ChannelError, ChannelSpec, FetchOutcome, FetchState, GithubConfig, GithubTrack,
    score,
};

pub(crate) fn feed_url(c: &GithubConfig) -> String {
    let base = format!("https://github.com/{}/{}", c.owner, c.repo);
    match &c.track {
        GithubTrack::Releases => format!("{base}/releases.atom"),
        GithubTrack::Tags => format!("{base}/tags.atom"),
        GithubTrack::Commits { branch: None } => format!("{base}/commits.atom"),
        GithubTrack::Commits { branch: Some(b) } => format!("{base}/commits/{b}.atom"),
    }
}

fn flavor(track: &GithubTrack) -> Flavor {
    Flavor::Fixed(match track {
        GithubTrack::Releases => score::GITHUB_RELEASE,
        GithubTrack::Tags => score::GITHUB_TAG,
        GithubTrack::Commits { .. } => score::GITHUB_COMMIT,
    })
}

/// `owner/repo releases`, `owner/repo commits on main`...
pub(crate) fn title(c: &GithubConfig) -> String {
    let what = match &c.track {
        GithubTrack::Releases => "releases".to_owned(),
        GithubTrack::Tags => "tags".to_owned(),
        GithubTrack::Commits { branch: None } => "commits".to_owned(),
        GithubTrack::Commits { branch: Some(b) } => format!("commits on {b}"),
    };
    format!("{}/{} {what}", c.owner, c.repo)
}

pub(crate) async fn resolve(
    http: &reqwest::Client,
    c: &GithubConfig,
) -> Result<ChannelSpec, ChannelError> {
    let tracks = match c.track {
        GithubTrack::Releases => vec![
            GithubTrack::Releases,
            GithubTrack::Tags,
            GithubTrack::Commits { branch: None },
        ],
        ref t => vec![t.clone()],
    };
    let last = tracks.len() - 1;
    for (i, track) in tracks.into_iter().enumerate() {
        let config = GithubConfig {
            track: track.clone(),
            ..c.clone()
        };
        let (mut spec, entries) = feed::resolve_feed(
            http,
            &feed_url(&config),
            ChannelConfig::Github(config.clone()),
            flavor(&track),
        )
        .await?;
        if entries == 0 && i < last {
            continue;
        }
        spec.title = Some(title(&config));
        spec.site_url = Some(format!("https://github.com/{}/{}", c.owner, c.repo));
        spec.icon_url = Some(format!("https://github.com/{}.png", c.owner));
        return Ok(spec);
    }
    unreachable!("the last track always returns")
}

pub(crate) async fn fetch(
    http: &reqwest::Client,
    c: &GithubConfig,
    state: &FetchState,
) -> Result<FetchOutcome, ChannelError> {
    feed::fetch(http, &feed_url(c), state, flavor(&c.track)).await
}
