//! World news: "same event?" checks for borderline article pairs and
//! syntheses of a story's coverage across outlets ([`StoryAi`] for the
//! engine). Both use the summary model and count against the daily limit.

use std::sync::Arc;

use serde_json::Value;
use sluice_sources::worldnews::{BoxFuture, StoryAi, StoryArticle, Synthesis};

use crate::{Ai, Job, json};

pub const SAME_EVENT_SYSTEM: &str = "You decide whether two news articles report the same news event: the same incident, announcement, decision, vote, ruling or development. Articles that only share a topic, a country or the people involved are not the same event. Reply with only JSON: {\"same\": true} or {\"same\": false}.";

pub const SYNTHESIS_SYSTEM: &str = "You write a neutral news brief from several outlets' coverage of one story. Reply with only JSON: {\"headline\": \"...\", \"summary\": \"...\"}.
headline: neutral and factual, at most 14 words, no outlet names, no clickbait, no question.
summary: two to four short paragraphs of plain text separated by a blank line. Keep concrete facts: who, what, where, when, numbers. If outlets disagree on facts or figures, add one sentence saying which outlets report what. No opinion, no speculation, no preamble, no markdown. Use only facts from the articles.";

/// Characters of each article's text sent to the model.
const TEXT_CHARS: usize = 600;

fn article_block(n: usize, a: &StoryArticle) -> String {
    let text: String = a.text.chars().take(TEXT_CHARS).collect();
    format!(
        "[{n}] {} ({})\nHeadline: {}\n{}",
        a.outlet,
        a.published,
        a.title.trim(),
        text.trim()
    )
}

pub fn same_event_prompt(a: &StoryArticle, b: &StoryArticle) -> String {
    format!(
        "{}\n\n{}\n\nSame event?",
        article_block(1, a),
        article_block(2, b)
    )
}

/// `Some(true/false)` from a reply; `None` when unreadable.
pub fn parse_same_event(reply: &str) -> Option<bool> {
    if let Some(v) = json::extract(reply) {
        return match v.get("same")? {
            Value::Bool(b) => Some(*b),
            Value::String(s) => match s.trim().to_lowercase().as_str() {
                "yes" | "true" => Some(true),
                "no" | "false" => Some(false),
                _ => None,
            },
            _ => None,
        };
    }
    let word = reply.trim().to_lowercase();
    if word.starts_with("yes") {
        Some(true)
    } else if word.starts_with("no") {
        Some(false)
    } else {
        None
    }
}

pub fn synthesis_prompt(articles: &[StoryArticle]) -> String {
    let blocks: Vec<String> = articles
        .iter()
        .enumerate()
        .map(|(i, a)| article_block(i + 1, a))
        .collect();
    format!(
        "{} outlets' articles about one story:\n\n{}",
        articles.len(),
        blocks.join("\n\n")
    )
}

/// The synthesis in a reply; `None` without a usable summary.
pub fn parse_synthesis(reply: &str) -> Option<Synthesis> {
    let v = json::extract(reply)?;
    let summary = json::str_field(&v, "summary")?.replace("\\n", "\n");
    let headline = json::str_field(&v, "headline")
        .map(|h| h.trim_matches('"').trim().to_owned())
        .filter(|h| h.chars().count() <= 160);
    Some(Synthesis { headline, summary })
}

impl Ai {
    async fn same_event_call(
        &self,
        user_id: i64,
        a: &StoryArticle,
        b: &StoryArticle,
    ) -> Option<bool> {
        let r = self.resolve(user_id).await.ok()?;
        let prompt = same_event_prompt(a, b);
        match self
            .call(user_id, &r, Job::Summary, SAME_EVENT_SYSTEM, &prompt, 60)
            .await
        {
            Ok(c) => parse_same_event(&c.text),
            Err(e) => {
                tracing::debug!(user_id, error = %e, "same-event check failed");
                None
            }
        }
    }

    async fn synthesis_call(&self, user_id: i64, articles: &[StoryArticle]) -> Option<Synthesis> {
        let r = self.resolve(user_id).await.ok()?;
        let prompt = synthesis_prompt(articles);
        match self
            .call(user_id, &r, Job::Summary, SYNTHESIS_SYSTEM, &prompt, 900)
            .await
        {
            Ok(c) => {
                let s = parse_synthesis(&c.text);
                if s.is_none() {
                    tracing::debug!(user_id, "story synthesis unreadable");
                }
                s
            }
            Err(e) => {
                tracing::debug!(user_id, error = %e, "story synthesis failed");
                None
            }
        }
    }
}

/// [`StoryAi`] over an [`Ai`].
pub struct StoryHelper(pub Arc<Ai>);

impl StoryAi for StoryHelper {
    fn available(&self, user_id: i64) -> BoxFuture<'_, bool> {
        Box::pin(async move {
            self.0
                .resolve(user_id)
                .await
                .is_ok_and(|r| r.endpoint.is_some() && r.summary_model.is_some())
        })
    }

    fn same_event(
        &self,
        user_id: i64,
        a: StoryArticle,
        b: StoryArticle,
    ) -> BoxFuture<'_, Option<bool>> {
        Box::pin(async move { self.0.same_event_call(user_id, &a, &b).await })
    }

    fn synthesize(
        &self,
        user_id: i64,
        articles: Vec<StoryArticle>,
    ) -> BoxFuture<'_, Option<Synthesis>> {
        Box::pin(async move { self.0.synthesis_call(user_id, &articles).await })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_event_replies() {
        assert_eq!(parse_same_event("{\"same\": true}"), Some(true));
        assert_eq!(parse_same_event("Sure: {\"same\": \"no\"}"), Some(false));
        assert_eq!(parse_same_event("Yes."), Some(true));
        assert_eq!(parse_same_event("hmm"), None);
    }

    #[test]
    fn synthesis_replies() {
        let s = parse_synthesis(
            "```json\n{\"headline\": \"Six convicted over Maradona death\", \"summary\": \"A court...\\n\\nBBC says six.\"}\n```",
        )
        .unwrap();
        assert_eq!(
            s.headline.as_deref(),
            Some("Six convicted over Maradona death")
        );
        assert!(s.summary.contains("\n\n"));
        assert!(parse_synthesis("{\"headline\": \"x\"}").is_none());
    }
}
