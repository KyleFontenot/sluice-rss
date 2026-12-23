//! World news channels: turning clustered stories into entries, and the
//! optional AI steps (see [`StoryAi`]). Clustering itself lives in
//! `sluice_channels::worldnews::cluster`; storing and the per-poll flow in
//! the engine (`engine/worldnews.rs`).

use std::future::Future;
use std::pin::Pin;

use sluice_channels::worldnews::WorldnewsConfig;
use sluice_store::StoryMember;

/// A boxed future, for the object-safe [`StoryAi`].
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// One outlet's article, as the AI sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct StoryArticle {
    pub outlet: String,
    pub title: String,
    pub text: String,
    /// RFC 3339.
    pub published: String,
}

/// An AI synthesis of a story's coverage.
#[derive(Debug, Clone, PartialEq)]
pub struct Synthesis {
    /// A neutral headline.
    pub headline: Option<String>,
    /// Plain text, paragraphs separated by blank lines.
    pub summary: String,
}

/// LLM help for world news, provided by `sluice-ai` (which depends on this
/// crate, hence the trait). Every method returns `None` when the user has
/// no endpoint, the daily call limit is reached or the reply is unusable:
/// the channel then works without AI.
pub trait StoryAi: Send + Sync {
    /// Whether the user has an AI endpoint configured.
    fn available(&self, user_id: i64) -> BoxFuture<'_, bool>;
    /// Are these two articles about the same news event? One cheap call.
    fn same_event(
        &self,
        user_id: i64,
        a: StoryArticle,
        b: StoryArticle,
    ) -> BoxFuture<'_, Option<bool>>;
    /// A neutral headline and a summary synthesising every outlet's
    /// coverage.
    fn synthesize(
        &self,
        user_id: i64,
        articles: Vec<StoryArticle>,
    ) -> BoxFuture<'_, Option<Synthesis>>;
}

/// Most "same event?" calls per poll of a channel.
pub const SAME_EVENT_CALLS_PER_POLL: usize = 4;
/// Most syntheses per poll of a channel (most important stories first).
pub const SYNTHESES_PER_POLL: usize = 3;
/// Stories are compared and updated within this window of their last article.
pub const ACTIVE_HOURS: i64 = 48;
/// Stories not updated for this long are forgotten (their entries stay).
pub const KEEP_STORIES_DAYS: i64 = 7;

pub(crate) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The name of outlet `id` for this channel.
pub fn outlet_name(config: &WorldnewsConfig, id: &str) -> String {
    config
        .outlet_info(id)
        .map_or_else(|| id.to_owned(), |(name, _)| name)
}

/// One article per outlet, in order of first report: the outlet's first
/// article about the story.
pub fn per_outlet(members: &[StoryMember]) -> Vec<&StoryMember> {
    let mut seen = std::collections::HashSet::new();
    members
        .iter()
        .filter(|m| seen.insert(m.outlet.as_str()))
        .collect()
}

/// "BBC News, NPR and 3 more".
pub fn byline(config: &WorldnewsConfig, members: &[StoryMember]) -> String {
    let names: Vec<String> = per_outlet(members)
        .iter()
        .map(|m| outlet_name(config, &m.outlet))
        .collect();
    match names.len() {
        0 => String::new(),
        1 => names[0].clone(),
        2 => format!("{} and {}", names[0], names[1]),
        n => format!("{}, {} and {} more", names[0], names[1], n - 2),
    }
}

/// The entry's HTML: the AI synthesis when there is one, else the lead
/// article's description and an "Also covered by" line; then every
/// outlet's headline with its link. Built from plain text, all escaped.
pub fn render_content(
    config: &WorldnewsConfig,
    members: &[StoryMember],
    lead: &StoryMember,
    summary: Option<&str>,
) -> String {
    let mut html = String::new();
    match summary {
        Some(s) => {
            for para in s.split("\n\n").map(str::trim).filter(|p| !p.is_empty()) {
                html.push_str(&format!("<p>{}</p>", escape(para)));
            }
        }
        None => {
            if !lead.text.trim().is_empty() {
                html.push_str(&format!("<p>{}</p>", escape(lead.text.trim())));
            }
            let others: Vec<String> = per_outlet(members)
                .iter()
                .filter(|m| m.outlet != lead.outlet)
                .map(|m| {
                    format!(
                        "<a href=\"{}\">{}</a>",
                        escape(&m.url),
                        escape(&outlet_name(config, &m.outlet))
                    )
                })
                .collect();
            html.push_str(&format!(
                "<p><em>From {}.</em>",
                escape(&outlet_name(config, &lead.outlet))
            ));
            if !others.is_empty() {
                html.push_str(&format!(" Also covered by: {}.", others.join(", ")));
            }
            html.push_str("</p>");
        }
    }
    html.push_str("<h3>Coverage</h3><ul>");
    for m in members {
        html.push_str(&format!(
            "<li><strong>{}</strong>: <a href=\"{}\">{}</a></li>",
            escape(&outlet_name(config, &m.outlet)),
            escape(&m.url),
            escape(&m.title)
        ));
    }
    html.push_str("</ul>");
    html
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(outlet: &str, title: &str) -> StoryMember {
        StoryMember {
            story_id: 1,
            guid: format!("{outlet}:u"),
            outlet: outlet.into(),
            region: "world".into(),
            title: title.into(),
            text: format!("{title} <text>"),
            url: format!("https://{outlet}.example/a?x=1&y=2"),
            links: "[]".into(),
            published_at: "2026-12-22T10:00:00Z".into(),
        }
    }

    #[test]
    fn content_without_ai_lists_every_outlet() {
        let c = WorldnewsConfig::default();
        let ms = vec![
            member("bbc", "A happens"),
            member("npr", "A happened"),
            member("bbc", "A, more"),
        ];
        let html = render_content(&c, &ms, &ms[0], None);
        assert!(html.starts_with("<p>A happens &lt;text&gt;</p>"));
        assert!(
            html.contains(
                "Also covered by: <a href=\"https://npr.example/a?x=1&amp;y=2\">NPR</a>."
            )
        );
        assert_eq!(html.matches("<li>").count(), 3);
        assert_eq!(byline(&c, &ms), "BBC News and NPR");
        let html = render_content(&c, &ms, &ms[0], Some("One.\n\nTwo <b>."));
        assert!(html.starts_with("<p>One.</p><p>Two &lt;b&gt;.</p><h3>Coverage</h3>"));
    }
}
